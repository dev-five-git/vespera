use proc_macro2::TokenStream;
use quote::ToTokens as _;
use rstest::rstest;

use super::*;

/// Sources that make the walk choose: every item kind, and the places where a
/// `{ .. }` or a `;` does not end an item. `syn` parses each of them.
const SHAPES: &[&str] = &[
    "",
    "//! File docs.\n#![allow(dead_code)]\n#![cfg(test)]\n",
    "//! File docs.\n//! More.\nstruct A;\nmod b {\n#![cfg(test)]\n//! Docs.\nstruct B;\n}\n",
    "#![cfg(feature = \"x\")] mod a; mod b { mod c; } #[path = \"z.rs\"] pub(crate) mod d;",
    "mod r#match; mod r#type { fn r#fn() {} } unsafe mod a; unsafe mod b { struct A { a: u8 } }",
    "/// Docs.\n#[route(get, path = \"/a\")]\npub async fn a() -> u8 { 1 }",
    "pub(in crate::x) async fn a<T: Into<u8>>(t: T) -> u8 where T: Copy { mod inner {} fn b() {} 1 }",
    "const fn a() {} unsafe fn b() {} extern \"C\" fn c() {} pub const unsafe extern \"C\" fn d() {} extern fn e() {}",
    "async unsafe fn a() {} pub async fn b(x: [u8; { 1 + 1 }]) -> Buf<{ N }> { x }",
    "fn a() -> Pair<{ 1 }, { 2 }> { mod no {} } mod yes;",
    "fn a() where Buf<{ N }>: Sized, { } mod yes;",
    "const A: u8 = { 1; 2 }; const _: () = { mod no {} fn no() {} }; mod yes;",
    "static A: &str = \"mod no { fn x() {} }\"; static mut B: fn() = { fn c() {} c }; fn yes() {}",
    "type A<T> = [T; { 3 }]; type B = dyn Fn(u8) -> u8; fn yes() {}",
    "use a::{b, c::{self, d}}; pub use e as f; use ::g::*; extern crate h; extern crate i as j; fn yes() {}",
    "extern \"C\" { fn no(); static X: u8; } unsafe extern { fn no2(); } mod yes;",
    "struct A; struct B(u8, String); struct C<T>(T) where T: Copy; struct D { a: u8 } fn yes() {}",
    "struct A<const N: usize = { 3 }> { a: [u8; N] } struct B<const N: usize = { 3 }, T = u8> { t: T } fn yes() {}",
    "enum A { B = { 1 }, C { d: u8 } } union U { a: u8 } fn union() {} mod union {}",
    "trait A { fn no() {} } unsafe trait B: Copy { const N: usize = { 1 }; } trait C<const N: usize = { 1 }> {} fn yes() {}",
    "impl A { pub async fn no() {} } unsafe impl<T> Send for Buf<T, { N }> where T: Send {} impl !Sync for A {} fn yes() {}",
    "macro_rules! m { ($a:ident) => { mod $a {} }; } m! { b } m!(c); a::b::m![d]; ::a::m! { mod e; } fn yes() {}",
    "#[cfg(test)] mod tests { use super::*; #[test] fn no_route() {} mod nested { #[route] pub async fn x() {} } }",
    "fn a() { #![cfg(test)] //! Inner docs.\n #![allow(unused)] let x = 1; #[allow(x)] let y = 2; }",
    "mod a { #![cfg(test)] //! Docs.\n fn b() { #![cfg(unix)] } }",
    "fn a() { let x = '{'; let y = \"}\"; let z = r#\"}\"#; let l: &'static str = \"\"; } mod yes;",
    "#[cfg_attr(test, path = \"a.rs\")] mod a; #[cfg(all(test, unix))] mod b { #[path = \"c\"] mod c { mod d; } }",
    "#[test] fn a() {} #[tokio::test] async fn b() {} #[cfg(test)] #[route(post)] pub async fn c() {}",
];

