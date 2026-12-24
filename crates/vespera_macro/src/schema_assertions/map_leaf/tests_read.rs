//! What is read off the text of a file is what its parse gives.

use std::path::Path;

use rstest::rstest;

use super::UseCollector;
use super::test_support::{collect, shown};
use crate::file_utils::rust_files;
use crate::schema_macro::file_cache::with_fallback_parse;

/// Every kind of item, wherever it may stand: `collect` reads each source both ways.
/// `expected` are the names of the bindings, declared items, gated names, inline modules and
/// declarations.
#[rstest]
#[case::imports(
    "use a::b; use ::c::{self, d as e, f::*, r#g, {h::{self as i}}}; pub use {j, k::l as _,};\nextern crate m; #[cfg(any())] extern crate n as o; use *; use {}; use p::{};",
    [10, 0, 0, 0, 0]
)]
#[case::items(
    "struct A; enum B {} union C { a: u8 } type D = u8; trait E {} trait F = E; mod g; mod h {}\nfn i() {} const J: u8 = 1; static K: u8 = 1; k! {} macro_rules! l { () => {} }",
    [0, 7, 0, 1, 2]
)]
#[case::compiled_out(
    "#[cfg(any())] use a::b; #[cfg(any())] struct A; #[cfg(any())] type B = u8; #[cfg(any())] mod c;\n#[cfg(any())] mod d { use e::f; #[derive(Serialize_repr)] enum G { H } mod i { struct J; fn k() { struct L; } } }\nmod m { #![cfg(any())] use n::o; struct P; }",
    [0, 0, 0, 0, 5]
)]
#[case::undecided(
    "#[cfg(unix)] use a::{b, c as d, e::*}; #[cfg(unix)] struct A; #[cfg(all(unix, any()))] enum B {}\n#[cfg(unix)] mod f { use g::h; #[cfg_attr(unix, cfg(windows))] type I = u8; }\nmod j { #![cfg(unix)] trait K {} }\n#[cfg(all())] struct L;",
    [4, 6, 7, 2, 3]
)]
#[case::derives(
    "#[derive(Schema)] struct A; #[derive(Clone, vespera::Schema, serde::Serialize)] struct B;\n#[cfg_attr(unix, derive(Schema, Multipart))] struct C; #[cfg_attr(any(), derive(Multipart))] struct D;\n#[cfg(all())] #[derive(Schema, Deserialize_repr)] enum E {} #[derive(r#Schema)] enum F {}\n#[cfg_attr(unix, doc = \"\", derive(Serialize), cfg_attr(windows, derive(Multipart)))] struct G;",
    [0, 7, 0, 0, 7]
)]
#[case::items_in_bodies(
    "use a::b; fn c() { use d::e; struct F; { enum G {} fn h() { type I = u8; } } }\nimpl J { fn k(&self) { use l::m as n; #[derive(Schema)] struct O; } const P: u8 = { struct Q; 1 }; }\ntrait R { fn s() { trait T {} mod u { struct V; } } }\nconst W: u8 = { enum X {} 1 }; static Y: [u8; { union Z { a: u8 } 1 }] = [1];",
    [3, 11, 0, 1, 6]
)]
#[case::items_in_heads(
    "struct A<const N: usize = { struct B; 1 }>(u8) where [u8; { enum C {} 1 }]: Sized; struct D;\nmod e { struct F([u8; { use g::h; struct I; 1 }]); struct J; }\nfn k(a: [u8; { type L = u8; 1 }]) {}\nimpl Trait<{ struct M; 1 }> for N {}",
    [1, 10, 0, 1, 8]
)]
#[case::gated_blocks(
    "#[cfg(unix)] fn a() { struct B; use c::d; }\n#[cfg(any())] fn e() { struct F; }\n#[cfg(any())] struct G([u8; { struct H; 1 }]);\n#[cfg(any())] mod i { fn j() { #[derive(Multipart)] struct K; use l::m; } }",
    [1, 2, 0, 0, 5]
)]
#[case::raw_names(
    "use r#a::r#b as r#c; struct r#type; mod r#mod { enum r#enum {} } type r#fn = u8;",
    [1, 4, 0, 1, 2]
)]
#[case::text_of_every_kind(
    "\u{feff}//! Docs.\n#![allow(unused)]\n/* a */ struct 가 { 나: u8 } /* 다 */ struct 라;\r\n\tpub(in crate::a) enum /* b */ B // c\n{ D(u8) }\n#[doc = \"cfg\"] /** cfg */ pub(crate) struct C(#[cfg(unix)] u8);",
    [0, 4, 0, 0, 4]
)]
fn the_text_gives_what_the_parse_gives(#[case] source: &str, #[case] expected: [usize; 5]) {
    let read = collect(source);
    let counts = [
        read.bindings.len(),
        read.declared.len(),
        read.gated.len(),
        read.inline_modules.len(),
        read.declarations.len(),
    ];
    assert_eq!(counts, expected);
}

