//! Phase-4 path-string resolution caches, split out of `file_cache.rs` to
//! keep that module within the project's source-size budget.
//!
//! These caches key on schema PATH strings (not file paths) and resolve
//! through the lower file-content / struct-definition mtime caches in the
//! parent [`super`] module. They form a conceptually distinct layer (path
//! resolution: struct / FK / module-path / circular lookups) from the raw
//! file/dir/content caching that remains in `file_cache.rs`, and operate on a
//! disjoint set of [`super::FileCache`] fields (`circular_analysis`,
//! `struct_lookup`, `fk_column_lookup`). They share the
//! parent's `FILE_CACHE` thread-local and read files only through its public
//! readers, so every input they read is recorded ([`tracked`]).

use crate::gather::Gather as _;
use std::path::Path;
use std::sync::Arc;

use crate::metadata::StructMetadata;
use crate::schema_macro::circular::{CircularAnalysis, analyze_circular_refs};
use crate::schema_macro::crate_layout::{CrateLayout, call_site_file, crate_layout, layout_for};
use crate::schema_macro::file_lookup::{
    find_fk_column_from_target_entity, find_struct_from_schema_path,
};

use super::{FILE_CACHE, FileCache, PathLookupEntry, get_manifest_dir, profile, tracked};

/// Outcome of probing a path-keyed lookup cache: the cached value, or the
/// crate layout a miss resolves (and stores the entry) for.
enum Probe<T> {
    Hit(T),
    Miss(Option<CrateLayout>),
}

/// The crate layout a cross-epoch probe compares, computed BEFORE the caller
/// borrows `FILE_CACHE` (R94-SMF-H1). `layout_for` reads `Cargo.toml` through
/// the file cache when the call site is a `src/bin/` entry of the binary being
/// built (`cargo_bins::manifest_bin_path`), so computing it under a borrow
/// re-entered the cache and panicked. Called inside the probe's tracked
/// computation, that read is a dependency of the entry the miss stores.
fn probe_layout() -> Option<CrateLayout> {
    let manifest_dir = get_manifest_dir()?;
    Some(layout_for(
        Path::new(&manifest_dir),
        call_site_file().as_deref(),
    ))
}

/// The crate-wide inputs every struct / FK lookup of `layout` depends on, as
/// ONE shared tracked group: the module directory's `.rs` listing and every
/// file in it, plus the crate roots. A qualified path is resolved through its
/// module's own file AND, failing that, the module tree from the crate root
/// (`mod` declarations, `#[path]`, inline modules), so an edit to any of those
/// files can change the answer (the module's two candidate files alone left a
/// long-lived rust-analyzer stale).
///
/// The group is reused while it stays valid (checked once per epoch however
/// many entries hold it), so N cached lookups store, replay and revalidate one
/// shared dependency instead of N copies of the crate's file list (F1). Under
/// rustc ([`super::sources_stable`]) no file is created or edited: the group
/// is empty there (no listing, no `fs::metadata` per file of the crate) and
/// only says that the answer is not one of plain files ([`tracked::Deps::plain`]),
/// which keeps it out of the records kept across processes. Files
/// the resolution reads outside the module directory (`#[path]` modules, a
/// missing probe among them) are recorded in that entry's own dependencies,
/// never in the group: another crate's files probed by the same long-lived
/// server no longer reach this crate's lookups (F3).
fn crate_group(layout: &CrateLayout) -> tracked::Deps {
    thread_local! {
        static MEMO: std::cell::RefCell<Option<(CrateLayout, tracked::Deps)>> =
            const { std::cell::RefCell::new(None) };
    }
    let memo = MEMO.with(|memo| {
        memo.borrow()
            .as_ref()
            .filter(|(memo_layout, _)| memo_layout == layout)
            .map(|(_, deps)| deps.clone())
    });
    // Validating records the group in the enclosing computation.
    if let Some(deps) = memo
        && deps.still_valid()
    {
        profile::bump(profile::Counter::CrateFingerprintHit);
        return deps;
    }
    profile::bump(profile::Counter::CrateFingerprint);
    let (_, stable) = super::epoch_and_stability();
    let ((), deps) = tracked::tracked_group(|| {
        if stable {
            return;
        }
        let files = super::list_rs_files(&layout.module_dir);
        for path in files.iter().chain(&layout.roots) {
            super::get_file_fingerprint(path);
        }
    });
    MEMO.with(|memo| *memo.borrow_mut() = Some((layout.clone(), deps.clone())));
    deps
}

