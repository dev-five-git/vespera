//! A warm `vespera!` cache hit trusts the recorded metadata fingerprints of its
//! `openapi.json` outputs: intact outputs (and the pretty sidecar they would be
//! restored from) are not read, while a deleted or edited output is rewritten.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::*;
use crate::router_codegen::InfoArgs;

/// A one-route app writing `openapi.json` into its own temp manifest dir.
fn app(dir: &TempDir) -> (ProcessedVesperaInput, PathBuf) {
    fs::write(
        dir.path().join("users.rs"),
        "pub async fn list_users() -> String { \"users\".to_string() }\n",
    )
    .unwrap();
    let openapi = dir.path().join("openapi.json");
    let processed = ProcessedVesperaInput {
        folder_name: dir.path().to_string_lossy().to_string(),
        openapi_file_names: vec![openapi.to_string_lossy().to_string()],
        title: Some("Outputs".to_string()),
        version: Some("1.0.0".to_string()),
        info: InfoArgs::default(),
        ..ProcessedVesperaInput::default()
    };
    (processed, openapi)
}

fn compiled_with(args: &str) -> crate::env_access::test_env::EnvGuard {
    crate::env_access::test_env::set_var(crate::env_access::COMPILER_ARGS_KEY, args)
}

fn expand(processed: &ProcessedVesperaInput) {
    process_vespera_macro(processed, &HashMap::new(), &[], Span::call_site())
        .expect("vespera! expands");
}

/// The crate as a later build finds it: every file old enough for its metadata
/// to be trusted, and one hit behind it that recorded the fingerprints the
/// build that wrote the files could not trust yet (`crate::trust`).
fn settle(dir: &TempDir, processed: &ProcessedVesperaInput) {
    crate::trust::test_support::backdate_tree(dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    expand(processed);
    crate::schema_macro::file_cache::bump_epoch();
}

/// The route cache file, marked so that a miss (which rewrites it) is told apart
/// from a hit (which leaves it untouched).
fn mark_cache(manifest: &Path) -> PathBuf {
    let dir = crate::vespera_impl::path_utils::find_target_dir(manifest).join("vespera");
    let cache = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "cache"))
        .expect("the first expansion writes a route cache");
    crate::vespera_impl::cache::mark_cache_hit_probe(&cache);
    cache
}

fn pretty_sidecars(manifest: &Path) -> Vec<PathBuf> {
    let dir = crate::vespera_impl::path_utils::find_target_dir(manifest).join("vespera");
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("openapi_pretty-"))
        })
        .collect()
}

#[test]
fn intact_outputs_are_not_read_on_a_hit() {
    let dir = TempDir::new().unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let (processed, openapi) = app(&dir);
    expand(&processed);
    let written = fs::read_to_string(&openapi).unwrap();
    settle(&dir, &processed);
    let cache = mark_cache(dir.path());
    // Without the pretty sidecar a hit that read it would fall back to a miss.
    for sidecar in pretty_sidecars(dir.path()) {
        fs::remove_file(sidecar).unwrap();
    }
    expand(&processed);
    assert!(
        fs::read_to_string(&cache).unwrap().contains("hit_probe"),
        "intact outputs keep the hit without the pretty sidecar"
    );
    assert_eq!(fs::read_to_string(&openapi).unwrap(), written);
}

#[rstest::rstest]
#[case::deleted(None)]
#[case::edited(Some("{\"edited\": true}"))]
fn a_deleted_or_edited_output_is_rewritten_on_a_hit(#[case] replacement: Option<&str>) {
    let dir = TempDir::new().unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let (processed, openapi) = app(&dir);
    expand(&processed);
    let written = fs::read_to_string(&openapi).unwrap();
    let cache = mark_cache(dir.path());
    match replacement {
        None => fs::remove_file(&openapi).unwrap(),
        Some(text) => fs::write(&openapi, text).unwrap(),
    }
    expand(&processed);
    assert!(
        fs::read_to_string(&cache).unwrap().contains("hit_probe"),
        "the output is restored from the cache, not regenerated"
    );
    assert_eq!(fs::read_to_string(&openapi).unwrap(), written);
}

