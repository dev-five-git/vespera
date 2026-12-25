use std::ops::Range;

use rstest::rstest;
use syn::{ext::IdentExt as _, spanned::Spanned as _};

use super::*;
use crate::collector::test_scope::GatedItems;
use crate::tree_walk::{Node, Reader, walk};

/// A token of a `macro_rules!` tells nothing of where the macro is called; the
/// arguments of a call and whatever else stands in the file do. The macro may be
/// written in the call of another one.
#[rstest]
#[case::the_body("struct Made", 0, true)]
#[case::another_macro_in_the_body("inner_macro", 0, true)]
#[case::the_name_of_the_macro("make", 0, true)]
#[case::the_call("make!(Given", 0, false)]
#[case::the_argument("Given", 0, false)]
#[case::a_type("struct Plain", 0, false)]
#[case::in_a_module("struct Deep", 0, true)]
#[case::a_call_beside_it("make!(Other", 0, false)]
#[case::in_a_call("struct Gated", 0, true)]
#[case::in_the_same_call("struct Tuple", 0, true)]
#[case::beside_it_in_the_call("struct Beside", 0, false)]
#[case::named_in_a_comment("struct Told", 0, false)]
#[case::past_the_call("struct Last", 0, false)]
fn a_position_in_a_macro_rules_is_known(
    #[case] text: &str,
    #[case] nth: usize,
    #[case] expected: bool,
) {
    let source = "\
macro_rules! make {
    ($n:ident) => {
        pub struct Made;
        macro_rules! inner_macro { () => {} }
    };
}
make!(Given);
struct Plain;
mod inner {
    #[macro_export]
    macro_rules! deep { () => { struct Deep; } }
    make!(Other);
}
cfg_if! {
    if #[cfg(unix)] {
        // macro_rules! no {
        struct Told;
        // }
        macro_rules! gated { () => { struct Gated; } }
        struct Beside;
    } else { macro_rules! tuple (() => { struct Tuple; }); }
}
struct Last;
";
    let places = places(source);
    assert_eq!(places.in_macro_rules(position(source, text, nth)), expected);
    let beside = places.at(position(source, "Beside", 0));
    assert_eq!(beside.map(|place| place.modules), Some(Vec::new()));
    let below = self::places("struct Above;\nmacro_rules! m { () => {} }\n");
    assert!(!below.in_macro_rules((1, 0)));
}

fn places(source: &str) -> Places {
    super::super::scan(source)
        .expect("the source parses")
        .places
        .expect("the walk reads it")
}

/// The position of the `nth` place `name` is written in `source`.
fn position(source: &str, name: &str, nth: usize) -> Position {
    let source = source.trim_start_matches('\u{feff}');
    let at = source.match_indices(name).nth(nth).unwrap().0;
    let line_start = source[..at].rfind('\n').map_or(0, |end| end + 1);
    (
        source[..at].matches('\n').count() + 1,
        source[line_start..at].chars().count(),
    )
}

const SOURCE: &str = r#"//! Docs.
use a::Top as Other;

#[derive(Schema)]
pub struct Top { a: u8 }

#[cfg(test)]
pub enum TestOnly { A }

#[cfg_attr(test, derive(Schema))]
struct TestDerive;

#[cfg(feature = "test")]
struct Feature;

pub mod outer {
    schema_type!(Dto from Top,
        name = "DtoName");

    /* ü */ pub struct Größe;

    mod r#type { pub struct Deep; }

    #[cfg(test)]
    mod gated { pub struct Nested; made!(Made); }

    mod inner_gated {
        #![cfg(test)]
        pub struct Inner;
    }
}

#[cfg(test)]
schema_type!(TestDto from Top);

fn handler() { struct Local; }
pub struct After;
"#;

