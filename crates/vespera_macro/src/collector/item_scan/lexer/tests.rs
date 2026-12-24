use proc_macro2::{Delimiter, TokenStream, TokenTree};
use rstest::rstest;

use super::*;

fn trees(text: &str) -> Option<Vec<Token>> {
    Lexer::new(text, 0..text.len()).trees()
}

/// Every token of `text`, groups opened, as `(start, end)` byte ranges beside
/// the text range of every group with its delimiter.
fn flat(text: &str, range: Range<usize>, ends: &mut Vec<Range<usize>>, groups: &mut Vec<Token>) {
    for token in Lexer::new(text, range).trees().expect("balanced") {
        if let Kind::Group(_) = token.kind {
            ends.push(token.start..token.start + 1);
            flat(text, token.inside(), ends, groups);
            ends.push(token.end - 1..token.end);
            groups.push(token);
        } else {
            ends.push(token.start..token.end);
        }
    }
}

/// [`flat`] as `proc_macro2` lexes the text.
fn flat_oracle(
    text: &str,
    stream: TokenStream,
    ends: &mut Vec<Range<usize>>,
    groups: &mut Vec<Token>,
) {
    for tree in stream {
        let range = tree.span().byte_range();
        let TokenTree::Group(group) = tree else {
            ends.push(range);
            continue;
        };
        // The attribute a doc comment becomes: one token here.
        if text.as_bytes()[range.start] == b'/' {
            ends.push(range);
            continue;
        }
        ends.push(range.start..range.start + 1);
        flat_oracle(text, group.stream(), ends, groups);
        ends.push(range.end - 1..range.end);
        groups.push(Token {
            kind: Kind::Group(match group.delimiter() {
                Delimiter::Parenthesis => b'(',
                Delimiter::Bracket => b'[',
                Delimiter::Brace | Delimiter::None => b'{',
            }),
            start: range.start,
            end: range.end,
        });
    }
}

/// The same groups at the same places as `proc_macro2`, and no token across the
/// end of one of its tokens. (`1.5`, `b"x"` and a lifetime are cut otherwise on
/// purpose: nothing asks for them.)
pub(in crate::collector::item_scan) fn assert_lexed_like_proc_macro2(text: &str) {
    let stream: TokenStream = text.parse().expect("the text lexes");
    let (mut expected, mut expected_groups) = (Vec::new(), Vec::new());
    flat_oracle(text, stream, &mut expected, &mut expected_groups);
    let (mut found, mut found_groups) = (Vec::new(), Vec::new());
    flat(text, 0..text.len(), &mut found, &mut found_groups);

    let groups = |groups: &[Token]| -> Vec<(Kind, usize, usize)> {
        groups.iter().map(|g| (g.kind, g.start, g.end)).collect()
    };
    assert_eq!(groups(&found_groups), groups(&expected_groups), "{text}");
    // Both cover the same text: walk them together.
    let (mut left, mut right) = (0, 0);
    while left < found.len() && right < expected.len() {
        assert_eq!(found[left].start, expected[right].start, "{text}");
        let end = found[left].end.max(expected[right].end);
        while left < found.len() && found[left].start < end {
            assert!(found[left].end <= end, "{text}");
            left += 1;
        }
        while right < expected.len() && expected[right].start < end {
            assert!(expected[right].end <= end, "{text}");
            right += 1;
        }
    }
    assert_eq!((left, right), (found.len(), expected.len()), "{text}");
}

#[rstest]
#[case::empty("")]
#[case::spaces(" \t\r\n\u{b}\u{c}")]
#[case::words("fn r#fn _x x1 1_000u64 0xff 1.5e-3 0..1")]
#[case::unicode("struct Größe { 値: u8 } let ü = 'ü'; let k = '値'; let e = '🦀';")]
#[case::groups("a ( b [ c { d } ] ) { } [] ()")]
#[case::strings(
    r#"" { \" } \\" b"}" c"(" "\u{41}" "a\
    b""#
)]
#[case::raw_strings(r###"r"}" r#"" } "# r##""# } "## br"{" br#"""# cr#"}"# r#type rb"###)]
#[case::chars(r"'{' '\'' '\\' '\u{7d}' b'}' b'\'' '(' ' ' '''")]
#[case::lifetimes("'a 'static &'a() 'outer: loop { break 'outer; } <'_> where 'a: 'b,")]
#[case::lifetime_before_char("f::<'a>('b', 'c')")]
#[case::comments("a // } ' \" \n b /* { /* } */ \" */ c /**/ d /***/ e //// f\n g")]
#[case::doc_comments("/// { \" '\nfn a() {} //! }\n /** } */ x /*! { */ y ///\n z")]
#[case::division("a / b /= c")]
#[case::prefix_apart("r (a) b [c] br {d} b 'x' r # \"x\"")]
#[case::carriage_returns("/// a\r\nfn b() {\r\n}\r\n// c\r\nd")]
#[case::comment_at_the_end("a //")]
#[case::doc_at_the_end("a ///")]
fn every_token_ends_where_proc_macro2_ends_it(#[case] text: &str) {
    if text.contains("'''") {
        // Not lexed by proc_macro2 (rustc: a quote must be escaped), and
        // whatever it is here must not run past the text.
        assert_eq!(trees(text).map(|trees| trees.len()), Some(11), "{text}");
        assert_lexed_like_proc_macro2(&text.replace("'''", ""));
        return;
    }
    assert_lexed_like_proc_macro2(text);
}

