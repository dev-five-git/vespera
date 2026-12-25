//! The route files whose handlers read no type without `Schema`, told without
//! a parse of them.
//!
//! In the usual crate every type a handler reads derives `Schema`. The derives
//! have stored each with the place it is declared at, `#[route]` the signature
//! of each handler, and the collector knows what a file imports and declares
//! (`collector::FileScope`), so the words of the signatures are looked up there.
//! What is not that plain (a handler that is not stored or shares its name with
//! one of another signature, a type of a route file no derive stored) is left to
//! the parse: a file may be parsed for nothing, never settled for nothing.

use crate::gather::Gather as _;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;

use crate::collector::{FileScope, one_signature};
use crate::metadata::{CollectedMetadata, RouteMetadata, StructMetadata};
use crate::openapi_generator::{PathKeys, Words, before_return, declared_ident, next_path};
use crate::route_impl::StoredRouteInfo;

/// The files of `metadata.routes` no handler of which can break the rule of the
/// parent module. `modules`: the file of each route module.
pub(super) fn settled_files<'a>(
    metadata: &'a CollectedMetadata,
    route_storage: &'a [StoredRouteInfo],
    modules: &HashMap<&'a str, &'a str>,
) -> HashSet<&'a str> {
    let mut keys = PathKeys::new();
    let mut stored: HashMap<Rc<str>, Vec<&StoredRouteInfo>> = HashMap::new();
    for route in route_storage {
        if let Some(file) = &route.file_path {
            stored.entry(keys.of(file)).or_default().push(route);
        }
    }
    let mut files: HashMap<&str, Vec<&RouteMetadata>> = HashMap::new();
    for route in metadata.routes.iter().chain(&metadata.documented_twins) {
        files.entry(&route.file_path).or_default().push(route);
    }

    let mut settled = HashSet::new();
    // The types of route files the signatures name: the key of the file each is
    // declared in, and the file whose handler names it.
    let mut named: HashMap<String, Vec<(Rc<str>, &str)>> = HashMap::new();
    for (file, routes) in files {
        let stored = stored.get(&keys.of(file)).map_or(&[][..], Vec::as_slice);
        if let Some(types) = named_types(file, &routes, stored, modules) {
            settled.insert(file);
            for (declared_in, name) in types {
                let uses = named.entry(name).or_default();
                uses.push((keys.of(declared_in), file));
            }
        }
    }
    for meta in &metadata.structs {
        if let Some(uses) = named.get_mut(declared_ident(meta))
            && let Some(file) = top_level_file(meta)
        {
            let key = keys.of(file);
            uses.retain(|(declared_in, _)| *declared_in != key);
        }
    }
    // What is left is declared by no derive.
    for (_, file) in named.values().flatten() {
        settled.remove(file);
    }
    settled
}

/// The file `meta` is declared in, outside its inline modules.
fn top_level_file(meta: &StructMetadata) -> Option<&str> {
    let (located, position) = meta.source_identity.as_deref()?.rsplit_once('@')?;
    let file = located.rsplit_once("::")?.0;
    let line = position.split_once(':')?.0.parse().ok()?;
    let modules = FileScope::of(Path::new(file))?.modules_at(line)?;
    modules.is_empty().then_some(file)
}