/// The walk cuts a file where the parser does: as many items, each with the
/// text and the kind of the parsed one.
fn assert_cut_like_the_parser(source: &str) {
    let parsed = syn::parse_file(source).expect("the source parses");
    let found =
        Items::of(source, whole(source)).unwrap_or_else(|| panic!("the walk gave up on {source}"));
    assert_eq!(found.items.len(), parsed.items.len(), "{source}");
    for (item, parsed) in found.items.iter().zip(&parsed.items) {
        let cut: syn::Item = syn::parse_str(&source[item.start..item.end]).unwrap();
        assert_eq!(
            cut.to_token_stream().to_string(),
            parsed.to_token_stream().to_string(),
            "{source}"
        );
        let kind = match parsed {
            syn::Item::Mod(_) => Item::Mod,
            syn::Item::Fn(function) => {
                // Of a generic fn it is not known.
                let known = function.sig.generics.lt_token.is_none();
                let takes_arguments = known && !function.sig.inputs.is_empty();
                assert_eq!(item.arguments.is_some(), takes_arguments, "{source}");
                Item::Fn {
                    is_async: function.sig.asyncness.is_some(),
                }
            }
            syn::Item::Struct(_) => Item::Struct,
            syn::Item::Enum(_) => Item::Enum,
            syn::Item::Union(_) => Item::Union,
            syn::Item::Type(_) => Item::Alias,
            syn::Item::Use(_) => Item::Use,
            syn::Item::ExternCrate(_) => Item::ExternCrate,
            syn::Item::Impl(_) => Item::Impl,
            syn::Item::Trait(_) | syn::Item::TraitAlias(_) => Item::Trait,
            syn::Item::Macro(_) => Item::Macro,
            _ => Item::Other,
        };
        assert_eq!(item.item, kind, "{source}");
    }
}

/// The facts read off the scan are the facts read off the parse, but for the
/// places of the types, which only the scan has.
fn assert_same_facts(source: &str) {
    use crate::collector::file_facts::FileFacts;
    let parsed = |items: syn::File| Scan {
        names: Names::of(&items.items),
        items,
        places: None,
    };
    let unplaced = |scan: Scan| {
        FileFacts::of_scan(Scan {
            places: None,
            ..scan
        })
    };
    assert_eq!(
        scan(source).map(unplaced),
        file_cache::parse_content_shallow(source).map(|items| unplaced(parsed(items))),
        "{source}"
    );
}

/// `items` with what [`route_file`] leaves out left out of the parse.
fn without_unread(items: &mut [syn::Item], tests: bool) {
    let has = |attrs: &[syn::Attribute], text: &str| {
        let mut written = attrs
            .iter()
            .map(|attr| attr.meta.to_token_stream().to_string());
        written.any(|attribute| attribute == text)
    };
    for item in items {
        match item {
            syn::Item::Fn(function) => {
                let sig = &function.sig;
                let arguments = sig.generics.lt_token.is_none() && !sig.inputs.is_empty();
                if tests || arguments || sig.asyncness.is_some() || has(&function.attrs, "test") {
                    function.block.stmts.clear();
                }
            }
            syn::Item::Mod(module) => {
                let tests = tests || has(&module.attrs, "cfg (test)");
                if let Some((_, items)) = &mut module.content {
                    without_unread(items, tests);
                }
            }
            syn::Item::Struct(item) => {
                if let syn::Fields::Named(fields) = &mut item.fields {
                    fields.named.clear();
                }
            }
            syn::Item::Enum(item) => item.variants.clear(),
            syn::Item::Impl(item) => item.items.clear(),
            syn::Item::Trait(item) => item.items.clear(),
            _ => {}
        }
    }
}

/// `items` with what [`job_file`] leaves out left out of the parse.
fn only_job_items(items: &mut Vec<syn::Item>) {
    items.retain_mut(|item| match item {
        syn::Item::Fn(function) => {
            function.block.stmts.clear();
            true
        }
        syn::Item::Mod(module) => {
            if let Some((_, items)) = &mut module.content {
                only_job_items(items);
            }
            true
        }
        syn::Item::Use(_) => true,
        _ => false,
    });
}