/// A text that ends inside a token or a group, or closes one it did not open.
#[rstest]
#[case("a {")]
#[case("a }")]
#[case("( ]")]
#[case("{ ( }")]
#[case("\"a")]
#[case("\"a\\")]
#[case("r#\"a\"")]
#[case("r\"a")]
#[case("/* a /* b */")]
#[case("/*")]
#[case("/*/")]
#[case("'")]
#[case("'\\")]
#[case("'\\n")]
#[case("{ \"a }")]
#[case("{ r#\"a }")]
#[case("{ '")]
#[case("{ /* }")]
fn an_unfinished_text_has_no_tokens(#[case] text: &str) {
    assert!(trees(text).is_none(), "{text}");
}

#[rstest]
#[case("/// a", Some(false))]
#[case("//! a", Some(true))]
#[case("/** a */", Some(false))]
#[case("/*! a */", Some(true))]
#[case("/*!*/", Some(true))]
#[case("///", Some(false))]
#[case("//!", Some(true))]
#[case("// a", None)]
#[case("//", None)]
#[case("//// a", None)]
#[case("/**/", None)]
#[case("/*** a */", None)]
#[case("/* a */", None)]
fn doc_comments_are_told_from_the_others(#[case] text: &str, #[case] inner: Option<bool>) {
    let kinds: Vec<Kind> = trees(text).unwrap().iter().map(|t| t.kind).collect();
    let expected: Vec<Kind> = inner.map(|inner| Kind::Doc { inner }).into_iter().collect();
    assert_eq!(kinds, expected);
}

/// The hash is of the tokens: whitespace and comments between two of them say
/// only that the two do not touch.
#[rstest]
#[case::spaces("fn a ( ) { }", "fn\ta\n(  )\r\n{ // b\n }", true)]
#[case::comment_for_a_space("a b", "a/* c */b", true)]
#[case::touching("a::b", "a: :b", false)]
#[case::touching_words("a b", "ab", false)]
#[case::string("\"a  b\"", "\"a b\"", false)]
#[case::raw_string("r#\"a // b\"#", "r#\"a\"#", false)]
#[case::char("' '", "'\t'", false)]
#[case::comment_in_a_string("\"/* a */\"", "\" \"", false)]
#[case::doc("/// a\nfn b() {}", "fn b() {}", false)]
#[case::doc_text("/// a\nfn b() {}", "/// c\nfn b() {}", false)]
#[case::doc_line_end("/// a\nfn b() {}", "/// a\r\nfn b() {}", true)]
#[case::lifetime("&'a b", "& 'a b", false)]
#[case::division("a / b", "a b", false)]
fn token_hash_reads_the_tokens(#[case] left: &str, #[case] right: &str, #[case] same: bool) {
    let hash = |text: &str| token_hash(text, &[]).unwrap();
    assert_eq!(hash(left) == hash(right), same);
}

#[test]
fn token_hash_leaves_parts_out() {
    let hash = |text: &str| {
        let body = text.find('{').unwrap() + 1..text.rfind('}').unwrap();
        token_hash(text, &[body]).unwrap()
    };
    assert_eq!(hash("a { b } c"), hash("a {} c"));
    assert_eq!(hash("a { b } c"), hash("a { '}' /* } */ \"\" } c"));
    assert_ne!(hash("a { b } c"), hash("a { b } d"));
    // Left out is not the same as empty, and two parts are not one.
    assert_ne!(token_hash("a {} c", &[]), Some(hash("a {} c")));
    let parts = [1..2, 4..5];
    assert_ne!(
        token_hash("{x}{y}", &parts),
        token_hash("{x}{y}", &parts[..1])
    );
    assert_eq!(token_hash("a \"", &[]), None);
    assert_eq!(token_hash("a /*", &[]), None);
    assert_eq!(token_hash("a '", &[]), None);
    assert_eq!(token_hash("r\"", &[]), None);
}
