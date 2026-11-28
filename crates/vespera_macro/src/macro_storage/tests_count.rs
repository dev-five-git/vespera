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
fn count_fn_declarations_counts_code_only(#[case] content: &str, #[case] expected: usize) {
    assert_eq!(count_fn_declarations(content, "ide_list"), expected);
}
