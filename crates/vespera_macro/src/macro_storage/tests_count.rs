//! Declaration counting: only the code's `fn` items count, never a mention in a
//! comment or a string literal (IDE: a doc comment naming `fn ide_list` made
//! the single-declaration check see two copies and keep a stale twin).

use super::*;

/// A registration of a function without an entry looks at no stored one, and any
/// other asks those of other functions for their name alone: the rivals of one
/// scope less are the IDE's.
#[test]
fn a_registration_looks_at_no_entry_of_another_function() {
    use std::cell::Cell;
    thread_local! {
        static ASKED: Cell<[usize; 2]> = const { Cell::new([0; 2]) };
    }
    fn count(what: usize) {
        let mut asked = ASKED.get();
        asked[what] += 1;
        ASKED.set(asked);
    }
    #[derive(Clone)]
    struct Handler(&'static str);
    impl SourceIdentified for Handler {
        fn fn_name(&self) -> &str {
            count(0);
            self.0
        }
        fn file_path(&self) -> Option<&str> {
            Some("src/routes.rs")
        }
        fn scope(&self) -> Option<&str> {
            count(1);
            Some("")
        }
    }
    static STORAGE: CrateStorage<Handler> = LazyLock::new(|| Mutex::new(HashMap::new()));
    for name in ["a", "b", "c", "d"] {
        register(&STORAGE, Handler(name));
    }
    assert_eq!(ASKED.get(), [4, 0]);
    register(&STORAGE, Handler("c"));
    assert_eq!(ASKED.get(), [4 + 1 + 2 * 3, 2]);
    assert_eq!(current_crate_items(&STORAGE).len(), 4);
}

/// A file is one file however its path is written.
#[test]
fn a_path_with_other_separators_is_the_same_source() {
    #[derive(Clone)]
    struct Job(&'static str, &'static str);
    impl SourceIdentified for Job {
        fn fn_name(&self) -> &'static str {
            "sweep"
        }
        fn file_path(&self) -> Option<&str> {
            Some(self.0)
        }
        fn scope(&self) -> Option<&str> {
            Some("")
        }
    }
    static STORAGE: CrateStorage<Job> = LazyLock::new(|| Mutex::new(HashMap::new()));
    for job in [
        Job("src\\jobs\\a.rs", "first"),
        Job("src/jobs/b.rs", "other"),
        Job("src/jobs/a.rs", "again"),
    ] {
        register(&STORAGE, job);
    }
    let kept = current_crate_items(&STORAGE);
    assert_eq!(
        kept.iter().map(|job| job.1).collect::<Vec<_>>(),
        ["again", "other"]
    );
}

/// A doc comment, a block comment, a nested block comment or a string literal
/// that spells `fn ide_list` is not a declaration of `ide_list`.
#[rstest::rstest]
#[case::plain("pub async fn ide_list() {}", 1)]
#[case::doc_comment("/// see fn ide_list\npub async fn ide_list() {}", 1)]
#[case::line_comment("// fn ide_list\npub async fn ide_list() {}", 1)]
#[case::block_comment("/* fn ide_list */ pub async fn ide_list() {}", 1)]
#[case::nested_block_comment("/* a /* fn ide_list */ fn ide_list */ pub fn ide_list() {}", 1)]
#[case::multiline_block_comment("/*\nfn ide_list() {}\n*/\npub fn ide_list() {}", 1)]
#[case::string_literal("let doc = \"fn ide_list\"; pub fn ide_list() {}", 1)]
#[case::raw_string_literal("let doc = r#\"fn ide_list\"#; pub fn ide_list() {}", 1)]
#[case::two_real_declarations("fn ide_list() {}\nfn ide_list() {}", 2)]
#[case::only_in_comments("/// fn ide_list\n/* fn ide_list */", 0)]
// R48-MR2-L1: a `//` or an unpaired `"` inside a block comment is comment text,
// and a `/*` inside a string or a `//` after code does not hide the code.
#[case::url_in_block_comment("/* see https://example.com */ pub async fn ide_list() {}", 1)]
#[case::unpaired_quote_in_block_comment("/* \"unpaired */ pub async fn ide_list() {}", 1)]
#[case::quote_in_nested_block_comment("/* a /* \" */ \" */ pub async fn ide_list() {}", 1)]
#[case::block_comment_opener_in_string("let s = \"/*\"; pub fn ide_list() {}", 1)]
// R49-MR2-L1: a C raw string (`cr"…"`) is read as one, so its `\` is no escape.
#[case::c_raw_string_backslash(r#"let p = cr"C:\"; pub fn ide_list() {}"#, 1)]
// A char literal holding a quote opens no string (the char branch of `code_only`).
#[case::char_literal_quote("let q = '\"'; pub fn ide_list() {}", 1)]
#[case::url_in_string_then_block_comment(
    "let u = \"http://x\"; /* fn ide_list */ pub fn ide_list() {}",
    1
)]
#[case::line_comment_at_end_of_text("pub fn ide_list() {} // trailing", 1)]
#[case::unterminated_block_comment("pub fn ide_list() {}\n/* fn ide_list", 1)]
#[case::string_spanning_lines("let s = \"\nfn ide_list() {}\n\"; pub fn ide_list() {}", 1)]
fn count_fn_declarations_counts_code_only(#[case] content: &str, #[case] expected: usize) {
    assert_eq!(count_fn_declarations(content, "ide_list"), expected);
}

