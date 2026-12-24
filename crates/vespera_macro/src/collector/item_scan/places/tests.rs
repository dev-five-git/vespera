use std::ops::Range;

use rstest::rstest;
use syn::{ext::IdentExt as _, spanned::Spanned as _};

use super::*;
use crate::collector::test_scope::GatedItems;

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

/// Every type and macro call of a parsed file.
#[derive(Default)]
struct Spots {
    /// Name, position and, at module level, the inline modules around it.
    types: Vec<(String, Position, Option<Vec<String>>)>,
    /// The module-level macro calls, with the same.
    macros: Vec<(Range<Position>, Vec<String>)>,
    chain: Vec<String>,
    /// How many items that are no modules are around.
    depth: usize,
}

impl<'ast> syn::visit::Visit<'ast> for Spots {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        let start = |span: proc_macro2::Span| (span.start().line, span.start().column);
        match item {
            syn::Item::Mod(module) if self.depth == 0 => {
                self.chain.push(module.ident.unraw().to_string());
                syn::visit::visit_item(self, item);
                self.chain.pop();
                return;
            }
            syn::Item::Struct(syn::ItemStruct { ident, .. })
            | syn::Item::Enum(syn::ItemEnum { ident, .. }) => {
                let chain = (self.depth == 0).then(|| self.chain.clone());
                self.types
                    .push((ident.to_string(), start(ident.span()), chain));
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
        syn::visit::visit_item(self, item);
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

/// The walk places every module-level type where the parse of the file does, in
/// the module its line gives, and gates it as the parse does; a type anywhere
/// else has no place.
pub(in crate::collector::item_scan) fn assert_placed_like_the_parse(source: &str) {
    let ast = syn::parse_file(source).expect("the source parses");
    let places = places(source);
    let gated = GatedItems::of(&ast);
    let mut spots = Spots::default();
    syn::visit::Visit::visit_file(&mut spots, &ast);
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

#[test]
fn the_source_above_is_placed_like_the_parse() {
    assert_placed_like_the_parse(SOURCE);
    assert_placed_like_the_parse(&SOURCE.replace('\n', "\r\n"));
    assert_placed_like_the_parse("mod a { struct A; } struct Top; mod b { struct B; }");
}
