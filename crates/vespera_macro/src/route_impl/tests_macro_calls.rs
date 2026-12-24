//! What `#[route]` stores of a handler a `macro_rules!` of another file writes.

use std::path::PathBuf;

use rstest::rstest;
use tempfile::TempDir;

use super::*;
use crate::env_access::test_env::set_var;
use crate::schema_macro::crate_layout::test_call_site::expand_at;
use crate::schema_macro::file_cache::bump_epoch;

const MACROS: &str = "\
macro_rules! crud {
    ($path:literal) => {
        #[vespera::route(get)]
        pub async fn list() -> Reply<u8> {}
        #[vespera::route(get, path = $path)]
        pub async fn one() {}
    };
}
";
const CATS: &str = "\
type Reply<T> = Result<Json<T>, CatError>;
crud!(\"/cat\");
#[cfg(test)]
mod tests {
    crud!(\"/probe\");
}
mod inner {
    crud!(\"/inner\");
}
";

/// A crate whose macro is in `src/macros.rs` and called in `src/routes/cats.rs`, which
/// this thread is compiling.
struct Crate {
    dir: TempDir,
    _manifest: crate::env_access::test_env::EnvGuard,
}

impl Crate {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("src/routes")).unwrap();
        for (name, text) in [
            ("lib.rs", "mod macros;\nmod routes;\n"),
            ("macros.rs", MACROS),
            ("routes/mod.rs", "pub mod cats;\n"),
            ("routes/cats.rs", CATS),
        ] {
            std::fs::write(dir.path().join("src").join(name), text).unwrap();
        }
        let manifest = set_var("CARGO_MANIFEST_DIR", dir.path());
        Self {
            dir,
            _manifest: manifest,
        }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join("src").join(name)
    }

    /// Expands `list` (given nothing) or `one` (given `path`) of the macro call with
    /// that number.
    fn expand(&self, call: u32, path: Option<&str>) {
        let macros = self.file("macros.rs");
        let quoted = format!("\"{}\"", path.unwrap_or("/cat"));
        let _site = expand_at(macros.clone(), 4)
            .with_token("list", &macros, "async fn ")
            .with_token(&quoted, &self.file("routes/cats.rs"), "crud!(")
            .in_call(call);
        // Read off a text, as the compiler's own tokens are: with a place.
        let given = format!("get, path = {quoted}");
        let (attribute, item) = path.map_or(("get", "pub async fn list() -> Reply<u8> {}"), |_| {
            (given.as_str(), "pub async fn one() {}")
        });
        bump_epoch();
        process_route_attribute(attribute.parse().unwrap(), item.parse().unwrap()).unwrap();
    }
}

/// The stored handlers: name, file, number of the macro call, signature.
fn stored() -> Vec<(String, String, Option<u32>, String)> {
    let routes = current_crate_routes();
    let entries = routes.iter().map(|route| {
        let file = PathBuf::from(route.file_path.clone().unwrap());
        let file = file.file_name().unwrap().to_string_lossy().into_owned();
        let signature = route.fn_sig_str.clone();
        (route.fn_name.clone(), file, route.macro_call, signature)
    });
    entries.collect()
}

/// All handlers of one call are stored in the file of the call, the ones expanded
/// before the item that tells where it is included.
#[test]
fn the_handlers_of_one_call_stand_together() {
    let krate = Crate::new();
    krate.expand(7_200_001, None);
    let [list] = &stored()[..] else {
        panic!("{:?}", stored());
    };
    assert_eq!((list.1.as_str(), list.2), ("macros.rs", Some(7_200_001)));

    krate.expand(7_200_001, Some("/cat"));
    krate.expand(7_200_001, None);
    let stored = stored();
    let files: Vec<_> = stored
        .iter()
        .map(|(name, file, call, _)| (name.as_str(), file.as_str(), *call))
        .collect();
    // The first one is told late, the last one at once: under rustc no handler is
    // expanded twice.
    assert_eq!(
        files,
        [
            ("list", "cats.rs", None),
            ("one", "cats.rs", None),
            ("list", "cats.rs", None)
        ]
    );
    // An alias is read in the file the handler stands in.
    for (name, _, _, signature) in &stored {
        assert_eq!(
            signature.contains("CatError"),
            name == "list",
            "{signature}"
        );
    }
    let routes = current_crate_routes();
    assert!(routes.iter().all(|route| !route.own_test_only));
}

/// The aliases of a signature are those of the file its handler stands in, also when that
/// is told late: one of the same name that another file has is none of them.
#[rstest]
#[case::told_later(Some("/cat"), "CatError")]
#[case::never_told(None, "OwnError")]
fn an_alias_is_read_where_the_handler_stands(#[case] path: Option<&str>, #[case] alias: &str) {
    let krate = Crate::new();
    let own = format!("type Reply<T> = Result<Json<T>, OwnError>;\n{MACROS}");
    std::fs::write(krate.file("macros.rs"), own).unwrap();
    let call = 7_200_300 + u32::from(path.is_some());
    krate.expand(call, None);
    if path.is_some() {
        krate.expand(call, path);
    }
    let (_, _, _, signature) = &stored()[0];
    assert!(signature.contains(alias), "{signature}");
}

/// One called in an inline module is no route: no path leads `vespera!` to it, and the
/// macro of another file gives its author no line to move.
#[rstest]
#[case::of_a_test("/probe", 7_200_101)]
#[case::of_any_module("/inner", 7_200_102)]
fn a_handler_written_in_an_inline_module_is_left_out(#[case] path: &str, #[case] call: u32) {
    let krate = Crate::new();
    krate.expand(call, None);
    assert_eq!(stored().len(), 1);
    krate.expand(call, Some(path));
    assert_eq!(stored(), []);
}

/// Of a handler nothing tells the place of the last call is kept, as if one call wrote
/// it again. It is named once, unless the file of the macro is a route file.
#[test]
fn a_handler_without_a_place_is_named() {
    let krate = Crate::new();
    krate.expand(7_200_201, None);
    krate.expand(7_200_202, None);
    let routes = current_crate_routes();
    let calls: Vec<_> = routes.iter().map(|route| route.macro_call).collect();
    assert_eq!(calls, [Some(7_200_202)]);

    let scanned = |name: &str| [(krate.file(name), 0)];
    let text = module_fns::unplaced(&routes, &scanned("routes/cats.rs")).unwrap();
    assert!(
        text.starts_with("warning: vespera: not served: `list` (macro in "),
        "{text}"
    );
    assert_eq!(text.matches("`list`").count(), 1);
    assert_eq!(module_fns::unplaced(&routes, &scanned("macros.rs")), None);
    warn_unplaced(&routes, &scanned("routes/cats.rs"));
    warn_unplaced(&[], &[]);
}