/// R49-MR2-L1: a C string (`cr"…"`) is a raw string like `r"…"` / `br"…"`, so
/// its `\` is no escape and the string ends at its own closing quote.
#[rstest::rstest]
#[case::c_raw_string_backslash(r#"let p = cr"C:\"; gen!(list);"#, r#"let p = cr""; gen!(list);"#)]
#[case::c_raw_string_hashes(r##"cr#"a"b"# x"##, "cr#\"\"# x")]
#[case::ident_ending_in_c_is_not_a_prefix(r#"ncr"x" y"#, r#"ncr"" y"#)]
fn code_only_reads_c_raw_strings(#[case] line: &str, #[case] expected: &str) {
    assert_eq!(code_only(line), expected);
}

/// R63-MR2-L1: only free fns count as declarations of the handler. An impl
/// method, a trait item or a nested fn of the same name is not one, while a
/// `macro_rules!` body's `fn` (it may expand to a second one) is, at any
/// inline-module depth. Text that does not parse falls back to the textual count.
#[rstest::rstest]
#[case::impl_method_beside_the_free_fn(
    "pub struct R;\nimpl R { fn ide_list(&self) {} }\npub async fn ide_list() {}",
    1
)]
#[case::trait_item_beside_the_free_fn(
    "pub trait T { fn ide_list(&self); }\npub fn ide_list() {}",
    1
)]
#[case::nested_fn_beside_the_free_fn("fn host() { fn ide_list() {} }\npub fn ide_list() {}", 1)]
#[case::free_fns_in_two_modules(
    "mod a { pub fn ide_list() {} }\nmod b { pub fn ide_list() {} }",
    2
)]
#[case::macro_rules_body_beside_the_free_fn(
    "macro_rules! make { () => { pub fn ide_list() {} } }\npub fn ide_list() {}",
    2
)]
#[case::macro_rules_body_in_an_inline_module(
    "mod a { macro_rules! make { () => { fn ide_list() {} } } }\npub fn ide_list() {}",
    2
)]
#[case::macro_rules_body_with_a_commented_fn(
    "macro_rules! make { () => { /* fn ide_list */ } }\npub fn ide_list() {}",
    1
)]
#[case::unparsable_text_counts_textually("pub fn ide_list() {} broken(", 1)]
#[case::unparsable_impl_method_counts_textually("impl R { fn ide_list(&self) {} } broken(", 1)]
fn count_free_fn_declarations_counts_module_level_fns(
    #[case] content: &str,
    #[case] expected: usize,
) {
    assert_eq!(count_free_fn_declarations(content, "ide_list"), expected);
}

/// `declaring_module` names a module only for exactly one module-level `fn`:
/// none, or one per inline module, leaves the module unknown.
#[rstest::rstest]
#[case::no_declaration("struct Repo; impl Repo { fn ide_list(&self) {} }", None)]
#[case::two_modules("mod a { fn ide_list() {} } mod b { fn ide_list() {} }", None)]
#[case::one_inline("mod a { pub fn ide_list() {} }", Some("a"))]
fn declaring_module_needs_exactly_one_free_fn(#[case] text: &str, #[case] expected: Option<&str>) {
    assert_eq!(declaring_module(text, "ide_list").as_deref(), expected);
}

/// R64-MR2-M1 / L1: a raw-named handler is stored with its `r#` (`route_impl`
/// stores `to_string()`), and the AST ident is unraw. Both spellings count the
/// same declaration, and the module of a raw name is found.
#[rstest::rstest]
#[case::raw_stored_name("pub async fn r#type() {}", "r#type", 1)]
#[case::plain_name_of_raw_fn("pub async fn r#type() {}", "type", 1)]
#[case::raw_name_of_plain_fn("pub async fn type_of() {}", "r#type_of", 1)]
#[case::raw_name_in_two_modules(
    "mod a { pub fn r#type() {} } mod b { pub fn r#type() {} }",
    "r#type",
    2
)]
#[case::raw_name_absent("pub async fn plain() {}", "r#type", 0)]
fn count_free_fn_declarations_reads_raw_and_plain_names(
    #[case] content: &str,
    #[case] name: &str,
    #[case] expected: usize,
) {
    assert_eq!(count_free_fn_declarations(content, name), expected);
}

#[test]
fn declaring_module_reads_a_raw_stored_name() {
    assert_eq!(
        declaring_module("mod kw { pub fn r#type() {} }", "r#type").as_deref(),
        Some("kw")
    );
}
