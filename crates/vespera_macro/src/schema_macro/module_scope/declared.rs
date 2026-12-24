//! The module a file is loaded as, read from the module tree: the reverse
//! of [`super::module_items`], which honours `#[path = ".."]` and inline
//! `mod`s, so the two directions agree on where a `#[path]`-loaded file
//! sits (its place on disk named another module, or the crate root for a
//! file outside the module directory).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{file_cache, ident_name};
use crate::schema_macro::crate_layout::{CrateLayout, path_key};

/// The module `file` is declared as in `layout`'s module tree when the
/// module its place on disk names (`disk`, `["crate", ..]`) does not load
/// it: `#[path = "generated/models.rs"] mod models;` in `src/lib.rs` makes
/// `src/generated/models.rs` `crate::models` (not `crate::generated::models`).
/// `None` keeps `disk`: the tree loads the file there, or no module of the
/// tree loads it (no crate root on disk, a file the crate does not use).
///
/// Walked once per process while every file the walk opened (or probed and
/// found missing) is unchanged (`file_cache::Shared`, re-checked on the
/// reading thread): it reads the crate root and each module file down to
/// `file`. A thread asks once per file (`CrateLayout::module_path_of` keeps
/// the answer).
pub fn declared_module_of(
    layout: &CrateLayout,
    file: &Path,
    disk: &[String],
) -> Option<Vec<String>> {
    // The walk skips `#[cfg]`-disabled modules, so the feature set is keyed too.
    type Key = (CrateLayout, String, Vec<String>, Option<Vec<String>>);
    static SHARED: file_cache::Shared<Key, Option<Vec<String>>> = file_cache::Shared::new();
    // A missing file is declared nowhere (the fingerprint lookup is the
    // epoch-cached `fs::metadata`, recorded as an input of an enclosing
    // tracked computation). A directory has a fingerprint too, but no module
    // file of the tree is a directory, so the walk finds nothing for it.
    file_cache::get_file_fingerprint(file)?;
    let target = path_key(file);
    let features = crate::schema_macro::cfg_eval::feature_set();
    let key: Key = (layout.clone(), target.clone(), disk.to_vec(), features);
    SHARED.get_or_compute(key, || find(layout, &target, disk))
}

#[cfg(test)]
thread_local! {
    /// How many times [`find`] walked the tree (memo misses).
    static FINDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One `mod` item of a module, as [`super::descend`] reads it: its name
/// (unraw), whether the compiler drops it by `#[cfg]`, its `#[path]` (a
/// literal, or a statically true `cfg_attr` arm), whether a `cfg_attr` path
/// is undecided, an inline block's own `mod`s, and whether one of its
/// attributes may be an attribute macro (`attribute_macros.rs`).
pub(super) struct ModEntry {
    pub(super) name: String,
    pub(super) compiled_out: bool,
    pub(super) path: Option<String>,
    pub(super) undecided: bool,
    pub(super) inline: Option<Arc<[Self]>>,
    pub(super) macro_attr: bool,
}

/// The `mod` items of `items`, kept in a file's cached index
/// (`FileLines::decls`, one fallback parse per content version): the walk
/// below reads only these, so it no longer parses the crate root and every
/// module file down to each file it places.
pub(super) fn mod_entries(items: &[syn::Item]) -> Arc<[ModEntry]> {
    items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Mod(module) => Some(ModEntry {
                name: ident_name(&module.ident),
                compiled_out: crate::schema_macro::cfg_eval::compiled_out(&module.attrs),
                path: super::path_attr(&module.attrs),
                undecided: super::path_undecided(&module.attrs),
                inline: module.content.as_ref().map(|(_, items)| mod_entries(items)),
                macro_attr: !module
                    .attrs
                    .iter()
                    .all(|attr| super::inert_on_module(&attr.meta)),
            }),
            _ => None,
        })
        .collect()
}