/// The tools of the flagged routes are part of the expansion, with a document written
/// or not, and a hit has them from the cache.
#[cfg(feature = "mcp")]
#[rstest::rstest]
#[case::with_a_document(true)]
#[case::without_a_document(false)]
fn a_hit_has_the_tools_of_the_miss(#[case] document: bool) {
    let dir = TempDir::new().unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let (mut processed, _) = app(&dir);
    if !document {
        processed.openapi_file_names.clear();
    }
    let users = dir.path().join("users.rs");
    let source = "#[vespera::route(get, mcp = \"users.list\")]\n\
                  pub async fn list_users() -> String { \"users\".to_string() }\n";
    fs::write(users, source).unwrap();
    let expansion = || {
        process_vespera_macro(&processed, &HashMap::new(), &[], Span::call_site())
            .expect("vespera! expands")
            .to_string()
    };
    let first = expansion();
    assert!(first.contains(r#". mcp (& ["{\"instructions\""#), "{first}");
    assert!(first.contains(r#"\"name\":\"users.list\""#), "{first}");
    let cache = mark_cache(dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    assert_eq!(expansion(), first);
    assert!(fs::read_to_string(cache).unwrap().contains("hit_probe"));
}

/// The key of the cache covers the merged specs, so a hit parses none of them:
/// what the check of them found on the miss is emitted again.
#[test]
fn a_hit_of_a_merging_app_parses_no_merged_spec() {
    let dir = TempDir::new().unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let (mut processed, _) = app(&dir);
    processed.folder_name = "routes".to_owned();
    processed.merge = vec![syn::parse_quote!(child::ChildApp)];
    fs::create_dir_all(dir.path().join("src/routes")).unwrap();
    fs::write(
        dir.path().join("src/routes/users.rs"),
        "#[cfg(feature = \"admin\")]\n#[vespera::route(delete)]\npub async fn purge() {}\n",
    )
    .unwrap();
    let vespera_dir = crate::vespera_impl::path_utils::find_target_dir(dir.path()).join("vespera");
    fs::create_dir_all(&vespera_dir).unwrap();
    let child =
        crate::vespera_impl::merge_lookup::child_spec_path(&vespera_dir, "child", "ChildApp");
    let spec = |method: &str| {
        let info = r#""info": {"title": "child", "version": "1"}"#;
        let paths = format!(r#""paths": {{"/users": {{"{method}": {{"responses": {{}}}}}}}}"#);
        format!(r#"{{"openapi": "3.1.0", {info}, {paths}}}"#)
    };
    fs::write(&child, spec("delete")).unwrap();
    let tokens = || {
        crate::schema_macro::file_cache::bump_epoch();
        let tokens = process_vespera_macro(&processed, &HashMap::new(), &[], Span::call_site());
        let counters = crate::vespera_impl::profile::take_summary();
        (tokens.expect("vespera! expands").to_string(), counters)
    };
    let (miss, counters) = tokens();
    assert!(miss.contains("compile_error"), "{miss}");
    assert!(!counters.contains("merge_parse=0 "), "{counters}");
    let (hit, counters) = tokens();
    assert_eq!(hit, miss);
    assert!(counters.contains("merge_parse=0 "), "{counters}");
    // Another spec is another key.
    fs::write(&child, spec("put")).unwrap();
    let (miss, counters) = tokens();
    assert!(!miss.contains("compile_error"), "{miss}");
    assert!(!counters.contains("merge_parse=0 "), "{counters}");
}

/// A miss that regenerates the same specs (an edit that changes no route)
/// trusts the stale cache's record: no output or sidecar is compared or
/// rewritten, every mtime stays, and the expansion is unchanged. An output or
/// sidecar that lost its recorded fingerprint is still written again.
#[rstest::rstest]
#[case::all_intact(false, false)]
#[case::output_edited(true, false)]
#[case::sidecars_deleted(false, true)]
fn a_miss_with_unchanged_specs_rewrites_nothing_intact(
    #[case] edit_output: bool,
    #[case] delete_sidecars: bool,
) {
    let dir = TempDir::new().unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let _optimised = compiled_with("rustc\n-C\nopt-level=3");
    let (mut processed, openapi) = app(&dir);
    processed.docs_url = Some("/docs".to_string());
    let tokens = || {
        process_vespera_macro(&processed, &HashMap::new(), &[], Span::call_site())
            .expect("vespera! expands")
            .to_string()
    };
    let first = tokens();
    let written = fs::read_to_string(&openapi).unwrap();
    settle(&dir, &processed);
    let vespera_dir = crate::vespera_impl::path_utils::find_target_dir(dir.path()).join("vespera");
    let sidecars = || -> Vec<(PathBuf, std::time::SystemTime)> {
        let mut files: Vec<_> = fs::read_dir(&vespera_dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|ext| ext == "json" || ext == "bin")
            })
            .map(|path| {
                let modified = fs::metadata(&path).unwrap().modified().unwrap();
                (path, modified)
            })
            .collect();
        files.sort();
        files
    };
    let before = sidecars();
    assert_eq!(before.len(), 3, "pretty + embed sidecars + gzip bundle");
    if edit_output {
        fs::write(&openapi, "{}").unwrap();
    }
    if delete_sidecars {
        for (path, _) in &before {
            fs::remove_file(path).unwrap();
        }
    }
    let output_mtime = fs::metadata(&openapi).unwrap().modified().unwrap();
    // A new helper in the route file: a miss with the same specs.
    let route = dir.path().join("users.rs");
    let source = fs::read_to_string(&route).unwrap();
    fs::write(&route, format!("{source}fn helper() {{}}\n")).unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    assert_eq!(tokens(), first);
    let counters = crate::vespera_impl::profile::take_summary();
    assert_eq!(fs::read_to_string(&openapi).unwrap(), written);
    if edit_output || delete_sidecars {
        assert!(!counters.contains("file_write=0"), "{counters}");
    } else {
        assert!(
            counters.contains("file_compare=0 file_write=0"),
            "{counters}"
        );
        assert_eq!(
            fs::metadata(&openapi).unwrap().modified().unwrap(),
            output_mtime
        );
        assert_eq!(sidecars(), before);
    }
    // The cache recorded the files as they are now: the next run is a hit.
    let cache = mark_cache(dir.path());
    assert_eq!(tokens(), first);
    assert!(fs::read_to_string(&cache).unwrap().contains("hit_probe"));
}

/// A build without optimisation leaves the documents to the runtime and makes no
/// bundle. It shares the cache with an optimised one, whose hit makes the bundle
/// from the embedded spec and records it; neither turns the other's build into a
/// miss.
#[test]
fn builds_with_and_without_a_bundle_share_the_cache() {
    let dir = TempDir::new().unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let (mut processed, _) = app(&dir);
    processed.docs_url = Some("/docs".to_string());
    // The tokens of a build, and whether it was a hit.
    let build = |args: &str| {
        let _args = compiled_with(args);
        crate::schema_macro::file_cache::bump_epoch();
        let _ = crate::vespera_impl::profile::take_summary();
        let tokens = process_vespera_macro(&processed, &HashMap::new(), &[], Span::call_site())
            .expect("vespera! expands")
            .to_string();
        // The document and the cache; a hit writes at most the latter.
        let counters = crate::vespera_impl::profile::take_summary();
        (tokens, !counters.contains("spec_serialize=2 "))
    };
    let bundles = || {
        let target = crate::vespera_impl::path_utils::find_target_dir(dir.path());
        let files = fs::read_dir(target.join("vespera")).unwrap().flatten();
        let names = files.map(|entry| entry.path());
        let bundle = |path: &PathBuf| path.extension().is_some_and(|ext| ext == "bin");
        names.filter(bundle).collect::<Vec<_>>()
    };
    let (plain, optimised) = ("rustc", "rustc\n-C\nopt-level=3");

    let (lazy, hit) = build(plain);
    assert!(lazy.contains("Gzip :: Lazy") && !hit, "{lazy}");
    assert_eq!(bundles(), [] as [PathBuf; 0]);

    let (embedded, hit) = build(optimised);
    assert!(embedded.contains("include_bytes") && hit, "{embedded}");
    let [bundle] = &bundles()[..] else {
        panic!("one bundle: {:?}", bundles());
    };

    // A damaged one is made again, and nobody else's build is a miss.
    let made = fs::read(bundle).unwrap();
    crate::trust::test_support::backdate_tree(dir.path());
    assert_eq!(build(optimised), (embedded.clone(), true));
    fs::write(bundle, "damaged").unwrap();
    assert_eq!(build(optimised), (embedded.clone(), true));
    assert_eq!(fs::read(bundle).unwrap(), made);
    assert_eq!(build(plain), (lazy, true));
    assert_eq!(build(optimised), (embedded.clone(), true));

    // Without the spec to make it from, the hit is a miss.
    let written = |ext: &str| {
        let files = fs::read_dir(bundle.parent().unwrap()).unwrap().flatten();
        let paths = files.map(|entry| entry.path());
        paths
            .filter(|path| path.to_string_lossy().ends_with(ext))
            .collect::<Vec<_>>()
    };
    for path in written(".bin").iter().chain(&written(".json")) {
        fs::remove_file(path).unwrap();
    }
    assert_eq!(build(optimised), (embedded, false));
    assert_eq!(fs::read(bundle).unwrap(), made);
}

/// The files the generated code includes are inputs of the crate to cargo, which
/// compiles it again when one is newer than the start of the build that read it:
/// the build that wrote it. So they are old from the start, and the build after
/// one that changed the document has nothing to do.
#[test]
fn what_the_code_includes_is_older_than_the_build() {
    let dir = TempDir::new().unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let _args = compiled_with("rustc\n-C\nopt-level=3");
    let (mut processed, openapi) = app(&dir);
    processed.docs_url = Some("/docs".to_string());
    let started = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    let router = process_vespera_macro(&processed, &HashMap::new(), &[], Span::call_site())
        .expect("vespera! expands");
    let export = process_export_app(
        &syn::parse_quote!(OldApp),
        &processed.folder_name,
        &HashMap::new(),
        &dir.path().to_string_lossy(),
        &[],
        "",
        Span::call_site(),
    )
    .expect("export_app! expands");
    for (tokens, files) in [(router, 2), (export, 1)] {
        let tokens = tokens.to_string();
        let included = tokens
            .split('"')
            .filter(|text| [".json", ".bin"].iter().any(|ext| text.ends_with(ext)));
        let times: Vec<_> = included
            .map(|file| fs::metadata(file).unwrap().modified().unwrap())
            .collect();
        assert_eq!(times.len(), files, "{tokens}");
        assert!(times.iter().all(|time| *time < started), "{times:?}");
    }
    // The document of the user has the time it was written at.
    assert!(fs::metadata(openapi).unwrap().modified().unwrap() > started);
}
