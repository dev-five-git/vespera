//! The handlers a build documents off their files, because no `#[route]` stored
//! them: their modules stand below the `vespera!`, or the test build compiles
//! them out (`#[cfg(not(test))]`).

use crate::gather::Gather as _;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use syn::Item;

use super::file_facts::{self, RouteFn};
use super::gates::Served;
use super::module_scope::undecided_cfgs;
use super::module_tree::ModuleTable;
use super::route_file_key;
use super::test_scope::TestScope;
use crate::file_utils::file_to_segments;
use crate::metadata::{CollectedMetadata, TestOnlyRoute};
use crate::route_impl::{StoredRouteInfo, stored_signature_in};
use crate::schema_macro::file_cache;

/// Whether `file` of a route folder can be a module of the crate: a scan lists
/// the notes and the queries beside them as well.
fn is_module(file: &Path) -> bool {
    file.extension().is_some_and(|extension| extension == "rs")
}

/// The stored production handlers by the key of their file, however the compiler
/// spells it.
struct Stored<'a> {
    cwd: Arc<Path>,
    names: HashMap<String, HashSet<&'a str>>,
}

impl<'a> Stored<'a> {
    fn of(route_storage: &'a [StoredRouteInfo]) -> Self {
        let mut by_path: HashMap<&str, HashSet<&str>> = HashMap::new();
        for route in route_storage.iter().filter(|route| !route.own_test_only) {
            if let Some(file) = route.file_path.as_deref() {
                let names = by_path.entry(file).or_default();
                names.insert(route.fn_name.trim_start_matches("r#"));
            }
        }
        let cwd = file_cache::current_dir();
        let mut names: HashMap<String, HashSet<&str>> = HashMap::new();
        for (file, of_file) in by_path {
            let known = names.entry(route_file_key(Path::new(file), &cwd));
            known.or_default().extend(of_file);
        }
        Self { cwd, names }
    }

    /// Whether `#[route]` stored a handler of `file`, by its name.
    fn handlers_of<'s>(&'s self, file: &Path) -> impl Fn(&RouteFn) -> bool + use<'s, 'a> {
        let stored = self.names.get(&route_file_key(file, &self.cwd));
        move |handler| {
            let name = handler.name.trim_start_matches("r#");
            stored.is_some_and(|names| names.contains(name))
        }
    }
}

/// The handlers of `files` no `#[route]` stored, as it would store them, with what
/// tells the types they name: how those resolve is read by the document and shown by
/// neither the file nor a stored signature. One this build does not document (behind a
/// `#[cfg]`) is no exception.
pub fn unstored_handlers(
    files: &[&Path],
    route_storage: &[StoredRouteInfo],
) -> Vec<StoredRouteInfo> {
    let stored = Stored::of(route_storage);
    let mut handlers = Vec::new();
    // One parse of each `src/` file the alias resolutions of their returns read.
    crate::parser::with_parse_memo(|| {
        for file in files.iter().filter(|file| is_module(file)) {
            let is_stored = stored.handlers_of(file);
            let facts = file_facts::of(file);
            if facts.is_none_or(|facts| facts.route_fns.iter().all(&is_stored)) {
                continue;
            }
            let ast = file_facts::route_file(file);
            for item in ast.iter().flat_map(|ast| &ast.items) {
                if let Item::Fn(function) = item
                    && let Some(handler) = RouteFn::of(function).filter(|it| !is_stored(it))
                {
                    let file = Some(*file);
                    let sig = stored_signature_in(&function.sig, file, ast.as_ref());
                    handlers.push(StoredRouteInfo {
                        fn_name: handler.name,
                        typed_responses: handler.route.typed_responses,
                        file_path: file.map(|file| file.display().to_string()),
                        fn_sig_str: quote::quote!(#sig).to_string(),
                        ..StoredRouteInfo::default()
                    });
                }
            }
        }
    });
    handlers
}

/// The files of the scan `files` this build documents such a handler of. What
/// it returns may be an alias, which any file of the crate can define and no
/// stored signature shows expanded: the route-cache key holds these files and
/// what their signatures expand to.
pub fn documented_off_file<'a>(
    folder_path: &Path,
    files: &[&'a Path],
    route_storage: &[StoredRouteInfo],
) -> Vec<&'a Path> {
    let stored = Stored::of(route_storage);
    let modules = ModuleTable::shared(folder_path, files);
    let mut scope = None;
    let off_file = |file: &&Path| {
        let facts = file_facts::of(file).filter(|facts| !facts.route_fns.is_empty());
        let Some(facts) = facts else { return false };
        let is_stored = stored.handlers_of(file);
        let unstored = facts.route_fns.iter().filter(|it| !is_stored(it));
        let mut unstored = unstored.peekable();
        if unstored.peek().is_none() {
            return false;
        }
        let relative = file.strip_prefix(folder_path).unwrap_or(file);
        let chain = modules.cfg_predicates(&file_to_segments(relative, folder_path));
        let documented = |handler: &RouteFn| {
            let gates = [&chain, &facts.inner_cfgs, &handler.own_cfg].map(Vec::as_slice);
            Served::behind(&undecided_cfgs(gates.concat())).is_documented()
        };
        unstored.any(documented)
            && !scope
                .get_or_insert_with(TestScope::current)
                .file_test_only(file)
    };
    let scanned = files.iter().copied().filter(|file| is_module(file));
    scanned.filter(off_file).into_list()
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
        let notes = routes.join("notes.txt");
        fs::write(&notes, LIST).unwrap();
        let gone = routes.join("gone.rs");
        let scan = [routes.join("mod.rs"), file.clone(), gone, notes.clone()];
        let scan: Vec<&Path> = scan.iter().map(std::path::PathBuf::as_path).collect();
        let expected: Vec<&Path> = off_file.then_some(file.as_path()).into_iter().collect();
        assert_eq!(documented_off_file(&routes, &scan, &stored), expected);
        assert_eq!(unstored_handlers(&[&notes], &[]).len(), 0);
    }
}