/// The types of route files the parameters of the handlers of `file` can name,
/// each with the file that declares it. `routes` are the routes of the file,
/// `stored` its stored handlers. `None` when it takes a parse to tell.
fn named_types<'a>(
    file: &'a str,
    routes: &[&RouteMetadata],
    stored: &[&StoredRouteInfo],
    modules: &HashMap<&'a str, &'a str>,
) -> Option<Vec<(&'a str, String)>> {
    let unraw = |name: &'_ str| name.trim_start_matches("r#").to_owned();
    let scope = FileScope::of(Path::new(file))?;
    let mut handlers: HashMap<&str, usize> = HashMap::new();
    for name in scope.handlers() {
        *handlers.entry(name).or_default() += 1;
    }
    let signed: HashSet<String> = stored.iter().map(|it| unraw(&it.fn_name)).collect();
    let module = routes.first()?.module_path.as_str();
    let plain = routes.iter().all(|route| {
        let name = unraw(&route.function_name);
        let alone = handlers.get(name.as_str()) == Some(&1);
        route.module_path == module
            && signed.contains(&name)
            && (alone || one_signature(Path::new(file), &name))
    });
    if !plain {
        return None;
    }

    let mut words = HashSet::new();
    let mut types = Vec::new();
    for route in stored {
        let signature = before_return(&route.fn_sig_str);
        let parameters = &signature[signature.find('(').unwrap_or_default()..];
        // A raw ident is more than one word.
        if parameters.contains("r#") {
            return None;
        }
        words.extend(Words(parameters));
        let mut at = 0;
        while let Some((path, written)) = next_path(parameters, at) {
            at = written.end;
            types.extend(route_type(&crate_path(&path, module), modules));
        }
    }
    let declared = scope.types().iter();
    let declared = declared.filter(|name| words.contains(name.as_str()));
    types.extend(declared.map(|name| (file, name.clone())));
    for import in scope.imports() {
        if import.chain.is_empty() && words.contains(import.name.as_str()) {
            let path = crate_path(&import.path, module);
            // A route module: what the signature names through it is not told.
            if modules.contains_key(path.join("::").as_str()) {
                return None;
            }
            types.extend(route_type(&path, modules));
        }
    }
    Some(types)
}

/// The segments of `path`, written in the module `current`, from the crate root;
/// none for a path into another crate or above the root.
fn crate_path<'p>(path: &'p [impl AsRef<str>], current: &'p str) -> Vec<&'p str> {
    let mut path = path.iter().map(AsRef::as_ref);
    let first = path.next().unwrap_or_default();
    let mut module: Vec<&str> = match first {
        "crate" => Vec::new(),
        "self" | "super" => current.split("::").into_list(),
        _ => return Vec::new(),
    };
    if first == "super" {
        module.pop();
    }
    for segment in path {
        if segment != "super" {
            module.push(segment);
        } else if module.pop().is_none() {
            return Vec::new();
        }
    }
    module
}