/// A path-keyed lookup table of [`FileCache`].
trait LookupTable {
    /// The cached value.
    type Value: Clone;
    /// The entry of `key`, if cached.
    fn entry<'a>(
        cache: &'a mut FileCache,
        key: (&str, &str),
    ) -> Option<&'a mut PathLookupEntry<Self::Value>>;
    /// Store `entry` for `key`.
    fn insert(cache: &mut FileCache, key: (&str, &str), entry: PathLookupEntry<Self::Value>);
    /// Count a hit in the table's own profile counter.
    fn count_hit(cache: &mut FileCache);
}

/// `struct_lookup`, keyed by the schema path alone (`key.1` is unused).
struct StructTable;

impl LookupTable for StructTable {
    type Value = Option<Arc<StructMetadata>>;

    fn entry<'a>(
        cache: &'a mut FileCache,
        key: (&str, &str),
    ) -> Option<&'a mut PathLookupEntry<Self::Value>> {
        cache.struct_lookup.get_mut(key.0)
    }

    fn insert(cache: &mut FileCache, key: (&str, &str), entry: PathLookupEntry<Self::Value>) {
        cache.struct_lookup.insert(key.0.to_string(), entry);
    }

    fn count_hit(cache: &mut FileCache) {
        cache.struct_lookup_cache_hits += 1;
    }
}

/// `fk_column_lookup`, keyed by schema path then relation (a hit borrows
/// both: no key allocation).
struct FkTable;

impl LookupTable for FkTable {
    type Value = Option<super::FkColumns>;

    fn entry<'a>(
        cache: &'a mut FileCache,
        key: (&str, &str),
    ) -> Option<&'a mut PathLookupEntry<Self::Value>> {
        cache.fk_column_lookup.get_mut(key.0)?.get_mut(key.1)
    }

    fn insert(cache: &mut FileCache, key: (&str, &str), entry: PathLookupEntry<Self::Value>) {
        cache
            .fk_column_lookup
            .entry(key.0.to_string())
            .or_default()
            .insert(key.1.to_string(), entry);
    }

    fn count_hit(cache: &mut FileCache) {
        cache.fk_column_cache_hits += 1;
    }
}

/// The entry of `key` that may be served: its dependencies and value, when it
/// was resolved for `layout` and, with `this_epoch`, already validated in the
/// current epoch.
fn candidate<L: LookupTable>(
    key: (&str, &str),
    layout: Option<&CrateLayout>,
    this_epoch: bool,
) -> Option<(tracked::Deps, L::Value)> {
    FILE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let epoch = cache.epoch;
        let entry = L::entry(&mut cache, key)?;
        let usable =
            entry.layout.as_ref() == layout && (!this_epoch || entry.last_epoch_validated == epoch);
        usable.then(|| (entry.deps.clone(), entry.value.clone()))
    })
}

/// Probe `key` (inside the caller's tracked frame, so a served entry's inputs
/// and the probe's own reads reach the enclosing computation).
///
/// * Validated this epoch for the current layout → served as is. The layout
///   is compared here too (L5, against the memoised `crate_layout`, no file is
///   probed): an entry resolved for another target's layout in the same epoch
///   is never served, whatever made the call site differ. Under rustc
///   ([`super::sources_stable`]) inputs cannot change: the layout match alone
///   serves an entry of any epoch (F5).
/// * Otherwise, computed for the current layout and its inputs still read the
///   same → re-stamped and served.
fn probe<L: LookupTable>(key: (&str, &str)) -> Probe<L::Value> {
    let (_, stable) = super::epoch_and_stability();
    let memoised = crate_layout();
    if let Some((deps, value)) = candidate::<L>(key, memoised.as_ref(), !stable) {
        tracked::replay(&deps);
        return Probe::Hit(value);
    }
    // The layout first (no borrow held, R94-SMF-H1); under rustc looking at
    // its files again could only agree with the memoised one.
    let layout = if stable { memoised } else { probe_layout() };
    if !stable
        && let Some((deps, value)) = candidate::<L>(key, layout.as_ref(), false)
        && deps.still_valid()
    {
        FILE_CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            let epoch = cache.epoch;
            let entry = L::entry(&mut cache, key);
            // Always present: the probe holds no borrow that could drop it.
            let stamped = entry.is_some_and(|entry| {
                entry.last_epoch_validated = epoch;
                true
            });
            debug_assert!(stamped);
        });
        tracked::replay(&deps);
        return Probe::Hit(value);
    }
    // A miss depends on the crate's files as a whole.
    if let Some(layout) = &layout {
        crate_group(layout);
    }
    Probe::Miss(layout)
}