#[rstest]
#[case::top("Top {", &[], false)]
#[case::gated("TestOnly", &[], true)]
#[case::gated_derive("TestDerive", &[], true)]
#[case::a_feature_named_test("Feature;", &[], false)]
#[case::macro_argument("Dto from", &["outer"], false)]
#[case::macro_second_line("name =", &["outer"], false)]
#[case::after_wide_characters("Größe", &["outer"], false)]
#[case::raw_module("Deep", &["outer", "type"], false)]
#[case::in_a_gated_module("Nested", &["outer", "gated"], true)]
#[case::macro_in_a_gated_module("Made", &["outer", "gated"], true)]
#[case::inner_attribute("Inner", &["outer", "inner_gated"], true)]
#[case::gated_macro("TestDto", &[], true)]
#[case::after_everything("After", &[], false)]
fn a_type_is_placed(#[case] name: &str, #[case] modules: &[&str], #[case] test_only: bool) {
    for source in [SOURCE.to_owned(), format!("\u{feff}{SOURCE}")] {
        let position = position(&source, name, 0);
        let place = places(&source).at(position).expect(name);
        assert_eq!(place.modules, modules);
        assert_eq!(place.test_only, test_only);
    }
}

/// Anywhere else is no place of a type: a fn body, the space before one, the
/// character after its first.
#[test]
fn another_position_is_no_place() {
    let places = places(SOURCE);
    let (line, column) = position(SOURCE, "Top {", 0);
    assert!(places.at((line, column)).is_some());
    for other in [(line, column - 1), (line, column + 1), (line + 1, column)] {
        assert_eq!(places.at(other), None);
    }
    assert_eq!(places.at(position(SOURCE, "Local", 0)), None);
    assert_eq!(places.at((1, 0)), None);
    assert_eq!(places.at((900, 0)), None);
}

/// A module that shares a line with what stands beside it: the line does not
/// say which one a type is in, so the type has no place.
#[rstest]
#[case::module_first("mod a { struct A; } struct Top;", "Top", false)]
#[case::module_after("struct Top; mod a { struct A; }", "Top", false)]
#[case::in_the_module("struct Top; mod a { struct A; }", "A;", true)]
#[case::second_module("mod a { struct A; } mod b { struct B; }", "B;", false)]
#[case::own_line("mod a { struct A; }\nstruct Top;", "Top", true)]
#[case::closing_line("mod a {\n struct A;\n} struct Top;", "Top", false)]
fn a_shared_line_places_nothing(#[case] source: &str, #[case] name: &str, #[case] placed: bool) {
    let place = places(source).at(position(source, name, 0));
    assert_eq!(place.is_some(), placed);
}

/// Every type, macro call and module-level fn of a parsed file.
#[derive(Default)]
struct Spots {
    /// Name, position and, at module level, the inline modules around it.
    types: Vec<(String, Position, Option<Vec<String>>)>,
    /// The module-level macro calls, with the same.
    macros: Vec<(Range<Position>, Vec<String>)>,
    /// The module-level fns as [`functions`] lists them.
    functions: Vec<String>,
    chain: Vec<String>,
    /// How many items that are no modules are around.
    depth: usize,
}

impl Reader<'_> for Spots {
    fn read(&mut self, node: Node<'_>) {
        let Node::Item(item) = node else {
            return walk(self, node);
        };
        let start = |span: proc_macro2::Span| (span.start().line, span.start().column);
        match item {
            syn::Item::Mod(module) if self.depth == 0 => {
                self.chain.push(module.ident.unraw().to_string());
                walk(self, node);
                self.chain.pop();
                return;
            }
            syn::Item::Struct(syn::ItemStruct { ident, .. })
            | syn::Item::Enum(syn::ItemEnum { ident, .. }) => {
                let chain = (self.depth == 0).then(|| self.chain.clone());
                self.types
                    .push((ident.to_string(), start(ident.span()), chain));
            }
            syn::Item::Fn(function) if self.depth == 0 => {
                let name = &function.sig.ident;
                let (line, column) = start(name.span());
                let (module, name) = (self.chain.join("::"), name.unraw());
                let test = if crate::collector::test_scope::fn_test_only(&function.attrs) {
                    " test"
                } else {
                    ""
                };
                self.functions
                    .push(format!("{line}:{column} {module}/{name}{test}"));
            }
            syn::Item::Macro(call) if self.depth == 0 => {
                let end = call.span().end();
                self.macros.push((
                    start(call.mac.path.span())..(end.line, end.column),
                    self.chain.clone(),
                ));
            }
            _ => {}
        }
        self.depth += 1;
        walk(self, node);
        self.depth -= 1;
    }
}

