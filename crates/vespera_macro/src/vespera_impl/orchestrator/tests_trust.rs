//! M1: what `vespera!` / `export_app!` keep across builds is never served for
//! other content because a file's mtime and length happen to match
//! (`crate::trust`): a rewrite with the stat restored inside the racy window is
//! seen, an aged file is trusted by its metadata alone, a hit that had to read
//! a file re-records what it can trust now, and `VESPERA_CACHE_VERIFY=content`
//! trusts nothing.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::*;
use crate::router_codegen::InfoArgs;
use crate::schema_macro::file_cache::bump_epoch;
use crate::trust::test_support::{backdate_tree, set_mtime};

const LIST: &str = "#[vespera::route(get)] pub async fn list_users() {}\n";
/// The same length, another operation.
const FIND: &str = "#[vespera::route(get)] pub async fn find_users() {}\n";

/// A one-route app writing `openapi.json` into its own temp manifest dir: the
/// directory (what [`build`] expands), the route file and the output.
fn app(dir: &TempDir) -> (&Path, PathBuf, PathBuf) {
    let route = dir.path().join("users.rs");
    fs::write(&route, LIST).unwrap();
    (dir.path(), route, dir.path().join("openapi.json"))
}

/// `run` as a later rustc process runs it: on a fresh thread (nothing an
/// earlier build read is cached), with the caller's environment overrides.
fn in_fresh_process<T: Send>(run: impl FnOnce() -> T + Send) -> T {
    let env = crate::env_access::test_env::snapshot();
    std::thread::scope(|scope| {
        let process = scope.spawn(|| {
            crate::env_access::test_env::install(env);
            bump_epoch();
            run()
        });
        process.join().unwrap()
    })
}

/// One build of the app in `dir`: the expansion, and what it counted.
fn build(dir: &Path) -> String {
    in_fresh_process(|| {
        let processed = ProcessedVesperaInput {
            folder_name: dir.to_string_lossy().to_string(),
            openapi_file_names: vec![dir.join("openapi.json").to_string_lossy().to_string()],
            title: Some("Trust".to_string()),
            version: Some("1.0.0".to_string()),
            info: InfoArgs::default(),
            ..ProcessedVesperaInput::default()
        };
        process_vespera_macro(&processed, &HashMap::new(), &[], Span::call_site())
            .expect("vespera! expands");
        crate::vespera_impl::profile::take_summary()
    })
}

fn cache_of(manifest: &Path) -> PathBuf {
    let dir = crate::vespera_impl::path_utils::find_target_dir(manifest).join("vespera");
    fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "cache"))
        .expect("the first expansion writes a route cache")
}

/// `content` written to `path` with the mtime `path` had before.
fn rewrite_keeping_mtime(path: &Path, content: &str) {
    let modified = fs::metadata(path).unwrap().modified().unwrap();
    fs::write(path, content).unwrap();
    set_mtime(path, modified);
}

/// A route file rewritten with the same length and its mtime restored right
/// after the build that read it: the stat reads as before, the route cache is
/// not served.
#[test]
fn a_route_file_rewritten_inside_the_racy_window_is_scanned_again() {
    let dir = TempDir::new().unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let (processed, route, openapi) = app(&dir);
    crate::trust::test_support::make_racy(&route);
    build(processed);
    assert!(fs::read_to_string(&openapi).unwrap().contains("list_users"));
    assert!(
        fs::read_to_string(cache_of(dir.path()))
            .unwrap()
            .contains("[null,"),
        "the fresh route file is recorded without a trusted fingerprint"
    );

    rewrite_keeping_mtime(&route, FIND);
    let counters = build(processed);
    let written = fs::read_to_string(&openapi).unwrap();
    assert!(
        written.contains("find_users") && !written.contains("list_users"),
        "{written}"
    );
    assert!(!counters.contains("content_verify=0"), "{counters}");
}

