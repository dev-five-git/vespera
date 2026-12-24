//! What is left out of the parse of a file's facets (`collector::facet_text`) is in none of them.

use std::path::Path;

use rstest::rstest;

use super::Facets;
use crate::collector::facet_text;
use crate::schema_macro::file_cache::with_fallback_parse;

/// Every line of the facets of `content` parsed from `text`, sorted: a map prints its entries in
/// any order. The number of a block is only its name, and the ones that hold no item have none.
fn facets(content: &str, text: &str) -> Option<Vec<String>> {
    with_fallback_parse(text, |file| {
        let printed = format!("{:#?}", Facets::of(file, content));
        let named = |line: &str| {
            line.split_once("{block ")
                .map(|(before, _)| before.to_owned())
        };
        let lines = printed.lines();
        let mut lines: Vec<String> = lines
            .map(|line| named(line).unwrap_or_else(|| line.to_owned()))
            .collect();
        lines.sort_unstable();
        lines
    })
}

/// Holds the facets of `content` read from what is left of it against those of the whole.
fn assert_same_facets(content: &str, name: &str) {
    let text = facet_text(content);
    let bytes = text.bytes().zip(content.bytes());
    let line_ends = |text: &str| {
        text.match_indices('\n')
            .map(|(at, _)| at)
            .collect::<Vec<_>>()
    };
    assert_eq!(text.len(), content.len(), "{name}");
    assert_eq!(line_ends(&text), line_ends(content), "{name}");
    let kept = bytes.filter(|(left, whole)| left == whole).count();
    assert!(text == content || kept < content.len(), "{name}");
    if let Some(whole) = facets(content, content) {
        let left = facets(content, &text).unwrap_or_default();
        let only = |these: &[String], those: &[String]| -> Vec<String> {
            let missing = these.iter().filter(|line| !those.contains(line));
            missing.cloned().collect()
        };
        let differ = (only(&whole, &left), only(&left, &whole));
        assert_eq!(differ, (vec![], vec![]), "{name}");
        assert_eq!(whole.len(), left.len(), "{name}");
    }
}

/// What stands beside, in and around the bodies and fields that are left out.
#[rstest]
#[case::bodies(
    "async fn a() { one(); two() }\nfn b(x: u8) -> u8 { one(x) + 1 }\n#[test] fn c() { check!(1) }\nstruct D;",
    3
)]
#[case::on_one_line(
    "fn a(x: u8) { call(x) } struct B; mod c { fn d(x: u8) { call(x) } struct E; }",
    2
)]
#[case::fields(
    "/// Docs.\n#[derive(Schema)]\npub struct A {\n    /// The type to use.\n    pub r#type: String,\n}\nstruct B { a: u8, b: u8 }",
    2
)]
#[case::text_that_is_not_ascii(
    "fn a(x: u8) { let 이름 = \"값\"; call(이름); done() } struct B { /* */ a: u8 }\nstruct C { 이름: u8, r: u8 } struct D;",
    1
)]
#[case::docs_and_line_comments(
    "struct A {\n    // a / b\n    /// c // d\n    a: u8, // e\n}\nfn b(x: u8) { x / 2 / 3; y() }",
    2
)]
#[case::a_default_function(
    "fn limit() -> u32 { let _unused = 1; 20 }\nimpl A { fn own() -> u8 { 1 } fn with(&self) -> u8 { self.0 + 1 } }",
    1
)]
#[case::a_test_module(
    "#[cfg(test)]\nmod tests {\n    fn d() -> u8 { 100 + 1 }\n    #[test]\n    fn t() { assert_eq!(d(), 1); }\n    #[rstest] fn u(#[case] x: u8) { assert_eq!(x, 1); }\n}",
    3
)]
#[case::items_in_a_body(
    "async fn a() { #[derive(Schema)] struct Inner { a: u8 } }\nfn b(x: u8) { fn nested() {} use a::B; }\nfn c(x: u8) { #[cfg(test)] schema_type!(A from B); }\nfn d(x: u8) { mod m { enum E { A } } }",
    0
)]
#[case::an_enum("enum A { First { a: u8 }, Second(u8) }\nuse A::*;", 0)]
#[case::a_type_with_a_fn(
    "struct A { call: fn(u8) -> u8, name: u8 }\nstruct B<const N: usize = { 3 }> { a: [u8; N] }",
    1
)]
#[case::comment_marks(
    "fn a(x: u8) { /* note */ call(x) }\nfn b(x: u8) { glob(\"src/*.rs\") }\nfn c(x: u8) { m!(a */ b) }",
    0
)]
#[case::arguments(
    "fn a(first: u8, second: u8) -> bool { false }\nimpl A { async fn b(&self) -> u8 { 1 } fn c(&mut self, d: u8) -> Pair<u8, u8> where Self: Sized { 1 } }",
    4
)]
#[case::too_short(
    "fn a(x: u8) { x }\nstruct B {}\nasync fn c() {}\nfn d(x: u8) {\n    a\n    .b\n}",
    0
)]
#[case::inner_attributes("fn a(x: u8) { #![allow(unused)] //! Docs.\n let y = 1; call(y) }", 1)]
#[case::fns_of_every_kind(
    "pub(in crate::x) async fn a<T: Into<u8>>(t: T) -> u8 where T: Copy { t.into() }\nasync unsafe fn b() { call(); }\nextern \"C\" fn c(x: u8) { call(x) }\nfn d() -> Pair<{ 1 }, { 2 }> { call() }\nfn e(x: Buf<{ N }>) where Buf<{ N }>: Sized, { call(x) }\ntrait T { fn f(x: u8); fn g() -> u8; }\nextern \"C\" { fn h(x: u8); }",
    6
)]
#[case::macros_and_constants(
    "macro_rules! m { ($a:ident) => { fn $a(x: u8) { call(x) } }; }\nm! { fn b(x: u8) { call(x) } }\nconst A: u8 = { fn c(x: u8) -> u8 { call(x) } c(1) };\nstatic B: Point = Point { x: 1, y: 2 };",
    0
)]
#[case::a_byte_order_mark("\u{feff}struct A { a: u8, b: u8 }\nstruct B;", 1)]
#[case::a_first_line("#!/usr/bin/env run\nstruct A { a: u8, b: u8 }\nstruct B;", 0)]
#[case::a_union(
    "union A { a: u8, b: u8 }\ntrait T { fn a(&self) { self.b(); self.b() } const C: u8 = { 1 + 1 }; }",
    1
)]
fn what_is_left_out_is_in_no_facet(#[case] source: &str, #[case] left_out: usize) {
    assert_same_facets(source, source);
    let comments = |text: &str| text.matches("/*").count();
    assert_eq!(comments(&facet_text(source)) - comments(source), left_out);
}