/// Count a hit of table `L` and hand its value out.
fn served<L: LookupTable>(value: L::Value) -> L::Value {
    profile::bump(profile::Counter::PathLookupHit);
    FILE_CACHE.with(|cache| L::count_hit(&mut cache.borrow_mut()));
    value
}

/// Serve `key` from table `L`, or `resolve` it and cache the result with every
/// input the probe and the resolution read.
fn cached_lookup<L: LookupTable>(
    key: (&str, &str),
    resolve: impl FnOnce() -> L::Value,
) -> L::Value {
    let (probe, mut deps) = tracked::tracked(|| probe::<L>(key));
    let layout = match probe {
        Probe::Hit(value) => return served::<L>(value),
        Probe::Miss(layout) => layout,
    };
    profile::bump(profile::Counter::PathLookupMiss);
    let (value, resolved_deps) = tracked::tracked(resolve);
    deps.extend(&resolved_deps);
    FILE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let epoch = cache.epoch;
        L::insert(
            &mut cache,
            key,
            PathLookupEntry {
                value: value.clone(),
                layout,
                last_epoch_validated: epoch,
                deps,
            },
        );
    });
    value
}

/// Get or compute circular reference analysis, with caching.
///
/// Keyed by `source module | related module`, then by the crate layout and the
/// definition text (compared, not cloned or hashed, on a hit). The table is cleared at every
/// epoch bump, except under rustc: a transitive cycle check reads other models
/// from disk.
pub fn get_circular_analysis(
    source_module_path: &[String],
    related_module_path: &[String],
    definition: &str,
) -> CircularAnalysis {
    let modules = format!(
        "{}|{}",
        source_module_path.join("::"),
        related_module_path.join("::")
    );

    let layout = crate_layout();
    // The borrow must end before analyzing: analysis re-enters FILE_CACHE.
    let cached = FILE_CACHE.with(|cache| {
        let cache = cache.borrow();
        cache
            .circular_analysis
            .get(&modules)?
            .iter()
            .find(|(at, cached, _)| *at == layout && cached == definition)
            .map(|(_, _, analysis)| analysis.clone())
    });
    if let Some(result) = cached {
        FILE_CACHE.with(|cache| cache.borrow_mut().circular_cache_hits += 1);
        return result;
    }

    let result = analyze_circular_refs(source_module_path, related_module_path, definition);

    FILE_CACHE.with(|cache| {
        cache
            .borrow_mut()
            .circular_analysis
            .entry(modules)
            .or_default()
            .push((layout, definition.to_string(), result.clone()));
    });

    result
}

/// Get or compute struct lookup by schema path, with caching.
///
/// Wraps `find_struct_from_schema_path`. `None` values are cached too
/// (negative cache) to avoid repeated failed lookups. The `Arc` makes cache
/// hits O(1) instead of cloning the full struct definition text per lookup.
///
/// The cache **survives epoch bumps**: an entry is served again while it was
/// computed for the current crate layout and every input it read (the shared
/// crate group, the files the resolution opened or probed) still reads the
/// same — revalidated once per epoch, so a source edit forces a re-resolution,
/// including in a long-lived rust-analyzer proc-macro server.
pub fn get_struct_from_schema_path(path_str: &str) -> Option<Arc<StructMetadata>> {
    cached_lookup::<StructTable>((path_str, ""), || {
        find_struct_from_schema_path(path_str).map(Arc::new)
    })
}

/// Get or compute FK column lookup, with caching (see
/// [`get_struct_from_schema_path`]). Negative results (`None`) are cached to
/// avoid repeated file lookups.
pub fn get_fk_column(schema_path: &str, via_rel: &str) -> Option<(String, Option<String>)> {
    cached_lookup::<FkTable>((schema_path, via_rel), || {
        find_fk_column_from_target_entity(schema_path, via_rel)
    })
}