/// Aged files: the hit is `stat`-only. A touched route file (another mtime,
/// the same content) is verified by content and the cache restamped, not
/// regenerated. A rewrite with the mtime restored is seen through the change
/// time where the platform has one, and everywhere in content mode.
#[test]
fn aged_route_files_are_trusted_until_their_content_changes() {
    let dir = TempDir::new().unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let (processed, route, openapi) = app(&dir);
    build(processed);
    backdate_tree(dir.path());
    // The first later hit verifies by content and records what it can trust.
    let counters = build(processed);
    assert!(!counters.contains("content_verify=0"), "{counters}");
    let cache = cache_of(dir.path());
    assert!(!fs::read_to_string(&cache).unwrap().contains("[null,"));
    crate::vespera_impl::cache::mark_cache_hit_probe(&cache);
    let counters = build(processed);
    assert!(
        counters.contains("file_read=1 "),
        "only the cache: {counters}"
    );
    assert!(counters.contains("content_verify=0"), "{counters}");
    assert!(fs::read_to_string(&cache).unwrap().contains("hit_probe"));

    // Touched: verified by content, restamped (the probe goes with the
    // rewritten header), and the next hit is stat-only again.
    let aged = fs::metadata(&route).unwrap().modified().unwrap();
    let touched = aged - std::time::Duration::from_secs(60);
    set_mtime(&route, touched);
    let counters = build(processed);
    assert!(counters.contains("content_verify=1"), "{counters}");
    assert!(
        counters.contains("spec_serialize=1"),
        "the header only: {counters}"
    );
    assert!(!fs::read_to_string(&cache).unwrap().contains("hit_probe"));
    assert!(build(processed).contains("content_verify=0"));

    // Rewritten, the mtime restored.
    fs::write(&route, FIND).unwrap();
    set_mtime(&route, touched);
    build(processed);
    assert_eq!(
        fs::read_to_string(&openapi).unwrap().contains("find_users"),
        cfg!(unix),
        "the change time tells where the platform exposes it"
    );
    let _mode = crate::env_access::test_env::set_var("VESPERA_CACHE_VERIFY", "content");
    build(processed);
    assert!(fs::read_to_string(&openapi).unwrap().contains("find_users"));
    // Content mode records no fingerprint and verifies every time.
    assert!(
        fs::read_to_string(cache_of(dir.path()))
            .unwrap()
            .contains("[null,")
    );
    assert!(!build(processed).contains("content_verify=0"));
}

/// `openapi.json` hand-edited to the same length (its mtime restored, inside
/// the racy window of the build that wrote it): the hit restores it.
#[test]
fn an_output_edited_to_the_same_length_is_restored() {
    let dir = TempDir::new().unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let (processed, _, openapi) = app(&dir);
    build(processed);
    let written = fs::read_to_string(&openapi).unwrap();
    let edited = written.replace("list_users", "LIST_USERS");
    assert_eq!(edited.len(), written.len());
    assert_ne!(edited, written);

    rewrite_keeping_mtime(&openapi, &edited);
    build(processed);
    assert_eq!(
        fs::read_to_string(&openapi).unwrap(),
        written,
        "racy window"
    );

    // Aged and re-recorded, then edited again with the old mtime restored.
    backdate_tree(dir.path());
    build(processed);
    assert!(build(processed).contains("file_read=1 "), "stat-only");
    rewrite_keeping_mtime(&openapi, &edited);
    build(processed);
    assert_eq!(
        fs::read_to_string(&openapi).unwrap() == written,
        cfg!(unix),
        "the change time tells where the platform exposes it"
    );
    let _mode = crate::env_access::test_env::set_var("VESPERA_CACHE_VERIFY", "content");
    build(processed);
    assert_eq!(fs::read_to_string(&openapi).unwrap(), written);
}

/// `export_app!`: the include copy is trusted at once, by its old time. The hit
/// after the files aged verifies it and the published sidecar by content once,
/// re-records their fingerprints, and the next hit reads neither.
#[test]
fn an_export_hit_restamps_what_it_verified_by_content() {
    let temp = TempDir::new().unwrap();
    let routes = temp.path().join("src/routes");
    fs::create_dir_all(&routes).unwrap();
    fs::write(routes.join("mod.rs"), "// empty routes").unwrap();
    let _env_guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
    let folder = routes.to_string_lossy().into_owned();
    let export = || {
        in_fresh_process(|| {
            let name: syn::Ident = syn::parse_quote!(TrustApp);
            let manifest = temp.path().to_string_lossy();
            let tokens = process_export_app(
                &name,
                &folder,
                &HashMap::new(),
                &manifest,
                &[],
                "",
                Span::call_site(),
            );
            (
                tokens.expect("export expands").to_string(),
                crate::vespera_impl::profile::take_summary(),
            )
        })
    };
    let (first, _) = export();
    let cache = get_export_cache_path("TrustApp", &folder, "");
    let header = || fs::read_to_string(&cache).unwrap();
    let unknown = ["spec_json_fingerprint", "include_fingerprint"]
        .map(|name| header().contains(&format!("\"{name}\":null")));
    assert_eq!(unknown, [true, false], "{}", header());

    backdate_tree(temp.path());
    let (again, counters) = export();
    assert_eq!(again, first);
    assert!(!counters.contains("content_verify=0"), "{counters}");
    assert!(
        !header().contains("\"include_fingerprint\":null"),
        "{}",
        header()
    );
    assert!(
        !header().contains("\"spec_json_fingerprint\":null"),
        "{}",
        header()
    );

    crate::vespera_impl::cache::mark_cache_hit_probe(&cache);
    let (again, counters) = export();
    assert_eq!(again, first);
    assert!(counters.contains("content_verify=0"), "{counters}");
    assert!(header().contains("hit_probe"), "nothing to re-record");
}
