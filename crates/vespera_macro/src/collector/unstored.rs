//! The handlers a build documents off their files, because no `#[route]` stored
//! them: their modules stand below the `vespera!`, or the test build compiles
//! them out (`#[cfg(not(test))]`).

use std::collections::{HashMap, HashSet};
use std::path::Path;

use super::file_facts::{self, RouteFn};
use super::module_scope::undecided_cfgs;
use super::module_tree::ModuleTable;
use super::test_scope::TestScope;
use super::{only_outside_test, route_file_key};
use crate::file_utils::file_to_segments;
use crate::metadata::{CollectedMetadata, TestOnlyRoute};
use crate::route_impl::StoredRouteInfo;
use crate::schema_macro::file_cache;

/// The files of the scan `files` this build documents such a handler of. What
/// it returns may be an alias, which any file of the crate can define and no
/// stored signature shows expanded: the route-cache key holds these files and
/// what their signatures expand to.
pub fn documented_off_file<'a>(
    folder_path: &Path,
    files: &[&'a Path],
    route_storage: &[StoredRouteInfo],
) -> Vec<&'a Path> {
    // The stored production handlers by file, however the compiler spells it.
    let mut by_path: HashMap<&str, HashSet<&str>> = HashMap::new();
    for route in route_storage.iter().filter(|route| !route.own_test_only) {
        if let Some(file) = route.file_path.as_deref() {
            let names = by_path.entry(file).or_default();
            names.insert(route.fn_name.trim_start_matches("r#"));
        }
    }
    let cwd = file_cache::current_dir();
    let mut stored: HashMap<String, HashSet<&str>> = HashMap::new();
    for (file, names) in by_path {
        let names_of_file = stored.entry(route_file_key(Path::new(file), &cwd));
        names_of_file.or_default().extend(names);
    }
    let modules = ModuleTable::shared(folder_path, files);
    let mut scope = None;
    let off_file = |file: &&Path| {
        let facts = file_facts::of(file).filter(|facts| !facts.route_fns.is_empty());
        let Some(facts) = facts else { return false };
        let stored = stored.get(&route_file_key(file, &cwd));
        let is_stored = |handler: &&RouteFn| {
            let name = handler.name.trim_start_matches("r#");
            stored.is_some_and(|names| names.contains(name))
        };
        let unstored = facts.route_fns.iter().filter(|it| !is_stored(it));
        let mut unstored = unstored.peekable();
        if unstored.peek().is_none() {
            return false;
        }
        let relative = file.strip_prefix(folder_path).unwrap_or(file);
        let chain = modules.cfg_predicates(&file_to_segments(relative, folder_path));
        let documented = |handler: &RouteFn| {
            let gates = [&chain, &facts.inner_cfgs, &handler.own_cfg].map(Vec::as_slice);
            let gates = undecided_cfgs(gates.concat());
            gates.is_empty() || only_outside_test(&gates)
        };
        unstored.any(documented)
            && !scope
                .get_or_insert_with(TestScope::current)
                .file_test_only(file)
    };
    files.iter().copied().filter(off_file).collect()
}