/// The files of a crate that uses the macros, and the runtime's.
#[test]
fn the_files_of_real_crates_keep_their_facets() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    assert_files(&root.join("examples"));
    assert_files(&root.join("crates/vespera/src"));
}

/// Every file of the repository (the generated stress apps too, when there are any).
#[test]
#[ignore = "parses every file twice, about a minute"]
fn every_file_of_the_repository_keeps_its_facets() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for folder in ["crates", "examples", "benches", "target/stress-app"] {
        assert_files(&root.join(folder));
    }
}

/// What the parse of the facets of the files in `FACET_BENCH` costs, of the whole text and of
/// what is left of it.
#[test]
#[ignore = "a measurement"]
fn time_of_a_facet_parse() {
    let mut files = Vec::new();
    rust_files(
        Path::new(&std::env::var("FACET_BENCH").unwrap()),
        &mut files,
    );
    if let Ok(folder) = std::env::var("FACET_DUMP") {
        for file in &files {
            let left = facet_text(&std::fs::read_to_string(file).unwrap());
            std::fs::write(Path::new(&folder).join(file.file_name().unwrap()), left).unwrap();
        }
    }
    let contents: Vec<String> = files
        .iter()
        .map(|file| std::fs::read_to_string(file).unwrap())
        .collect();
    let time = |read: &dyn Fn(&str)| {
        let start = std::time::Instant::now();
        for content in &contents {
            read(content);
        }
        start.elapsed()
    };
    for _ in 0..3 {
        let parse = |content: &str, text: &str| {
            drop(with_fallback_parse(text, |file| Facets::of(file, content)));
        };
        let whole = time(&|content| parse(content, content));
        let left = time(&|content| parse(content, &facet_text(content)));
        let cut = time(&|content| drop(facet_text(content)));
        let bytes: usize = contents.iter().map(String::len).sum();
        println!(
            "{} files, {bytes} bytes: whole {whole:?}, left {left:?}, of it the cut {cut:?}",
            files.len()
        );
    }
}

fn assert_files(folder: &Path) {
    let mut files = Vec::new();
    rust_files(folder, &mut files);
    for file in files {
        assert_same_facets(
            &std::fs::read_to_string(&file).unwrap(),
            &file.display().to_string(),
        );
    }
}

/// The `.rs` files below `folder`, build folders left out.
fn rust_files(folder: &Path, files: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(folder).into_iter().flatten() {
        let path = entry.unwrap().path();
        if path.is_dir() && !path.ends_with("target") {
            rust_files(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
}