/// The file its readers get is the parsed one without what it is said to leave
/// out.
fn assert_read_like_the_parse(source: &str) {
    let text = |file: Option<syn::File>| file.map(|file| file.to_token_stream().to_string());
    let without = |change: &dyn Fn(&mut Vec<syn::Item>)| {
        let mut parsed = syn::parse_file(source).expect("the source parses");
        change(&mut parsed.items);
        text(Some(parsed))
    };
    let routes = without(&|items| without_unread(items, false));
    assert_eq!(text(route_file(source)), routes, "{source}");
    assert_eq!(text(job_file(source)), without(&only_job_items), "{source}");
}

/// All of the walk's answers for one source are the parse's.
fn assert_like_the_parse(source: &str) {
    lexer::tests::assert_lexed_like_proc_macro2(source);
    assert_cut_like_the_parser(source);
    assert_same_facts(source);
    assert_read_like_the_parse(source);
    places::tests::assert_placed_like_the_parse(source);
}

#[test]
fn every_shape_is_cut_and_read_like_the_parse() {
    for source in SHAPES {
        assert_like_the_parse(source);
        assert_like_the_parse(&source.replace('\n', "\r\n"));
        // Beside each other, so the end of one is the start of the next.
        let joined = format!("mod before {{ {source} }}\n{source}\nfn after() {{}}");
        if !source.contains("#![") && !source.contains("//!") {
            assert_like_the_parse(&joined);
        }
    }
}

/// Every source file of this crate's collector and of the example app.
#[test]
fn real_files_are_cut_and_read_like_the_parse() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut read = 0;
    for dir in [
        manifest.join("src/collector"),
        manifest.join("../../examples/axum-example/src"),
    ] {
        for file in crate::file_utils::collect_files(&dir).unwrap() {
            if file.extension().is_some_and(|extension| extension == "rs") {
                let source = std::fs::read_to_string(&file).unwrap();
                assert_like_the_parse(&source);
                read += 1;
            }
        }
    }
    assert!(read > 50, "{read}");
}

/// What the walk does not expect is left to the parse, which knows a shebang,
/// a `fn` without a body and new syntax, and refuses the rest.
#[rstest]
#[case::shebang("#!/usr/bin/env run\nmod a;")]
#[case::bodiless_fn("fn a(); mod b;")]
#[case::const_trait("const trait A {} mod b;")]
#[case::macro_item("pub macro a() {} mod b;")]
#[case::auto_trait("auto trait A {} mod b;")]
#[case::stray_semicolon("mod a; ; mod b;")]
#[case::unended_const("const A: u8 = 1")]
#[case::unended_struct("struct A")]
#[case::mod_without_end("mod a mod b;")]
#[case::bare_mod("mod")]
#[case::bare_attribute("#[a]")]
#[case::attribute_without_brackets("#a mod b;")]
#[case::macro_without_arguments("m! mod a;")]
#[case::macro_without_semicolon("m!() mod a;")]
#[case::path_without_call("a::b mod c;")]
#[case::extern_only("extern")]
#[case::const_only("const")]
#[case::inner_attribute_later("mod a; #![b]")]
#[case::unbalanced("mod a {")]
fn what_the_walk_does_not_expect_is_parsed(#[case] source: &str) {
    let scanned = scan(source).and_then(|scan| scan.places);
    assert!(scanned.is_none(), "{source}");
    assert_same_facts(source);
    let text = |file: Option<syn::File>| file.map(|file| file.to_token_stream().to_string());
    let parsed = text(syn::parse_file(source).ok());
    assert_eq!(text(route_file(source)), parsed, "{source}");
    assert_eq!(text(job_file(source)), parsed, "{source}");
}

/// A syntax error inside an item the walk does not open costs the file its
/// facts no more: rustc reports it either way.
#[test]
fn an_error_in_another_item_keeps_the_facts() {
    let source = "struct A { a: } mod b; fn c(d: u8) { let = ; }";
    let scan = scan(source).unwrap();
    assert_eq!(scan.items.items.len(), 2);
    assert!(scan.places.is_some());
    assert_eq!(route_file(source).unwrap().items.len(), 3);
    assert_eq!(job_file(source).unwrap().items.len(), 2);
    assert!(route_file("struct A { a: u8 } fn").is_none());
}

/// Route file, then what an edit makes of it, and whether the document can
/// tell them apart.
const ROUTE: &str = r#"//! Docs.
use serde::Deserialize;
use vespera::Schema;

