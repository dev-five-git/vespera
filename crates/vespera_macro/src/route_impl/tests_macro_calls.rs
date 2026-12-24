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
            .with_token_of(call, "list", &macros, "async fn ")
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

/// A macro that is given a name and writes another handler beside it.
const NAMED: &str = "\
macro_rules! named {
    ($name:tt, $path:literal) => {
        pub async fn $name() {}
        pub async fn one() {}
        pub async fn ping() {}
    };
}
";
const NAMED_CALL: &str = "named!(list, \"/cat\");\n";

/// Expands the handler `name` below `#[route(<attribute>)]` with an `fn` the macro call
/// `fn_of` writes. The call `name_of` writes the name (`0`: it is given), which stands
/// after `mark` of `file`.
fn expand_named(
    krate: &Crate,
    (name, attribute): (&str, &str),
    [fn_of, name_of]: [u32; 2],
    (file, mark): (&str, &str),
) {
    let _site = expand_at(krate.file("macros.rs"), 4)
        .with_token_of(name_of, name, &krate.file(file), mark)
        .with_token("\"/cat\"", &krate.file("routes/cats.rs"), "named!(")
        .in_call(fn_of);
    let item = format!("pub async fn {name}() {{}}");
    bump_epoch();
    process_route_attribute(attribute.parse().unwrap(), item.parse().unwrap()).unwrap();
}

/// Name, file and macro call of the stored handlers.
fn placed() -> Vec<(String, String, Option<u32>)> {
    let entries = stored().into_iter();
    let entries = entries.map(|(name, file, call, _)| (name, file, call));
    entries.collect()
}

fn named_crate() -> Crate {
    let krate = Crate::new();
    std::fs::write(krate.file("macros.rs"), NAMED).unwrap();
    std::fs::write(krate.file("routes/cats.rs"), NAMED_CALL).unwrap();
    krate
}

/// A name given as a `tt` that the macro writes twice, or hands on to another one, is
/// said to stand in the macro. Its handler is one of the call all the same: named in the
/// warning, and told where it is by another item.
#[test]
fn a_name_at_second_hand_is_one_of_the_call() {
    const CALL: u32 = 7_200_401;
    let krate = named_crate();
    let in_macro = ("macros.rs", "async fn ");
    expand_named(&krate, ("list", "get"), [CALL, 0], in_macro);
    let list = |file: &str, call| ("list".to_owned(), file.to_owned(), call);
    assert_eq!(placed(), [list("macros.rs", Some(CALL))]);
    let scanned = [(krate.file("routes/cats.rs"), 0)];
    let warning = module_fns::unplaced(&current_crate_routes(), &scanned).unwrap();
    assert!(
        warning.contains("not served by this app: `list`"),
        "{warning}"
    );

    let given = ("one", "get, path = \"/cat\"");
    expand_named(&krate, given, [CALL, CALL], in_macro);
    let one = ("one".to_owned(), "cats.rs".to_owned(), None);
    assert_eq!(placed(), [list("cats.rs", None), one]);
}

/// The name a call hands to the macro tells the other items where the call is, those
/// expanded before it included.
#[test]
fn a_name_that_is_given_tells_the_others() {
    const CALL: u32 = 7_200_411;
    let krate = named_crate();
    let in_macro = ("macros.rs", "async fn ");
    expand_named(&krate, ("ping", "get"), [CALL, CALL], in_macro);
    assert_eq!(placed()[0].2, Some(CALL));
    let at_the_call = ("routes/cats.rs", "named!(");
    expand_named(&krate, ("list", "get"), [CALL, 0], at_the_call);
    expand_named(&krate, ("one", "get"), [CALL, CALL], in_macro);
    let stored = placed();
    assert_eq!(stored.len(), 3);
    for (name, file, call) in stored {
        assert_eq!((file.as_str(), call), ("cats.rs", None), "{name}");
    }
}

/// A macro that calls another one with a name of its own is at the place of that call:
/// what tells one of them tells the other.
#[rstest]
#[case::by_the_inner_call([7_200_422, 0], [7_200_421, 7_200_423])]
#[case::by_the_outer_call([7_200_431, 7_200_431], [7_200_432, 7_200_431])]
fn a_macro_calling_another_one_is_at_one_place(#[case] told: [u32; 2], #[case] ping: [u32; 2]) {
    let krate = named_crate();
    let in_macro = ("macros.rs", "async fn ");
    // The inner call of the first case is given its name by the outer one of `ping`.
    let [inner, outer] = [told[0], ping[1]];
    expand_named(&krate, ("list", "get"), [inner, outer], in_macro);
    expand_named(&krate, ("ping", "get"), ping, in_macro);
    assert!(placed().iter().all(|(_, _, call)| call.is_some()));
    expand_named(&krate, ("one", "get, path = \"/cat\""), told, in_macro);
    for (name, file, call) in placed() {
        assert_eq!((file.as_str(), call), ("cats.rs", None), "{name}");
    }
}

/// One called in an inline module is no route: no path leads `vespera!` to it, and the
/// macro of another file gives its author no line to move. The build says so where the
/// file is a route file, unless only a test has the module.
#[rstest]
#[case::of_a_test("/probe", 7_200_101, None)]
#[case::of_any_module("/inner", 7_200_102, Some("inner"))]
fn a_handler_written_in_an_inline_module_is_left_out(
    #[case] path: &str,
    #[case] call: u32,
    #[case] module: Option<&str>,
) {
    let krate = Crate::new();
    krate.expand(call, None);
    assert_eq!(stored().len(), 1);
    krate.expand(call, Some(path));
    assert_eq!(stored(), []);

    let warning = |file: &str| module_fns::in_a_module(&[(krate.file(file), 0)]);
    assert_eq!(warning("routes/mod.rs"), None);
    let cats = krate.file("routes/cats.rs");
    // `list` is told its place by `one`.
    let expected = module.map(|module| {
        let place = format!("(`mod {module}` of {})", cats.display());
        format!("warning: vespera: not served by this app: `one` {place}, `list` {place}")
    });
    let said = warning("routes/cats.rs");
    let named = said.as_deref().and_then(|said| said.split(". Only").next());
    assert_eq!(named, expected.as_deref());
    warn_unplaced(&[], &[(cats, 0)]);
}

/// Of a handler nothing tells the place of the last call is kept, as if one call wrote
/// it again. It is named once, unless the file of the macro is a route file. So it is
/// by a compiler whose spans give no number of the call.
#[rstest]
#[case::by_number(7_200_201, 7_200_202)]
#[case::without_a_number(0, 0)]
fn a_handler_without_a_place_is_named(#[case] first: u32, #[case] last: u32) {
    let krate = Crate::new();
    krate.expand(first, None);
    krate.expand(last, None);
    let routes = current_crate_routes();
    let calls: Vec<_> = routes.iter().map(|route| route.macro_call).collect();
    assert_eq!(calls, [Some(last)]);

    let scanned = |name: &str| [(krate.file(name), 0)];
    let text = module_fns::unplaced(&routes, &scanned("routes/cats.rs")).unwrap();
    assert!(
        text.starts_with("warning: vespera: not served by this app: `list` (macro in "),
        "{text}"
    );
    assert_eq!(text.matches("`list`").count(), 1);
    assert_eq!(module_fns::unplaced(&routes, &scanned("macros.rs")), None);
    warn_unplaced(&routes, &scanned("routes/cats.rs"));
    warn_unplaced(&[], &[]);
}