/// Leaves out of the document what `metadata` took off `file` since it held
/// `before` (routes, documented twins), when the file is test-only. Its gate can
/// stand above the route folder (`#[cfg(test)] mod routes;`), where the `mod`
/// chain of the file does not show it. The routes stay mounted, as the stored
/// ones of such a file do.
pub(super) fn leave_out_test_only(
    metadata: &mut CollectedMetadata,
    before: (usize, usize),
    file: &Path,
    scope: &mut TestScope,
) {
    let (routes, twins) = before;
    let now = (metadata.routes.len(), metadata.documented_twins.len());
    if now == before || !scope.file_test_only(file) {
        return;
    }
    metadata.documented_twins.truncate(twins);
    let left_out = metadata.routes.iter().skip(routes);
    let left_out = left_out.map(|route| TestOnlyRoute {
        file_path: route.file_path.clone(),
        function_name: route.function_name.clone(),
        method: route.method.to_ascii_lowercase(),
    });
    metadata.test_only_routes.extend(left_out);
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::env_access::test_env;

    const LIST: &str = "#[route(get)] pub async fn list() {}\n";
    const NOT_TEST: &str = "#[cfg(not(test))] #[route(post)] pub async fn list() {}\n";
    const TEST: &str = "#[cfg(test)] #[route(get)] pub async fn list() {}\n";
    const UNIX: &str = "#[cfg(unix)] #[route(get)] pub async fn list() {}\n";

    /// `stored`: whether `#[route]` stored a production `list`, a test-only one
    /// or none.
    #[rstest::rstest]
    #[case::stored("mod routes;", "mod users;", LIST, Some(false), false)]
    #[case::not_yet_stored("mod routes;", "mod users;", LIST, None, true)]
    #[case::raw_ident(
        "mod routes;",
        "mod users;",
        "#[route(get)] async fn r#list() {}",
        Some(false),
        false
    )]
    #[case::left_out_by_the_test_build("mod routes;", "mod users;", NOT_TEST, None, true)]
    #[case::its_test_twin_stored("mod routes;", "mod users;", NOT_TEST, Some(true), true)]
    #[case::kept_by_the_plain_build("mod routes;", "mod users;", NOT_TEST, Some(false), false)]
    #[case::a_test_handler("mod routes;", "mod users;", TEST, None, false)]
    #[case::a_gate_left_to_the_compiler("mod routes;", "mod users;", UNIX, None, false)]
    #[case::a_module_the_test_build_leaves_out(
        "mod routes;",
        "#[cfg(not(test))] mod users;",
        LIST,
        None,
        true
    )]
    #[case::a_module_left_to_the_compiler(
        "mod routes;",
        "#[cfg(unix)] mod users;",
        LIST,
        None,
        false
    )]
    #[case::a_test_only_module("mod routes;", "#[cfg(test)] mod users;", LIST, None, false)]
    #[case::a_test_only_folder("#[cfg(test)] mod routes;", "mod users;", LIST, None, false)]
    #[case::a_test_only_file(
        "mod routes;",
        "mod users;",
        "#![cfg(test)]\n#[route(get)] async fn list() {}",
        None,
        false
    )]
    #[case::no_handler("mod routes;", "mod users;", "pub async fn list() {}", None, false)]
    fn a_file_is_documented_off_its_text(
        #[case] root: &str,
        #[case] folder: &str,
        #[case] users: &str,
        #[case] stored: Option<bool>,
        #[case] off_file: bool,
    ) {
        let krate = tempfile::TempDir::new().unwrap();
        let routes = krate.path().join("src/routes");
        let file = routes.join("users.rs");
        fs::create_dir_all(&routes).unwrap();
        fs::write(krate.path().join("src/lib.rs"), root).unwrap();
        fs::write(routes.join("mod.rs"), folder).unwrap();
        fs::write(&file, users).unwrap();
        let _manifest = test_env::set_var("CARGO_MANIFEST_DIR", krate.path());
        file_cache::bump_epoch();
        let stored = stored.map(|own_test_only| StoredRouteInfo {
            fn_name: "list".to_owned(),
            file_path: Some(file.display().to_string()),
            own_test_only,
            ..StoredRouteInfo::default()
        });
        let stored: Vec<StoredRouteInfo> = stored.into_iter().collect();
        let gone = routes.join("gone.rs");
        let scan = [routes.join("mod.rs"), file.clone(), gone];
        let scan: Vec<&Path> = scan.iter().map(std::path::PathBuf::as_path).collect();
        let expected: Vec<&Path> = off_file.then_some(file.as_path()).into_iter().collect();
        assert_eq!(documented_off_file(&routes, &scan, &stored), expected);
    }
}
