//! Declaration counting: only the code's `fn` items count, never a mention in a
//! comment or a string literal (IDE: a doc comment naming `fn ide_list` made
//! the single-declaration check see two copies and keep a stale twin).

use super::*;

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
fn strip_string_literals_reads_c_raw_strings(#[case] line: &str, #[case] expected: &str) {
    assert_eq!(strip_string_literals(line), expected);
}