/// Files made of every kind of item in every place an item can stand, from a fixed sequence.
#[test]
fn generated_files_read_like_their_parse() {
    /// `@` stands for items, `#` for attributes, `$` for a name.
    const ITEMS: &[&str] = &[
        "# struct $;",
        "# pub struct $ { a: u8, /* } */ b: Vec<$> }",
        "# pub(crate) struct $<T: Into<u8>>(T) where T: Copy;",
        "# enum $ { A, B(u8), C { d: $ } }",
        "# enum $ { A = { @ 1 } }",
        "# union $ { a: u8 }",
        "# type $ = Vec<$>;",
        "# type $ = [u8; { @ 1 }];",
        "# pub trait $: Sized { type A; const B: u8; fn c(&self) { @ } }",
        "# trait $ {}",
        "# mod $ { @ @ @ }",
        "# pub mod $ { #![allow(unused)] @ @ }",
        "# mod $;",
        "# use a::$;",
        "# pub use ::a::{$ as $, b::{self, $}, c::*};",
        "# use self::{self as $, super::$ as _};",
        "extern crate a as $;",
        "# extern crate $;",
        "# fn $() { @ let x = 1; @ }",
        "# pub async fn $<T>(t: T) -> u8 { t.into() }",
        "# const $: u8 = { @ 1 };",
        "const _: () = { @ };",
        "# static $: &str = \"struct A; // {\";",
        "# impl $ { fn a(&self) { @ } const B: u8 = 1; }",
        "impl<T> a::$<T> for $ { type A = u8; }",
        "m! { struct $; use a::$; }",
        "macro_rules! $ { () => { struct A; }; }",
        "# struct $<const N: usize = { @ 1 }>([u8; N]);",
        "extern \"C\" { # fn $(a: u8); }",
        "/* struct A; */",
        "// use a::b;\n",
    ];
    const ATTRIBUTES: &[&str] = &[
        "",
        "",
        "",
        "/// Docs with a `#[cfg(x)]`.\n",
        "#[derive(Schema)]",
        "#[derive(Clone, serde::Serialize, vespera::Schema)] #[serde(rename = \"cfg\")]",
        "#[derive(Serialize_repr, Deserialize_repr)]",
        "#[cfg(unix)]",
        "#[cfg(any())]",
        "#[cfg(all())] #[derive(Multipart)]",
        "#[cfg_attr(unix, derive(Schema, Serialize))]",
        "#[cfg_attr(any(), derive(Multipart))]",
        "#[cfg_attr(unix, cfg(windows))]",
        "#[cfg(all(unix, not(all())))]",
    ];
    const NAMES: &[&str] = &["A", "B", "C", "d", "r#type", "E1", "가"];
    /// The items the next numbers pick, no deeper than `depth`.
    fn written(template: &str, depth: usize, next: &mut dyn FnMut(usize) -> usize) -> String {
        let mut text = String::new();
        for character in template.chars() {
            match character {
                '@' if depth == 0 => {}
                '@' => {
                    let item = ITEMS[next(ITEMS.len())];
                    text += &written(item, depth - 1, next);
                    text += [" ", "\n", "\r\n\t"][next(3)];
                }
                // An inner attribute stands as it is written.
                '#' if !template.contains("#!") || text.is_empty() => {
                    text += ATTRIBUTES[next(ATTRIBUTES.len())];
                }
                '$' => text += NAMES[next(NAMES.len())],
                _ => text.push(character),
            }
        }
        text
    }
    let mut state = 20_261_224_u64;
    let mut next = |end: usize| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(state >> 33).unwrap() % end
    };
    let mut found = [0; 4];
    for _ in 0..1500 {
        let read = collect(&written("@@@@@", 4, &mut next));
        found[0] += read.bindings.len();
        found[1] += read.declared.len();
        found[2] += read.gated.len();
        found[3] += read.declarations.len();
    }
    assert!(found.iter().all(|found| *found > 1000), "{found:?}");
}

/// A text the walk cannot cut is parsed, one that does not parse gives nothing.
#[rstest]
#[case::by_the_parser("#!/usr/bin/env run\nstruct A; use b::c;", Some(1))]
#[case::by_neither("struct A {", None)]
#[case::an_attribute_that_does_not_parse("#[cfg(any())] #[cfg = ] struct A;", None)]
#[case::an_item_that_does_not_parse("fn a(b c) { struct D; }", None)]
#[case::an_item_of_a_module_that_does_not_parse("mod a { fn b(c d) { struct E; } }", None)]
fn a_text_only_the_parser_can_answer(#[case] source: &str, #[case] declarations: Option<usize>) {
    assert!(UseCollector::read_outline(source).is_none());
    let read = UseCollector::read(source).map(|read| read.declarations.len());
    assert_eq!(read, declarations);
}

/// The files of a crate that uses the macros, and the runtime's.
#[test]
fn the_files_of_real_crates_read_like_their_parse() {
    assert_files(&["examples", "crates/vespera/src"]);
}

/// Every file of the repository (the generated stress apps too, when there are any).
#[test]
#[ignore = "parses every file, half a minute"]
fn every_file_of_the_repository_reads_like_its_parse() {
    assert_files(&["crates", "examples", "benches", "target/stress-app"]);
}

fn assert_files(folders: &[&str]) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let files: Vec<_> = folders
        .iter()
        .flat_map(|folder| rust_files(&root.join(folder)))
        .collect();
    let mut cut = 0;
    for file in &files {
        let content = std::fs::read_to_string(file).unwrap();
        let parsed = with_fallback_parse(&content, |file| shown(&UseCollector::of(file)));
        let read = UseCollector::read_outline(&content).map(|read| shown(&read));
        cut += usize::from(read.is_some());
        if parsed.is_some() && read.is_some() {
            assert_eq!(read, parsed, "{}", file.display());
        }
    }
    println!("{cut} of {} files were cut", files.len());
    assert!(cut * 100 > files.len() * 97, "{cut} of {}", files.len());
}