/// The module path of a schema path (its segments without the last). Not
/// cached: a cache hit cost as much as the computation (stringify, hash,
/// clone) and its entries were never evicted.
pub fn get_module_path_from_schema_path(schema_path: &proc_macro2::TokenStream) -> Vec<String> {
    let path_str = schema_path.to_string();

    // Raw identifiers (`r#type`) are un-raw'd like every other module path.
    // A leading `::` keeps its empty first segment (the extern-crate root, as
    // `path_tokens` reads it), so `::shared_api::user` never reads as the local
    // `crate::shared_api::user` (R44-SM1-L1).
    let leading_colons = path_str.trim_start().starts_with("::");
    let mut result: Vec<String> = path_str
        .split("::")
        .map(|s| s.trim().trim_start_matches("r#"))
        .enumerate()
        .filter(|(index, s)| !s.is_empty() || (*index == 0 && leading_colons))
        .map(|(_, s)| s.to_string())
        .into_list();
    result.pop();

    result
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::schema_macro::crate_layout::test_call_site;
    use crate::schema_macro::file_cache::bump_epoch;

    /// Under rustc an entry is served in every later expansion for its layout
    /// alone, a miss looks at no file but those its own resolution opens, and
    /// the answer still is none of plain files (a record kept on disk must not
    /// be written from it).
    #[test]
    fn stable_sources_list_and_stat_nothing_for_a_lookup() {
        use crate::schema_macro::file_cache::{metadata_call_count, tracked};
        let temp = TempDir::new().unwrap();
        let src = temp.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("lib.rs"), "pub mod a; pub mod b;").unwrap();
        for name in ["a", "b", "c", "d"] {
            let text = format!("pub struct Model {{ pub {name}: i32 }}");
            std::fs::write(src.join(format!("{name}.rs")), text).unwrap();
        }
        let _dir = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
        let _args = crate::env_access::test_env::set_var(
            crate::env_access::COMPILER_ARGS_KEY,
            "rustc\n--crate-name\napp",
        );
        bump_epoch();
        let counts = || {
            let computed = profile::get(profile::Counter::LayoutFor);
            (metadata_call_count(), computed)
        };
        let model = |name: &str| get_struct_from_schema_path(&format!("crate::{name}::Model"));
        assert!(model("a").is_some());
        let (stats, _) = counts();
        assert!(model("b").is_some());
        // The layout's own files and `a.rs` are known: only `b.rs` is new.
        assert_eq!(counts().0 - stats, 1);
        FILE_CACHE.with(|cache| assert!(cache.borrow().file_lists.is_empty()));

        let first = model("a").unwrap();
        let (stats, hits) = (
            metadata_call_count(),
            FILE_CACHE.with(|cache| cache.borrow().struct_lookup_cache_hits),
        );
        for _ in 0..3 {
            bump_epoch();
            let (again, deps) = tracked::tracked(|| model("a").unwrap());
            assert!(Arc::ptr_eq(&first, &again));
            assert!(deps.plain().is_none(), "the crate is an input");
            assert!(deps.still_valid());
        }
        assert_eq!(metadata_call_count(), stats);
        let now = FILE_CACHE.with(|cache| cache.borrow().struct_lookup_cache_hits);
        assert_eq!(now - hits, 3);
    }

    /// Without a manifest dir there is no layout and no crate group: a miss
    /// is cached for the epoch's later lookups and a next epoch serves it
    /// again from its own (empty) inputs.
    #[test]
    fn lookup_without_manifest_has_no_layout() {
        let _env_guard = crate::env_access::test_env::remove_var("CARGO_MANIFEST_DIR");
        bump_epoch();
        assert!(probe_layout().is_none());
        assert!(get_struct_from_schema_path("crate::NoManifest").is_none());
        bump_epoch();
        let hits = || FILE_CACHE.with(|cache| cache.borrow().struct_lookup_cache_hits);
        let before = hits();
        assert!(get_struct_from_schema_path("crate::NoManifest").is_none());
        assert_eq!(hits(), before + 1);
        FILE_CACHE.with(|cache| {
            assert!(
                cache.borrow().struct_lookup["crate::NoManifest"]
                    .layout
                    .is_none()
            );
        });
    }

    /// L5: within one epoch an entry is served only for the crate layout it
    /// was resolved for. The same path asked from another target's call site
    /// (here: the library, then an integration test) resolves again, in that
    /// target's tree.
    #[test]
    fn same_epoch_lookups_never_cross_layouts() {
        let temp = TempDir::new().unwrap();
        for (file, content) in [
            ("src/lib.rs", "pub mod models;"),
            ("src/models.rs", "pub struct X { pub from_src: i32 }"),
            ("tests/api.rs", "mod models;"),
            ("tests/models.rs", "pub struct X { pub from_tests: i32 }"),
        ] {
            let path = temp.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let _env_guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
        let _name = crate::env_access::test_env::set_var("CARGO_CRATE_NAME", "api");
        bump_epoch();
        let definition = || {
            get_struct_from_schema_path("crate::models::X")
                .expect("resolves")
                .definition
                .clone()
        };
        assert!(definition().contains("from_src"));
        {
            let _site = test_call_site::set(temp.path().join("tests/api.rs"));
            assert!(
                definition().contains("from_tests"),
                "the test target's tree"
            );
        }
        assert!(definition().contains("from_src"), "and back");
    }

    /// Unchanged sources: the struct and FK lookups resolve (the fixture's FK
    /// relation is a real `Model` field) and the next epoch serves both from
    /// the cache — the hit counters grow, the struct `Arc` is shared.
    #[test]
    fn struct_and_fk_lookups_revalidate_unchanged_entries_across_epochs() {
        let temp = TempDir::new().unwrap();
        let model_dir = temp.path().join("src/models");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(
            model_dir.join("user.rs"),
            r#"pub struct Model {
                   pub owner_id: i32,
                   #[sea_orm(belongs_to, relation_enum = "Owner", from = "owner_id", to = "id")]
                   pub owner: BelongsTo<super::owner::Entity>,
               }"#,
        )
        .unwrap();
        let _env_guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
        let hits = || {
            FILE_CACHE.with(|cache| {
                let cache = cache.borrow();
                (cache.struct_lookup_cache_hits, cache.fk_column_cache_hits)
            })
        };

        bump_epoch();
        let first = get_struct_from_schema_path("crate::models::user::Model")
            .expect("fixture model resolves");
        assert!(first.definition.contains("owner_id"));
        let first_fk = get_fk_column("crate::models::user::Schema", "Owner");
        assert_eq!(
            first_fk,
            Some(("owner_id".to_string(), Some("id".to_string())))
        );
        let (struct_hits, fk_hits) = hits();

        bump_epoch();
        let second = get_struct_from_schema_path("crate::models::user::Model")
            .expect("unchanged fixture remains cached");
        let second_fk = get_fk_column("crate::models::user::Schema", "Owner");
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(first_fk, second_fk);
        assert_eq!(hits(), (struct_hits + 1, fk_hits + 1));
    }

    /// R23-M1: a path lookup served from the epoch fast path inside a `tracked`
    /// computation reports the files it depends on, so a memo built on it goes
    /// stale when the source changes. The fast path used to record nothing, so
    /// the memo kept its stale value after the model file was rewritten.
    #[test]
    fn epoch_hit_inside_tracked_computation_reports_the_lookup_inputs() {
        use crate::schema_macro::file_cache::Tracked;
        let temp = TempDir::new().unwrap();
        let model_dir = temp.path().join("src/models");
        std::fs::create_dir_all(&model_dir).unwrap();
        let model_file = model_dir.join("user.rs");
        std::fs::write(&model_file, "pub struct Model { pub id: i32 }").unwrap();
        let _env_guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
        let path = "crate::models::user::Model";

        bump_epoch();
        // Validates the entry in this epoch, so the next lookup takes the fast path.
        assert!(get_struct_from_schema_path(path).is_some());
        // Same epoch, inside a tracked computation: served by the fast path.
        let mut memo = Tracked::compute(|| get_struct_from_schema_path(path).is_some());
        assert_eq!(memo.get(), Some(true));

        std::fs::write(&model_file, "pub struct Renamed { pub id: i32 }").unwrap();
        bump_epoch();
        assert_eq!(memo.get(), None, "the memo must notice the rewritten model");
    }

    /// A `#[path]` module outside the module directory is part of the
    /// fingerprint: editing it re-resolves the cached lookup.
    #[test]
    fn out_of_tree_path_module_edit_invalidates_the_lookup() {
        let temp = TempDir::new().unwrap();
        let src = temp.path().join("src");
        let generated = temp.path().join("generated");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&generated).unwrap();
        std::fs::write(
            src.join("lib.rs"),
            "#[path = \"../generated/models.rs\"]\npub mod models;",
        )
        .unwrap();
        let models = generated.join("models.rs");
        std::fs::write(&models, "pub struct Model { pub a: i32 }").unwrap();
        let _env_guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());

        bump_epoch();
        let first = get_struct_from_schema_path("crate::models::Model").expect("resolves");
        assert!(first.definition.contains("pub a"));

        std::fs::write(&models, "pub struct Model { pub renamed_field: i64 }").unwrap();
        bump_epoch();
        let second = get_struct_from_schema_path("crate::models::Model").expect("resolves");
        assert!(
            second.definition.contains("renamed_field"),
            "{}",
            second.definition
        );
    }

    /// L10 (round 16): a `#[path]` module inside the module directory without
    /// the `.rs` extension (missing from the `.rs` listing) is fingerprinted
    /// too: editing it re-resolves the cached lookup (it stayed stale).
    #[test]
    fn non_rs_path_module_edit_invalidates_the_lookup() {
        let temp = TempDir::new().unwrap();
        let src = temp.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("lib.rs"),
            "#[path = \"models.in\"]\npub mod models;",
        )
        .unwrap();
        let models = src.join("models.in");
        std::fs::write(&models, "pub struct Model { pub a: i32 }").unwrap();
        let _env_guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());

        bump_epoch();
        let first = get_struct_from_schema_path("crate::models::Model").expect("resolves");
        assert!(first.definition.contains("pub a"));

        std::fs::write(&models, "pub struct Model { pub renamed_field: i64 }").unwrap();
        bump_epoch();
        let second = get_struct_from_schema_path("crate::models::Model").expect("resolves");
        assert!(
            second.definition.contains("renamed_field"),
            "{}",
            second.definition
        );
    }

    /// R44-SM1-L1: a leading `::` keeps its empty root segment, so the module
    /// path of an extern-crate relation never reads as `crate::shared_api::user`.
    #[test]
    fn leading_colons_module_path_keeps_the_extern_root() {
        let schema_path = quote::quote!(::shared_api::user::Schema);
        assert_eq!(
            get_module_path_from_schema_path(&schema_path),
            ["", "shared_api", "user"]
        );
    }

    /// A schema path's module path is its segments without the last.
    #[test]
    fn module_path_drops_the_last_segment() {
        let schema_path = quote::quote!(crate::models::user::Schema);
        let expected = vec!["crate", "models", "user"];
        assert_eq!(get_module_path_from_schema_path(&schema_path), expected);
    }

    /// L4 (round 13): a probed but MISSING file outside the module directory
    /// (a `#[path = "../generated/models.rs"]` not generated yet) is part of
    /// the fingerprint, so creating it invalidates a cached miss; only the files
    /// actually read used to be covered.  (L8, round 18: the test only checked
    /// the probe was recorded; it now creates the file and re-resolves.)
    #[test]
    fn missing_out_of_tree_probe_is_fingerprinted() {
        let temp = TempDir::new().unwrap();
        let src = temp.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("lib.rs"),
            "#[path = \"../generated/models.rs\"]\npub mod models;",
        )
        .unwrap();
        let missing = temp.path().join("generated").join("models.rs");
        let _env_guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
        bump_epoch();
        assert!(get_struct_from_schema_path("crate::models::Model").is_none());
        FILE_CACHE.with(|cache| {
            assert!(
                cache
                    .borrow()
                    .struct_lookup
                    .contains_key("crate::models::Model")
            );
        });
        std::fs::create_dir_all(missing.parent().unwrap()).unwrap();
        std::fs::write(&missing, "pub struct Model { pub generated: i32 }").unwrap();
        bump_epoch();
        let found = get_struct_from_schema_path("crate::models::Model")
            .expect("creating the probed file invalidates the cached miss");
        assert!(
            found.definition.contains("generated"),
            "{}",
            found.definition
        );
    }

    /// Two definitions under the same module pair are two entries; repeating
    /// one is a hit.
    #[test]
    fn circular_analysis_is_keyed_by_modules_then_definition() {
        bump_epoch();
        let modules = (
            ["crate".to_string()],
            ["crate".to_string(), "y".to_string()],
        );
        let analyze = |definition: &str| get_circular_analysis(&modules.0, &modules.1, definition);
        let hits = || FILE_CACHE.with(|cache| cache.borrow().circular_cache_hits);
        let _ = analyze("pub struct Model { pub id: i32 }");
        let _ = analyze("pub struct Model { pub other: i64 }");
        let before = hits();
        let _ = analyze("pub struct Model { pub id: i32 }");
        assert_eq!(hits(), before + 1);
        FILE_CACHE
            .with(|cache| assert_eq!(cache.borrow().circular_analysis["crate|crate::y"].len(), 2));
    }

    /// L5 (round 13): circular analyses are readable only in their epoch, so
    /// the epoch bump drops them (they used to pile up in a long-lived host).
    #[test]
    fn circular_analysis_is_evicted_on_epoch_bump() {
        bump_epoch();
        let _ = get_circular_analysis(
            &["crate".to_string()],
            &["crate".to_string(), "x".to_string()],
            "pub struct Model { pub id: i32 }",
        );
        FILE_CACHE.with(|cache| assert!(!cache.borrow().circular_analysis.is_empty()));
        bump_epoch();
        FILE_CACHE.with(|cache| assert!(cache.borrow().circular_analysis.is_empty()));
    }

    /// Two DTOs of one model are two invocations with one analysis: under
    /// rustc no model on disk changes between them, so the second asks nothing.
    #[test]
    fn circular_analysis_is_kept_for_a_stable_process() {
        let _args = crate::env_access::test_env::set_var(
            crate::env_access::COMPILER_ARGS_KEY,
            "rustc\n--crate-name\napp",
        );
        bump_epoch();
        let analyze = || {
            get_circular_analysis(
                &["crate".to_string()],
                &["crate".to_string(), "x".to_string()],
                "pub struct Model { pub id: i32 }",
            )
        };
        let hits = || FILE_CACHE.with(|cache| cache.borrow().circular_cache_hits);
        let _ = analyze();
        let before = hits();
        for _ in 0..2 {
            bump_epoch();
            let _ = analyze();
        }
        assert_eq!(hits() - before, 2);

        // Another target's models are other files (`tests/x.rs`).
        let _dir = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", "/nowhere");
        let _site = test_call_site::set("/nowhere/tests/api.rs".into());
        bump_epoch();
        let _ = analyze();
        assert_eq!(hits() - before, 2);
        let _ = analyze();
        assert_eq!(hits() - before, 3);
    }

    /// R24-SM1-L3: a crate group served from the memo still reports the crate
    /// listing to the enclosing tracked computation. The memo hit used to
    /// return before the listing was recorded, so a file created in `src/` after
    /// the computation left its dependencies looking valid.
    #[test]
    fn crate_fingerprint_memo_hit_reports_the_crate_listing() {
        use crate::schema_macro::file_cache::tracked;
        let temp = TempDir::new().unwrap();
        let models = temp.path().join("src/models");
        std::fs::create_dir_all(&models).unwrap();
        std::fs::write(temp.path().join("src/lib.rs"), "pub mod models;").unwrap();
        std::fs::write(models.join("mod.rs"), "pub mod user;").unwrap();
        std::fs::write(models.join("user.rs"), "pub struct Model { pub id: i32 }").unwrap();
        let _env_guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());

        bump_epoch();
        let layout = crate::schema_macro::crate_layout::layout_for(temp.path(), None);
        // Outside any tracked computation: computes and memoizes the group.
        let first = crate_group(&layout);
        let hits = profile::get(profile::Counter::CrateFingerprintHit);
        // Same epoch: the memo answers, and its inputs are reported.
        let (second, deps) = tracked::tracked(|| crate_group(&layout));
        assert!(profile::get(profile::Counter::CrateFingerprintHit) > hits);
        assert_eq!((first.count(), second.count(), deps.count()), (1, 1, 1));
        assert!(deps.still_valid());

        std::fs::write(temp.path().join("src/extra.rs"), "").unwrap();
        // Fingerprints are read once per epoch: the next epoch sees the new file.
        bump_epoch();
        assert!(
            !deps.still_valid(),
            "a file created in src/ must invalidate the memo-hit computation"
        );
    }

    /// F3: crate B's files probed by the same long-lived server never reach
    /// crate A's lookups: editing B's out-of-tree `#[path]` module leaves A's
    /// cached entry valid (every probe outside `src` used to be folded into
    /// every crate's fingerprint).
    #[test]
    fn another_crates_edit_does_not_invalidate_this_crates_lookups() {
        let crate_a = TempDir::new().unwrap();
        let crate_b = TempDir::new().unwrap();
        std::fs::create_dir_all(crate_a.path().join("src")).unwrap();
        std::fs::write(
            crate_a.path().join("src/lib.rs"),
            "pub struct Model { pub a: i32 }",
        )
        .unwrap();
        std::fs::create_dir_all(crate_b.path().join("src")).unwrap();
        std::fs::create_dir_all(crate_b.path().join("generated")).unwrap();
        std::fs::write(
            crate_b.path().join("src/lib.rs"),
            "#[path = \"../generated/models.rs\"]\npub mod models;",
        )
        .unwrap();
        let generated = crate_b.path().join("generated/models.rs");
        std::fs::write(&generated, "pub struct Model { pub b: i32 }").unwrap();
        let in_crate = |dir: &Path, path: &str| {
            let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir);
            get_struct_from_schema_path(path)
        };
        let hits = || FILE_CACHE.with(|cache| cache.borrow().struct_lookup_cache_hits);

        // One crate per epoch (the manifest dir is read once per epoch).
        bump_epoch();
        assert!(in_crate(crate_a.path(), "crate::Model").is_some());
        bump_epoch();
        assert!(in_crate(crate_b.path(), "crate::models::Model").is_some());
        std::fs::write(&generated, "pub struct Model { pub renamed: i64 }").unwrap();
        bump_epoch();
        let before = hits();
        assert!(in_crate(crate_a.path(), "crate::Model").is_some());
        assert_eq!(hits(), before + 1, "crate A's entry is still served");
        bump_epoch();
        let b = in_crate(crate_b.path(), "crate::models::Model").expect("resolves");
        assert!(b.definition.contains("renamed"), "{}", b.definition);
    }

    const BIN_MANIFEST: &str =
        "[package]\nname = \"demo\"\n\n[[bin]]\nname = \"tool\"\npath = \"src/bin/tool.rs\"\n";
    const BIN_MODEL: &str = "pub struct Model {\n    pub owner_id: i32,\n    #[sea_orm(belongs_to, relation_enum = \"Owner\", from = \"owner_id\", to = \"id\")]\n    pub owner: BelongsTo<super::owner::Entity>,\n}";

    /// A binary crate in a temp dir: `src/bin/tool.rs` is the binary being
    /// built (`CARGO_BIN_NAME`) and the call site, with a model beside it.
    fn bin_crate(
        temp: &TempDir,
    ) -> (
        std::path::PathBuf,
        Vec<crate::env_access::test_env::EnvGuard>,
    ) {
        let bin_dir = temp.path().join("src/bin");
        std::fs::create_dir_all(bin_dir.join("models")).unwrap();
        std::fs::write(temp.path().join("Cargo.toml"), BIN_MANIFEST).unwrap();
        std::fs::write(bin_dir.join("tool.rs"), "fn main() {}").unwrap();
        std::fs::write(bin_dir.join("models/user.rs"), BIN_MODEL).unwrap();
        let guards = vec![
            crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path()),
            crate::env_access::test_env::set_var("CARGO_BIN_NAME", "tool"),
        ];
        (bin_dir.join("tool.rs"), guards)
    }

    /// R94-SMF-H1: a `src/bin/` call site of the binary being built reads
    /// `Cargo.toml` (its `[[bin]]` table) through the file cache. The cross-epoch
    /// probe used to compute that layout while `FILE_CACHE` was borrowed, so a
    /// cold lookup panicked with `BorrowMutError`. Both lookups must resolve.
    #[test]
    fn bin_call_site_lookups_resolve_from_a_cold_cache() {
        let temp = TempDir::new().unwrap();
        let (call_site, _guards) = bin_crate(&temp);
        let _call_site = test_call_site::set(call_site);

        bump_epoch();
        let model = get_struct_from_schema_path("crate::models::user::Model")
            .expect("the binary's own model resolves");
        assert!(model.definition.contains("owner_id"));
        assert_eq!(
            get_fk_column("crate::models::user::Schema", "Owner"),
            Some(("owner_id".to_string(), Some("id".to_string())))
        );
    }

    /// R93-PARSER1-L1 through the binary layout: the `Cargo.toml` read made
    /// while the probe computes the layout is a tracked dependency, so editing
    /// the manifest invalidates a computation that resolved the binary's model.
    #[test]
    fn bin_manifest_edit_invalidates_a_tracked_bin_lookup() {
        use crate::schema_macro::file_cache::Tracked;
        let temp = TempDir::new().unwrap();
        let (call_site, _guards) = bin_crate(&temp);
        let _call_site = test_call_site::set(call_site);

        bump_epoch();
        let mut memo = Tracked::compute(|| {
            get_struct_from_schema_path("crate::models::user::Model").is_some()
        });
        assert_eq!(memo.get(), Some(true));

        std::fs::write(
            temp.path().join("Cargo.toml"),
            format!("{BIN_MANIFEST}# edited\n"),
        )
        .unwrap();
        bump_epoch();
        assert_eq!(
            memo.get(),
            None,
            "the manifest edit must invalidate the memo"
        );
    }
}