/// Whether the file at `root` (a library's crate root) declares a top-level
/// `mod <name>;` that the build compiles and loads from `<name>.rs` beside it:
/// a `src/main.rs` declared that way is a module, not a crate root. An inline
/// `mod <name> { .. }` or a `#[path]` naming another file loads no
/// `<name>.rs` (R90-SMA1-L1). Every `layout_for` of a library crate asks: the
/// answer is read off the file's cached index, an input of an enclosing tracked
/// computation like every other read (a parse of its own cost one per thread).
pub fn declares_sibling_file(root: &Path, name: &str) -> bool {
    let sibling = format!("{name}.rs");
    let loads = |path: &String| path.trim_start_matches("./") == sibling;
    super::file_lines(root).is_some_and(|lines| {
        lines.decls.iter().any(|module| {
            let own_file = module.inline.is_none() && module.path.as_ref().is_none_or(loads);
            module.name == name && own_file && !module.compiled_out
        })
    })
}

/// The `mod` items of the module at `segments` below the crate root, found
/// as [`super::module_items`] finds a module's items (its own file first,
/// then the tree from the root) but read off the files' indexes: no file is
/// parsed for it that a lookup of the module has not indexed already.
pub(super) fn module_mods(layout: &CrateLayout, segments: &[String]) -> Option<Arc<[ModEntry]>> {
    let descend_all = |cursor: ModCursor, segments: &[String]| {
        let mut segments = segments.iter();
        segments.try_fold(cursor, |cursor, segment| descend_index(cursor, segment))
    };
    let src = &layout.module_dir;
    for split in (1..=segments.len()).rev() {
        if !super::fast_path_is_plain(src, &layout.roots, &segments[..split]) {
            continue;
        }
        let joined = segments[..split].join("/");
        let file = open_index(&src.join(format!("{joined}.rs")), false)
            .or_else(|| open_index(&src.join(&joined).join("mod.rs"), true));
        if let Some(cursor) = file {
            if let Some(found) = descend_all(cursor, &segments[split..]) {
                return Some(found.mods);
            }
            break;
        }
    }
    let mut roots = layout.roots.iter();
    roots
        .find_map(|root| descend_all(open_index(root, true)?, segments))
        .map(|cursor| cursor.mods)
}

/// [`super::Cursor`] over a file's [`ModEntry`] index.
#[derive(Clone)]
struct ModCursor {
    mods: Arc<[ModEntry]>,
    file_dir: PathBuf,
    mod_rs: bool,
    stem: String,
    inline: Vec<String>,
    file: PathBuf,
}

/// [`super::open_file`] over the file's [`ModEntry`] index (`None`: the file
/// cannot be read or does not parse).
fn open_index(path: &Path, force_mod_rs: bool) -> Option<ModCursor> {
    let mods = Arc::clone(&super::file_lines(path)?.decls);
    let stem = path.file_stem()?.to_string_lossy().into_owned();
    Some(ModCursor {
        mods,
        file_dir: path.parent()?.to_path_buf(),
        mod_rs: force_mod_rs || stem == "mod",
        stem,
        inline: Vec::new(),
        file: path.to_path_buf(),
    })
}

/// [`super::descend`] over a [`ModEntry`] index: the same rules, read off the
/// index instead of the parsed items.
fn descend_index(cursor: ModCursor, segment: &str) -> Option<ModCursor> {
    let module = cursor
        .mods
        .iter()
        .find(|module| module.name == segment && !module.compiled_out)?;
    if module.path.is_none() && module.undecided {
        return None;
    }
    if let Some(items) = &module.inline {
        let mut inline = cursor.inline.clone();
        inline.push(module.path.clone().unwrap_or_else(|| segment.to_string()));
        return Some(ModCursor {
            mods: Arc::clone(items),
            inline,
            ..cursor
        });
    }
    let mut base = if cursor.mod_rs {
        cursor.file_dir.clone()
    } else {
        cursor.file_dir.join(&cursor.stem)
    };
    base.extend(&cursor.inline);
    if let Some(custom) = &module.path {
        let file = if cursor.inline.is_empty() {
            cursor.file_dir.join(custom)
        } else {
            base.join(custom)
        };
        return open_index(&file, true);
    }
    open_index(&base.join(format!("{segment}.rs")), false)
        .or_else(|| open_index(&base.join(segment).join("mod.rs"), true))
}