/// Lists.
#[vespera::route(get, path = "/a")]
pub async fn list(q: Query<Page>) -> Json<Vec<User>> {
    let rows = load(1).await;
    Json(rows)
}

fn default_limit() -> u32 { 10 }
fn load(limit: u32) -> u32 { limit }

type Rows = Vec<User>;
const LIMIT: u32 = 9;
vespera::schema_type!(Slim from Page, omit = ["limit"]);

#[derive(Schema, Deserialize)]
pub struct Page { #[serde(default = "default_limit")] pub limit: u32 }

impl Page {
    fn limit_of(&self) -> u32 { self.limit }
    fn preset() -> u32 { 7 }
}

pub mod v2 {
    #[vespera::route(get)]
    pub async fn list() -> &'static str { "v2" }
    pub fn preset() -> u8 { 1 }
}

#[cfg(test)]
mod tests {
    #[test]
    fn lists() { assert_eq!(1, 1); }
    fn fixture() -> u8 { 1 }
}
"#;

#[rstest]
#[case::nothing("", "", true)]
#[case::handler_body("load(1).await", "load(2).await; log()", true)]
#[case::handler_body_lines("let rows", "// First.\n\n    let rows", true)]
#[case::handler_body_item("let rows", "struct Local; mod x {} let rows", true)]
#[case::argument_fn_body("{ limit }", "{ limit + 1 }", true)]
#[case::method_body("{ self.limit }", "{ self.limit + 1 }", true)]
#[case::inline_module_handler_body("\"v2\"", "\"v3\"", true)]
#[case::test_body("assert_eq!(1, 1);", "assert_eq!(2, 2);", true)]
#[case::test_helper_body("fn lists() { assert_eq!(1, 1); }", "fn lists() {}", true)]
#[case::test_fixture_body("fixture() -> u8 { 1 }", "fixture() -> u8 { 2 }", true)]
#[case::comment("fn load(", "// A comment.\n/* And one. */ fn load(", true)]
#[case::first_line("//! Docs.", "// A comment.\n\n//! Docs.", true)]
#[case::layout("use serde::Deserialize;\n", "\n\nuse  serde::Deserialize;\n\n", true)]
#[case::tokens_apart("serde::Deserialize", "serde :: Deserialize", false)]
#[case::default_body("{ 10 }", "{ 20 }", false)]
#[case::default_method_body("{ 7 }", "{ 8 }", false)]
#[case::default_in_a_module("{ 1 }", "{ 2 }", false)]
#[case::file_docs("//! Docs.", "//! Other docs.", false)]
#[case::docs("/// Lists.", "/// Lists all.", false)]
#[case::body_docs("let rows", "#![doc = \"More.\"] let rows", false)]
#[case::route_argument("path = \"/a\"", "path = \"/b\"", false)]
#[case::method("route(get, path", "route(post, path", false)]
#[case::fn_name("fn list(q", "fn all(q", false)]
#[case::argument("Query<Page>", "Query<Other>", false)]
#[case::return_type("Json<Vec<User>>", "Json<User>", false)]
#[case::use_line("use vespera::Schema;", "use vespera::{Schema as S, Schema};", false)]
#[case::type_alias("type Rows = Vec<User>", "type Rows = Option<User>", false)]
#[case::constant("LIMIT: u32 = 9", "LIMIT: u32 = 8", false)]
#[case::macro_call("omit = [", "pick = [", false)]
#[case::field("pub limit: u32", "pub limit: u64", false)]
#[case::field_attribute("#[serde(default", "#[serde(rename = \"l\", default", false)]
#[case::derive("Schema, Deserialize)]", "Schema)]", false)]
#[case::module_name("mod v2", "mod v3", false)]
#[case::module_gate("#[cfg(test)]", "#[cfg(unix)]", false)]
#[case::no_longer_async("pub async fn list(q", "pub fn list(q", false)]
#[case::new_fn("fn load(", "fn new() {} fn load(", false)]
#[case::moved_out_of_the_module("}\n\n#[cfg(test)]", "\n#[cfg(test)]", false)]
fn the_document_hash_ignores_what_the_document_cannot_show(
    #[case] from: &str,
    #[case] to: &str,
    #[case] same: bool,
) {
    let edited = if from.is_empty() {
        ROUTE.to_owned()
    } else {
        assert!(ROUTE.contains(from), "{from}");
        ROUTE.replacen(from, to, 1)
    };
    let edited = if from.starts_with("}\n\n#[cfg") {
        format!("{edited}}}")
    } else {
        edited
    };
    assert!(edited.parse::<TokenStream>().is_ok(), "{edited}");
    assert_eq!(
        document_hash(&edited) == document_hash(ROUTE),
        same,
        "{edited}"
    );
}

/// Items the walk cannot cut are hashed whole, a text that does not lex byte by
/// byte.
#[test]
fn an_uncut_file_is_hashed_whole() {
    let hash = |body: &str| document_hash(&format!("auto trait A {{}} async fn a() {{ {body} }}"));
    assert_ne!(hash("1"), hash("2"));
    assert_eq!(hash("1"), hash("1 // Comment.\n"));
    assert_ne!(document_hash("fn a() { \""), document_hash("fn a() {  \""));
}

/// Only the inner attributes at the start of a body are the fn's: one after a
/// statement, or a `#` that starts none, is part of the body.
#[rstest]
#[case::attributes("#![a] //! b\n#![c] let x;", "#![a] //! b\n#![c] let y;", true)]
#[case::another_attribute("#![a] let x;", "#![b] let x;", false)]
#[case::outer_attribute("#[a] let x;", "#[b] let x;", true)]
#[case::no_attribute("# x", "# y", true)]
#[case::only_a_bang("#! x", "#! y", true)]
#[case::later("x; #![a]", "x; #![b]", true)]
fn inner_attributes_of_a_body_are_kept(
    #[case] left: &str,
    #[case] right: &str,
    #[case] same: bool,
) {
    let hash = |body: &str| document_hash(&format!("async fn a() {{ {body} }}"));
    assert_eq!(hash(left) == hash(right), same);
}

/// An item, or an attribute that gates one, is known by its words: tokens of their own, and
/// nothing where the text ends inside a token.
#[rstest]
#[case::nothing("", false)]
#[case::statements("let x = a.b(1); if x { y() } else { z![] }", false)]
#[case::a_nested_fn("let x = 1; { { fn b() {} } }", true)]
#[case::an_import("use a::B; B", true)]
#[case::a_gated_statement("#[cfg(test)] a()", true)]
#[case::a_conditional_attribute("#[cfg_attr(test, b)] a()", true)]
#[case::in_strings("a(\"fn\", b\"mod\", r#\"\" impl \"#, 'x', '\\'', c\"use\")", false)]
#[case::in_comments("a(); // fn b() {}\n /* mod c /* use d; */ */ b()", false)]
#[case::raw_and_longer_names("r#type + r#mod + structs + my_fn + fn_", false)]
#[case::a_label("'mod: loop { break 'mod }", false)]
#[case::an_unfinished_string("a \"b", true)]
#[case::an_unfinished_comment("a /* b", true)]
fn items_are_known_by_their_words(#[case] text: &str, #[case] expected: bool) {
    let held = [lexer::holds_item, lexer::holds_gate].map(|holds| holds(text, 0..text.len()));
    assert_eq!(held.contains(&true), expected);
    assert_eq!(lexer::holds_gated_item(text, 0..text.len()), expected);
}

/// A file declares no module without the word that takes: strings, comments and raw names
/// hold none. A script is not read.
#[rstest]
#[case::a_file("mod a;", true)]
#[case::in_a_body("fn a() { mod b {} }", true)]
#[case::written_by_a_macro("macro_rules! a { () => { mod b; } }", true)]
#[case::elsewhere(
    "// mod\n/* mod */ struct A; const B: &str = \"mod\"; type C = r#mod;",
    false
)]
#[case::after_a_byte_order_mark("\u{feff}struct A;", false)]
#[case::a_script("#!/usr/bin/env run\nstruct A;", true)]
fn files_that_may_declare_a_module(#[case] text: &str, #[case] expected: bool) {
    assert_eq!(names_modules(text), expected);
}