/// The inline modules of `items` whose braces' lines hold `line`, the first one
/// of each level.
fn chain_of_line(items: &[syn::Item], line: usize) -> Vec<String> {
    for item in items {
        if let syn::Item::Mod(syn::ItemMod {
            ident,
            content: Some((brace, inner)),
            ..
        }) = item
            && (brace.span.open().start().line..=brace.span.close().end().line).contains(&line)
        {
            let mut chain = vec![ident.unraw().to_string()];
            chain.extend(chain_of_line(inner, line));
            return chain;
        }
    }
    Vec::new()
}

/// The fns `places` holds: `line:column module/name`, and `test` for one only a
/// test build has.
fn functions(places: &Places) -> Vec<String> {
    let functions = places.functions.iter().map(|function| {
        let (line, column) = function.at;
        let name = &function.name;
        let module = places.fn_module(name, function.at).unwrap();
        let test = if places.fn_test_only(name, function.at) {
            " test"
        } else {
            ""
        };
        format!("{line}:{column} {module}/{name}{test}")
    });
    functions.collect()
}

/// The walk places every module-level type where the parse of the file does, in
/// the module its line gives, and gates it as the parse does; a type anywhere
/// else has no place. The module-level fns are those of the parse.
pub(in crate::collector::item_scan) fn assert_placed_like_the_parse(source: &str) {
    let ast = syn::parse_file(source).expect("the source parses");
    let places = places(source);
    let gated = GatedItems::of(&ast);
    let mut spots = Spots::default();
    spots.read(Node::File(&ast));
    assert_eq!(functions(&places), spots.functions, "{source}");
    for (name, position, exact) in &spots.types {
        let by_line = chain_of_line(&ast.items, position.0);
        assert_eq!(places.modules_at(position.0), by_line, "{name} in {source}");
        let place = (exact.as_ref() == Some(&by_line)).then(|| Place {
            modules: by_line,
            test_only: gated.contains(name, *position),
        });
        assert_eq!(places.at(*position), place, "{name} in {source}");
    }
    for (call, exact) in &spots.macros {
        for position in [call.start, call.end] {
            let by_line = chain_of_line(&ast.items, position.0);
            let place = (*exact == by_line).then(|| Place {
                modules: by_line,
                test_only: gated.contains("", position),
            });
            assert_eq!(places.at(position), place, "{position:?} in {source}");
        }
    }
}