/// [`declared_module_of`] for the file whose path key is `target`.
fn find(layout: &CrateLayout, target: &str, disk: &[String]) -> Option<Vec<String>> {
    #[cfg(test)]
    FINDS.with(|finds| finds.set(finds.get() + 1));
    let roots = || {
        layout
            .roots
            .iter()
            .filter_map(|root| open_index(root, true))
    };
    // The common case: the disk path is the declared one (no full walk).
    let loads = |cursor: ModCursor| {
        disk.get(1..)
            .unwrap_or_default()
            .iter()
            .try_fold(cursor, |cursor, segment| descend_index(cursor, segment))
            .is_some_and(|found| found.inline.is_empty() && path_key(&found.file) == target)
    };
    if roots().any(loads) {
        return None;
    }
    let mut visited: HashSet<String> = layout.roots.iter().map(|root| path_key(root)).collect();
    roots().find_map(|root| walk(&root, &["crate".to_string()], target, &mut visited))
}

/// The module below `cursor` (the module `module`) whose file is `target`,
/// every module file opened once (`visited`: a `#[path]` cycle ends).
fn walk(
    cursor: &ModCursor,
    module: &[String],
    target: &str,
    visited: &mut HashSet<String>,
) -> Option<Vec<String>> {
    let children: Vec<String> = cursor.mods.iter().map(|child| child.name.clone()).collect();
    for name in children {
        let Some(child) = descend_index(cursor.clone(), &name) else {
            continue;
        };
        let mut child_module = module.to_vec();
        child_module.push(name);
        // A module file of its own (an inline `mod` keeps walking its file).
        if child.inline.is_empty() {
            let key = path_key(&child.file);
            if key == target {
                return Some(child_module);
            }
            if !visited.insert(key) {
                continue;
            }
        }
        if let Some(found) = walk(&child, &child_module, target, visited) {
            return Some(found);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{FINDS, file_cache};
    use crate::schema_macro::crate_layout::layout_for;

    fn finds() -> usize {
        FINDS.with(std::cell::Cell::get)
    }

    /// The memo outlives the invocation that walked the tree: a later
    /// invocation reuses it while the module files are unchanged, and an edit
    /// of the parent module's `#[path]` declaration invalidates it.
    #[test]
    fn memo_survives_invocations_until_a_parent_declaration_changes() {
        let dir = tempfile::TempDir::new().unwrap();
        let write = |path: &str, content: &str| {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        };
        write(
            "src/lib.rs",
            "#[path = \"generated/models.rs\"] pub mod models;",
        );
        write("src/generated/models.rs", "");
        let file = dir.path().join("src/generated/models.rs");
        let module_of = |file: &Path| {
            file_cache::bump_epoch();
            layout_for(dir.path(), None).module_path_of(file).join("::")
        };

        let before = finds();
        assert_eq!(module_of(&file), "crate::models");
        assert_eq!(module_of(&file), "crate::models");
        assert_eq!(finds() - before, 1, "an unchanged tree is walked once");

        // The parent renames the module (its length changes, so its
        // fingerprint does).
        write(
            "src/lib.rs",
            "#[path = \"generated/models.rs\"] pub mod entities;",
        );
        assert_eq!(module_of(&file), "crate::entities");
        assert_eq!(finds() - before, 2, "the edited declaration is re-read");

        // Dropping the `#[path]` leaves the file to its place on disk.
        write("src/lib.rs", "pub mod generated;");
        assert_eq!(module_of(&file), "crate::generated::models");
    }

    /// The answer is one of the epoch (an edit is seen by the next one) or,
    /// under rustc, of the process, and costs no parse once the file's index is
    /// there, whatever name is asked.
    #[rstest::rstest]
    #[case::other_host("target/debug/deps/tests", true)]
    #[case::compiler("rustc\n--crate-name\napp", false)]
    fn a_library_root_is_read_once_per_version(#[case] args: &str, #[case] sees_edit: bool) {
        use super::declares_sibling_file;
        let _args =
            crate::env_access::test_env::set_var(crate::env_access::COMPILER_ARGS_KEY, args);
        let temp = tempfile::TempDir::new().unwrap();
        let lib = temp.path().join("lib.rs");
        std::fs::write(&lib, "pub mod main;").unwrap();
        file_cache::bump_epoch();
        assert!(declares_sibling_file(&lib, "main"));
        let computes = file_cache::derived_computes();
        std::fs::write(&lib, "pub mod other;").unwrap();
        assert!(declares_sibling_file(&lib, "main"), "same epoch");
        assert!(!declares_sibling_file(&lib, "other"), "the file as read");
        assert_eq!(file_cache::derived_computes(), computes, "no parse");
        file_cache::bump_epoch();
        assert_eq!(declares_sibling_file(&lib, "main"), !sees_edit);
        assert!(!declares_sibling_file(&temp.path().join("gone.rs"), "main"));
    }

    /// The walk reads the `mod` index with `descend`'s rules: an inline block
    /// and a `#[path]` inside it, a `cfg`-disabled twin skipped, an undecided
    /// `cfg_attr` path not followed, a non-mod-rs parent's directory, an
    /// unparsable root.
    #[rstest::rstest]
    #[case::inline_path(
        "mod outer { #[path = \"deep/x.rs\"] pub mod renamed; }",
        &[],
        "src/outer/deep/x.rs",
        "crate::outer::renamed"
    )]
    #[case::inline_block_path(
        "#[path = \"blk\"] mod outer { pub mod inner; }",
        &[],
        "src/blk/inner.rs",
        "crate::outer::inner"
    )]
    #[case::disabled_twin(
        "#[cfg(any())] #[path = \"gen/a.rs\"] mod a; #[path = \"gen/b.rs\"] mod a;",
        &[],
        "src/gen/b.rs",
        "crate::a"
    )]
    #[case::undecided(
        "#[cfg_attr(unix, path = \"gen/u.rs\")] mod u;",
        &[],
        "src/gen/u.rs",
        "crate::gen::u"
    )]
    #[case::non_mod_rs_parent(
        "mod parent;",
        &[("src/parent.rs", "#[path = \"other/z.rs\"] mod zed;")],
        "src/other/z.rs",
        "crate::parent::zed"
    )]
    #[case::nested_file_child(
        "mod parent;",
        &[("src/parent.rs", "mod kid;"), ("src/parent/kid.rs", "")],
        "src/parent/kid.rs",
        "crate::parent::kid"
    )]
    #[case::mod_rs_child(
        "mod parent;",
        &[("src/parent/mod.rs", "mod kid;"), ("src/parent/kid.rs", "")],
        "src/parent/kid.rs",
        "crate::parent::kid"
    )]
    #[case::unparsable_root("mod {", &[], "src/gen/q.rs", "crate::gen::q")]
    fn the_walk_follows_the_module_tree(
        #[case] lib: &str,
        #[case] others: &[(&str, &str)],
        #[case] file: &str,
        #[case] expected: &str,
    ) {
        let dir = tempfile::TempDir::new().unwrap();
        let write = |path: &str, content: &str| {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        };
        write("src/lib.rs", lib);
        for (path, content) in others {
            write(path, content);
        }
        write(file, "");
        file_cache::bump_epoch();
        let module = layout_for(dir.path(), None).module_path_of(&dir.path().join(file));
        assert_eq!(module.join("::"), expected);
    }
}