/// The item `path` (from the crate root) names, with its file, when its module
/// is a route module.
fn route_type<'a>(path: &[&str], modules: &HashMap<&'a str, &'a str>) -> Option<(&'a str, String)> {
    let (name, module) = path.split_last()?;
    let file = modules.get(module.join("::").as_str())?;
    Some((*file, (*name).to_owned()))
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use syn::ext::IdentExt;

    use super::*;
    use crate::parser::extractor_validation::{
        route_module_files, validate_schema_backed_extractors_with_cache,
    };
    use crate::schema_macro::file_cache::bump_epoch;

    /// A crate of route files, with what its `#[route]`s and derives stored.
    struct Crate {
        _dir: tempfile::TempDir,
        metadata: CollectedMetadata,
        stored: Vec<StoredRouteInfo>,
    }

    /// The crate of the route files `(module, source)`: `src/routes/<module>.rs`.
    fn crate_of(files: &[(&str, &str)]) -> Crate {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("src/routes");
        std::fs::create_dir_all(&folder).unwrap();
        let mut metadata = CollectedMetadata::new();
        let mut stored = Vec::new();
        for (module, source) in files {
            let path = folder.join(format!("{module}.rs"));
            std::fs::write(&path, source).unwrap();
            let file = path.to_string_lossy().into_owned();
            // The compiler spells the path with its own separators.
            let spelled = file.replace('\\', "/");
            for item in syn::parse_file(source).unwrap().items {
                match item {
                    syn::Item::Fn(handler) if !handler.attrs.is_empty() => {
                        let name = handler.sig.ident.to_string();
                        metadata.routes.push(RouteMetadata {
                            function_name: name.clone(),
                            module_path: format!("routes::{module}"),
                            file_path: file.clone(),
                            ..route()
                        });
                        let sig = &handler.sig;
                        stored.push(StoredRouteInfo {
                            fn_name: name,
                            file_path: Some(spelled.clone()),
                            fn_sig_str: quote::quote!(#sig).to_string(),
                            ..StoredRouteInfo::default()
                        });
                    }
                    item => metadata.structs.extend(derived(&item, &spelled)),
                }
            }
        }
        bump_epoch();
        Crate {
            _dir: dir,
            metadata,
            stored,
        }
    }

    fn route() -> RouteMetadata {
        serde_json::from_str(
            r#"{"method": "get", "path": "/", "function_name": "", "module_path": "", "file_path": ""}"#,
        )
        .unwrap()
    }

    /// The entry the derive of `item` stores, or of the item in the module it is.
    fn derived(item: &syn::Item, file: &str) -> Option<StructMetadata> {
        let (ident, attrs) = match item {
            syn::Item::Struct(item) => (&item.ident, &item.attrs),
            syn::Item::Enum(item) => (&item.ident, &item.attrs),
            syn::Item::Mod(item) => return derived(&item.content.as_ref()?.1[0], file),
            _ => return None,
        };
        let derives = quote::quote!(#(#attrs)*).to_string().contains("Schema");
        let at = ident.span().start();
        let identity = format!("{file}::{ident}@{}:{}", at.line, at.column);
        let meta = StructMetadata::new(ident.unraw().to_string(), String::new());
        derives.then(|| meta.with_source_identity(identity))
    }

    impl Crate {
        /// The modules of the settled files, sorted.
        fn settled(&self) -> Vec<String> {
            let modules = route_module_files(&self.metadata);
            let settled = settled_files(&self.metadata, &self.stored, &modules);
            let module = |file: &str| {
                Path::new(file)
                    .file_stem()
                    .unwrap()
                    .to_string_lossy()
                    .into()
            };
            let mut names: Vec<String> = settled.into_iter().map(module).collect();
            names.sort_unstable();
            names
        }

        /// What the parse of every file finds, and what is left of it.
        fn verdicts(&self) -> [Option<String>; 2] {
            let checked = |stored: &[StoredRouteInfo]| {
                let files = HashMap::new();
                validate_schema_backed_extractors_with_cache(&self.metadata, &files, stored)
                    .err()
                    .map(|error| error.to_string())
            };
            [checked(&[]), checked(&self.stored)]
        }
    }

    const OTHER: &str = "#[derive(Schema)] pub struct Shown; pub struct Hidden;
        #[route] pub async fn other() {}";

    /// A file is settled when all its handlers name is stored by a derive, and
    /// never one the parse finds something in.
    #[rstest]
    #[case::derived(
        "#[derive(Clone, vespera::Schema)] struct Body { a: u8 }
        #[route] pub async fn f(Json(b): Json<Body>) -> Json<Body> {}",
        true
    )]
    #[case::plain(
        "struct Body { a: u8 } #[route] pub async fn f(Json(b): Json<Body>) {}",
        false
    )]
    #[case::only_returned(
        "struct Page(u8);
        #[route] pub async fn f(Path(id): Path<u32>) -> Result<Json<Page>, ()> {}",
        true
    )]
    #[case::enum_in_a_list(
        "enum Kind { A } #[route] pub async fn f(Json(b): Json<Vec<Kind>>) {}",
        false
    )]
    #[case::raw(
        "struct r#type { a: u8 } #[route] pub async fn f(Json(b): Json<r#type>) {}",
        false
    )]
    #[case::raw_handler("#[route] pub async fn r#type(Path(id): Path<u32>) {}", true)]
    #[case::derived_in_a_module(
        "mod m { #[derive(Schema)] pub struct Body; } struct Body;
        #[route] pub async fn f(Json(b): Json<Body>) {}",
        false
    )]
    #[case::twins(
        "#[derive(Schema)] struct Body; struct Other;
        #[cfg(a)] #[route] pub async fn f(Json(b): Json<Body>) {}
        #[cfg(not(a))] #[route] pub async fn f(Json(b): Json<Other>) {}",
        false
    )]
    #[case::twins_written_alike(
        "#[derive(Schema)] struct Body;
        #[cfg(a)] #[route] pub async fn f(Json(b): Json<Body>) {}
        #[cfg(not(a))] #[route] pub async fn f(Json(b): Json<Body>) { drop(b) }",
        true
    )]
    #[case::plain_twins_written_alike(
        "struct Body;
        #[cfg(a)] #[route] pub async fn f(Json(b): Json<Body>) {}
        #[cfg(not(a))] #[route] pub async fn f(Json(b): Json<Body>) { drop(b) }",
        false
    )]
    #[case::imported(
        "use crate::routes::other::{Hidden, Shown};
        #[route] pub async fn f(Json(b): Json<Shown>) {}",
        true
    )]
    #[case::imported_plain(
        "use super::other::{Hidden as Body, Shown};
        #[route] pub async fn f(Json(b): Json<Body>) {}",
        false
    )]
    #[case::elsewhere(
        "use crate::models::User; use super::super::Up; use super::super::super::Out;
        #[route] pub async fn f(Json(b): Json<User>, u: Query<Up>, o: Query<Out>) {}",
        true
    )]
    #[case::path(
        "#[route] pub async fn f(Json(b): Json<crate::routes::other::Shown>) {}",
        true
    )]
    #[case::path_to_plain(
        "#[route] pub async fn f(Json(b): Json<super::other::Hidden>) {}",
        false
    )]
    #[case::own_path(
        "struct Body; #[route] pub async fn f(Json(b): Json<self::Body>) {}",
        false
    )]
    #[case::state(
        "#[route] pub async fn f(State(s): State<crate::App>, b: serde_json::Value) {}",
        true
    )]
    #[case::through_a_module(
        "use super::other;
        #[route] pub async fn f(Json(b): Json<other::Hidden>) {}",
        false
    )]
    fn a_settled_file_is_one_the_parse_finds_nothing_in(#[case] source: &str, #[case] told: bool) {
        let files = crate_of(&[("other", OTHER), ("own", source)]);
        let expected: &[&str] = if told { &["other", "own"] } else { &["other"] };
        assert_eq!(files.settled(), expected);
        let [parsed, told] = files.verdicts();
        assert_eq!(parsed, told);
    }

    /// A test build stores the stand-in of a production handler: it tells about
    /// both where they are written alike.
    #[rstest]
    #[case::written_alike("Body", true)]
    #[case::of_another_type("Other", false)]
    fn the_twin_of_a_stored_handler(#[case] production: &str, #[case] alike: bool) {
        let source = format!(
            "#[derive(Schema)] struct Body; struct Other;
            #[cfg(test)] #[route] pub async fn f(Json(b): Json<Body>) {{}}
            #[cfg(not(test))] #[route] pub async fn f(Json(b): Json<{production}>) {{}}"
        );
        let mut files = crate_of(&[("own", &source)]);
        files.stored.pop();
        let twin = files.metadata.routes.pop().unwrap();
        files.metadata.documented_twins.push(twin);

        assert_eq!(files.settled().len(), usize::from(alike));
        let [parsed, told] = files.verdicts();
        assert_eq!(parsed.is_none(), alike);
        assert_eq!(parsed, told);
    }

    /// What the storage does not hold is told by the parse: a handler no
    /// `#[route]` stored, one read off the file beside its stored twin, one of an
    /// inline module, and a file that cannot be read.
    #[test]
    fn a_handler_that_is_not_plainly_stored_is_parsed() {
        let none: [&str; 0] = [];
        let source = "#[route] pub async fn f() {} #[route] pub async fn g() {}";
        let mut files = crate_of(&[("own", source)]);
        assert_eq!(files.settled(), ["own"]);

        let mut twin = files.metadata.routes[0].clone();
        "h".clone_into(&mut twin.function_name);
        files.metadata.documented_twins.push(twin);
        assert_eq!(files.settled(), none);
        files.metadata.documented_twins.clear();

        files.metadata.routes[1].module_path = "routes::own::inner".to_owned();
        assert_eq!(files.settled(), none);
        files.metadata.routes[1].module_path = "routes::own".to_owned();

        files.stored[1].file_path = None;
        assert_eq!(files.settled(), none);

        files.metadata.routes[0].file_path = "nowhere.rs".to_owned();
        files.metadata.routes.truncate(1);
        assert_eq!(files.settled(), none);
        assert_eq!(files.verdicts(), [None, None]);
    }
}