#[rstest]
#[case::top_level("fn a() {}\npub async fn b() {}", &["1:3 /a", "2:13 /b"])]
#[case::inline_modules(
    "mod v1 { fn a() {} pub mod admin { fn b() {} } fn c() {} } fn d() {}",
    &["1:12 v1/a", "1:38 v1::admin/b", "1:50 v1/c", "1:62 /d"]
)]
#[case::file_module("mod v1; fn a() {}", &["1:11 /a"])]
#[case::raw_names("mod r#type { fn r#match() {} }", &["1:16 type/match"])]
#[case::raw_keywords_declare_nothing("static r#fn: u8 = 1; use r#mod::a; fn b() {}", &["1:38 /b"])]
#[case::nested_fns_are_no_module_fns(
    "fn a() { fn b() {} mod m { fn c() {} } } impl S { fn d() {} } trait T { fn e(); }",
    &["1:3 /a"]
)]
#[case::extern_block("extern \"C\" { fn a(); } extern \"C\" fn b() {}", &["1:37 /b"])]
#[case::fn_pointers("type F = fn(u8) -> u8; const G: for<'a> fn(&'a u8) = g; fn g(_: &u8) {}", &["1:59 /g"])]
#[case::macros("macro_rules! m { ($n:ident) => { fn $n() {} fn x() {} } } m!(fn y); m! { fn z() {} }", &[])]
#[case::attributes("#[doc(fn a)] #[route(get, path = \"/fn b\")] pub async fn c() {}", &["1:56 /c"])]
#[case::comments_and_strings("// fn a\n/* mod m { */ const S: &str = \"fn b\"; fn /* x */ c() {}", &["2:49 /c"])]
#[case::byte_order_mark("\u{feff}fn a() {}", &["1:3 /a"])]
#[case::windows_lines("//! docs\r\n\r\nmod m {\r\n    fn a() {}\r\n}\r\n", &["4:7 m/a"])]
#[case::test_only(
    "#[cfg(test)] fn a() {} #[test] fn b() {} #[cfg(not(test))] fn a() {}",
    &["1:16 /a test", "1:34 /b test", "1:62 /a"]
)]
#[case::characters_not_bytes("/* 한글 */ fn a() {} fn 이름() {} fn b() {}", &["1:12 /a", "1:22 /이름", "1:33 /b"])]
fn a_fn_is_placed(#[case] source: &str, #[case] expected: &[&str]) {
    assert_placed_like_the_parse(source);
    let places = places(source);
    assert_eq!(functions(&places), expected);
    assert_eq!(places.fn_module("a", (1, 0)), None);
    let first = places.functions.first();
    let other_name = first.map(|function| places.fn_module("other", function.at));
    assert_eq!(other_name.flatten(), None);
}

/// A fn a macro call writes has the gate of the call. One in the body of another
/// has none that is known.
#[test]
fn a_fn_of_a_macro_call_is_gated_like_the_call() {
    let source = "#[cfg(test)] made!(a); made!(b); #[cfg(test)] fn c() { made!(d); fn e() {} }";
    let places = places(source);
    let gated = ["a);", "b);", "d);", "e()"].map(|name| {
        let position = position(source, name, 0);
        places.fn_test_only(&name[..1], position)
    });
    assert_eq!(gated, [true, false, false, false]);
}

/// The fns of a name are one signature where their text is, attributes and bodies
/// aside. Those of the modules are others.
#[rstest]
#[case::one("fn a() {}", true)]
#[case::none("fn b() {} mod m { fn a() {} }", false)]
#[case::twins("#[x] pub fn a(b: u8) { 1 } #[y]\npub fn a(b: u8) { 2 }", true)]
#[case::another_argument("fn a(b: u8) {} fn a(c: u8) {}", false)]
#[case::another_return_type("fn a() {} fn a() -> u8 {}", false)]
#[case::beside_a_module("mod m { fn a(b: u8) {} } fn a() {} fn b(b: u8) {}", true)]
#[case::byte_order_mark("\u{feff}fn a() {} fn a() {}", true)]
fn twins_of_one_signature(#[case] source: &str, #[case] expected: bool) {
    assert_eq!(places(source).one_signature(source, "a"), expected);
}

/// The names more than one module declares; the same module written twice (its
/// `#[cfg]` twins) is one.
#[rstest]
#[case::one_module("fn a() {} fn a() {}", &[])]
#[case::two_modules("mod v1 { fn a() {} fn b() {} } mod v2 { fn a() {} }", &["a"])]
#[case::file_and_module("fn a() {} mod v1 { fn a() {} fn b() {} }", &["a"])]
#[case::twins("#[cfg(x)] mod v1 { fn a() {} } #[cfg(not(x))] mod v1 { fn a() {} }", &[])]
fn a_fn_name_is_repeated(#[case] source: &str, #[case] expected: &[&str]) {
    let places = places(source);
    let mut repeated = vec!["a", "b", "c"];
    repeated.retain(|name| places.repeats_fn(name));
    assert_eq!(repeated, expected);
}

#[test]
fn the_source_above_is_placed_like_the_parse() {
    assert_placed_like_the_parse(SOURCE);
    assert_placed_like_the_parse(&SOURCE.replace('\n', "\r\n"));
    assert_placed_like_the_parse("mod a { struct A; } struct Top; mod b { struct B; }");
}
