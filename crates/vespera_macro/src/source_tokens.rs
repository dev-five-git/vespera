//! Rust source text read as tokens in one pass, without a parse.
//!
//! Some facts about a file hang on two neighbouring tokens: the inline module
//! a handler is declared in (`fn name` inside `mod v1 { .. }`, see
//! `route_impl::module_fns`), the names it may declare as a type alias
//! (`type Name`, `.. as Name`, see `parser::result_alias::names`). A parse of
//! the file for them costs some 60 ms per 100 KB in the unoptimised build proc
//! macros run in; [`read`] and a visitor cost 2 to 3 ms.
//!
//! [`read`] skips what rustc's lexer skips (whitespace, comments, a shebang
//! line, a byte order mark) and passes every literal, lifetime and number as
//! one [`Token::Other`], so no text inside a string or a comment is taken for
//! code. A text it cannot follow to its end (an unterminated literal or
//! comment, a frontmatter block, a non-ASCII white space character) gives
//! `None`: the caller falls back to a parse.

/// One token of a source text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token<'a> {
    /// An identifier or a keyword.
    Ident {
        /// Its text without the `r#` of a raw identifier.
        name: &'a str,
        /// Whether it is written raw (`r#type` is no keyword).
        raw: bool,
        /// The byte offset it starts at (its `r#` included).
        start: usize,
    },
    /// An opening `(`, `[` or `{`.
    Open(u8),
    /// A closing `)`, `]` or `}`.
    Close,
    /// A `;`.
    Semicolon,
    /// Any other punctuation character, or a whole literal or lifetime.
    Other,
}

const SPACE: u8 = 1;
const WORD: u8 = 2;

/// The class of every byte: white space, part of a word (an identifier, a
/// keyword or a number; every byte of a non-ASCII character), or `0`.
const CLASS: [u8; 256] = {
    let mut class = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        if matches!(byte, 0x09..=0x0d | 0x20) {
            class[byte] = SPACE;
        } else if matches!(byte, 0x30..=0x39 | 0x41..=0x5a | 0x5f | 0x61..=0x7a | 0x80..) {
            class[byte] = WORD;
        }
        byte += 1;
    }
    class
};

/// Calls `visit` with every token of `text`, in order. `None` when the text
/// cannot be read to its end (see the module docs); the tokens before that
/// point were visited.
pub fn read<'a>(text: &'a str, visit: &mut dyn FnMut(Token<'a>)) -> Option<()> {
    let bytes = text.as_bytes();
    let mut at = code_start(text)?;
    while at < bytes.len() {
        let byte = bytes[at];
        let class = CLASS[byte as usize];
        if class == SPACE {
            at += 1;
        } else if class == WORD {
            at = read_word(text, at, visit)?;
        } else {
            let token = match byte {
                b'/' if bytes.get(at + 1) == Some(&b'/') => {
                    at = text[at..].find('\n').map_or(bytes.len(), |end| at + end);
                    continue;
                }
                b'/' if bytes.get(at + 1) == Some(&b'*') => {
                    at = block_comment_end(bytes, at + 2)?;
                    continue;
                }
                b'"' => {
                    at = string_end(text, at + 1)?;
                    Token::Other
                }
                b'\'' => {
                    at = quote_end(text, at)?;
                    Token::Other
                }
                b'(' | b'[' | b'{' => {
                    at += 1;
                    Token::Open(byte)
                }
                b')' | b']' | b'}' => {
                    at += 1;
                    Token::Close
                }
                b';' => {
                    at += 1;
                    Token::Semicolon
                }
                _ => {
                    at += 1;
                    Token::Other
                }
            };
            visit(token);
        }
    }
    Some(())
}

/// `text`, the tokens of an item or a type as they print, so that it parses again: the
/// `$crate` a `macro_rules!` of the crate writes is one token to the compiler, and none
/// a text can spell. It is `crate` there.
pub fn without_dollar_crate(text: String) -> String {
    if !text.contains("$crate") {
        return text;
    }
    let mut plain = String::with_capacity(text.len());
    let mut at = 0;
    let _ = read(&text, &mut |token| {
        if let Token::Ident {
            name: word @ "crate",
            ..
        } = token
        {
            // The word is a part of `text`.
            let start = word.as_ptr().addr() - text.as_ptr().addr();
            if let Some(before) = text[at..start].strip_suffix('$') {
                plain.push_str(before);
                at = start;
            }
        }
    });
    plain + &text[at..]
}

/// Where the code of `text` starts: past a byte order mark and a shebang line
/// (`#!` not followed by `[`, which opens an inner attribute). `None` for a
/// shebang rustc decides by more than the next character (a comment follows),
/// and for a frontmatter block.
fn code_start(text: &str) -> Option<usize> {
    let code = text.strip_prefix('\u{feff}').unwrap_or(text);
    let bom = text.len() - code.len();
    if code.trim_start().starts_with("---") {
        return None;
    }
    let Some(rest) = code.strip_prefix("#!") else {
        return Some(bom);
    };
    let rest = rest.trim_start();
    if rest.starts_with("//") || rest.starts_with("/*") {
        return None;
    }
    if rest.starts_with('[') {
        return Some(bom);
    }
    Some(bom + code.find('\n').unwrap_or(code.len()))
}

/// Reads the word at `start` (an identifier, a number, or the prefix of a raw
/// string or raw identifier) and visits it; its end.
fn read_word<'a>(text: &'a str, start: usize, visit: &mut dyn FnMut(Token<'a>)) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut at = word_end(text, start)?;
    let mut name = &text[start..at];
    let mut raw = false;
    if bytes[start].is_ascii_digit() {
        visit(Token::Other);
        return Some(at);
    }
    // `r"`, `r#"`, `br"`, `cr#"`: a raw string. `r#name`: a raw identifier.
    if matches!(bytes.get(at), Some(b'"' | b'#')) && matches!(name, "r" | "br" | "cr") {
        let mut quote = at;
        while bytes.get(quote) == Some(&b'#') {
            quote += 1;
        }
        if bytes.get(quote) == Some(&b'"') {
            let closing = format!("\"{}", &text[at..quote]);
            let body = quote + 1;
            visit(Token::Other);
            return Some(body + text[body..].find(&closing)? + closing.len());
        }
        if name == "r" && quote == at + 1 && is_word(bytes, quote) {
            at = word_end(text, quote)?;
            name = &text[quote..at];
            raw = true;
        }
    }
    visit(Token::Ident { name, raw, start });
    Some(at)
}

fn is_word(bytes: &[u8], at: usize) -> bool {
    bytes
        .get(at)
        .is_some_and(|byte| CLASS[*byte as usize] == WORD)
}

/// The end of the word at `start`; `None` when it holds one of the non-ASCII
/// characters rustc reads as white space (its bytes look like a word's).
fn word_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut at = start;
    let mut seen = 0;
    while at < bytes.len() && CLASS[bytes[at] as usize] == WORD {
        seen |= bytes[at];
        at += 1;
    }
    let white = ['\u{85}', '\u{200e}', '\u{200f}', '\u{2028}', '\u{2029}'];
    (seen < 0x80 || !text[start..at].contains(white)).then_some(at)
}

/// The end of the block comment whose text starts at `at`, nested ones
/// counted, as rustc reads them.
fn block_comment_end(bytes: &[u8], mut at: usize) -> Option<usize> {
    let mut depth = 1;
    while depth > 0 {
        match (bytes.get(at)?, bytes.get(at + 1)) {
            (b'/', Some(b'*')) => {
                depth += 1;
                at += 2;
            }
            (b'*', Some(b'/')) => {
                depth -= 1;
                at += 2;
            }
            _ => at += 1,
        }
    }
    Some(at)
}

/// The end of the string literal whose body starts at `body`: its first `"`
/// not escaped, that is after an even number of backslashes.
fn string_end(text: &str, body: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut from = body;
    loop {
        let quote = from + text[from..].find('"')?;
        let mut escapes = quote;
        while escapes > body && bytes[escapes - 1] == b'\\' {
            escapes -= 1;
        }
        if (quote - escapes).is_multiple_of(2) {
            return Some(quote + 1);
        }
        from = quote + 1;
    }
}

/// The end of the character literal or lifetime (`'x'`, `'\''`, `'\u{7f}'`,
/// `'a`, `'r#a`) at `start`.
fn quote_end(text: &str, start: usize) -> Option<usize> {
    let rest = &text[start + 1..];
    let first = rest.chars().next()?;
    if first == '\\' {
        // The escaped character may be a quote itself: look past it.
        let escaped = rest[1..].chars().next()?.len_utf8() + 1;
        let end = start + 1 + escaped;
        return Some(end + text[end..].find('\'')? + 1);
    }
    let after = start + 1 + first.len_utf8();
    let bytes = text.as_bytes();
    if bytes.get(after) == Some(&b'\'') {
        return Some(after + 1);
    }
    let end = word_end(text, start + 1)?;
    if &text[start + 1..end] == "r" && bytes.get(end) == Some(&b'#') && is_word(bytes, end + 1) {
        return word_end(text, end + 1);
    }
    Some(end)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// The tokens of `text`, spelled: a raw identifier as `r#name`, a literal
    /// or a lifetime as `_`; `None` when it cannot be read.
    fn tokens(text: &str) -> Option<String> {
        let mut out = Vec::new();
        read(text, &mut |token| {
            out.push(match token {
                Token::Ident { name, raw, start } => {
                    let written = if raw {
                        format!("r#{name}")
                    } else {
                        name.to_owned()
                    };
                    assert!(text[start..].starts_with(&written), "{written} at {start}");
                    written
                }
                Token::Open(byte) => char::from(byte).to_string(),
                Token::Close => ")".to_owned(),
                Token::Semicolon => ";".to_owned(),
                Token::Other => "_".to_owned(),
            });
        })?;
        Some(out.join(" "))
    }

    /// The `$crate`s of a printed item are `crate`; one in a literal is its text.
    #[rstest]
    #[case::none("struct A { a : crate :: B }", "struct A { a : crate :: B }")]
    #[case::paths(
        "fn a (q : $crate :: Q < $crate::F >) -> $crate::J",
        "fn a (q : crate :: Q < crate::F >) -> crate::J"
    )]
    #[case::literal(
        "# [doc = \"a \\\" $crate\"] struct A ($crate :: B) ;",
        "# [doc = \"a \\\" $crate\"] struct A (crate :: B) ;"
    )]
    fn dollar_crate_is_crate(#[case] printed: &str, #[case] expected: &str) {
        assert_eq!(without_dollar_crate(printed.to_owned()), expected);
    }

    #[rstest]
    #[case::words("pub fn a_1(x: u8)", "pub fn a_1 ( x _ u8 )")]
    #[case::numbers("1u8 0xff 1.5e3 x.0", "_ _ _ _ _ x _ _")]
    #[case::raw_ident("mod r#type { r#fn }", "mod r#type { r#fn )")]
    #[case::raw_ident_after_a_word("br #x r # x", "br _ x r _ x")]
    #[case::non_ascii_ident("type Größe = 한글;", "type Größe _ 한글 ;")]
    #[case::line_comments("a // fn x\n/// mod y {\nb //", "a b")]
    #[case::block_comments("a /* fn /* x */ y */ b /**/ c /*/ d */ e", "a b c e")]
    #[case::string(r#""fn x" a "\"" b "\\" c"#, "_ a _ b _ c")]
    #[case::string_with_lines("\"a\nfn\n\" b", "_ b")]
    #[case::prefixed_strings(r#"b"fn" c"mod" b'"' x"#, "b _ c _ b _ x")]
    #[case::raw_strings(
        r###"r"\" a r#"fn " x"# b br##"}"# "## c cr"{" d"###,
        "_ a _ b _ c _ d"
    )]
    #[case::chars(r"'a' '\'' '\\' '\u{7f}' '{' '한' b", "_ _ _ _ _ _ b")]
    #[case::lifetimes("&'a str 'r#b x 'static 'c: loop", "_ _ str _ x _ _ _ loop")]
    #[case::quote_pair_is_not_a_lifetime("'a','b' x", "_ _ _ x")]
    #[case::byte_order_mark("\u{feff}type A;", "type A ;")]
    #[case::shebang("#!/usr/bin/env run fn {\nfn a", "fn a")]
    #[case::shebang_only("#!run", "")]
    #[case::inner_attribute("#![allow(x)] a", "_ _ [ allow ( x ) ) a")]
    #[case::spaced_inner_attribute("#! [allow] a", "_ _ [ allow ) a")]
    #[case::brackets("a[(b)]{c}", "a [ ( b ) ) { c )")]
    #[case::empty("", "")]
    fn text_is_read_as_tokens(#[case] text: &str, #[case] expected: &str) {
        assert_eq!(tokens(text).as_deref(), Some(expected));
    }

    #[rstest]
    #[case::string("a \"b")]
    #[case::string_ending_in_an_escape(r#"a "b\""#)]
    #[case::raw_string("r#\"a\"")]
    #[case::block_comment("a /* /* */")]
    #[case::char_literal(r"'\n")]
    #[case::escape_at_the_end(r"'\")]
    #[case::quote_at_the_end("a '")]
    #[case::frontmatter("---\npackage\n---\nfn a() {}")]
    #[case::shebang_before_a_comment("#!/* x */ [allow(a)]")]
    #[case::non_ascii_white_space("type\u{2028}A = u8;")]
    #[case::non_ascii_white_space_in_a_raw_ident("r#a\u{85}b")]
    #[case::non_ascii_white_space_in_a_lifetime("'a\u{200e}b")]
    fn unreadable_text_is_none(#[case] text: &str) {
        assert_eq!(tokens(text), None);
    }

    /// Every token of the text is one proc-macro2 lexes, with the same
    /// identifiers in the same order, on this crate's own sources.
    #[test]
    fn identifiers_match_proc_macro2_on_real_sources() {
        fn idents(tokens: proc_macro2::TokenStream, out: &mut Vec<String>) {
            let mut lifetime = false;
            for tree in tokens {
                // A lifetime is lexed as a `'` and an identifier.
                let named = std::mem::take(&mut lifetime);
                match tree {
                    proc_macro2::TokenTree::Ident(ident) if !named => out.push(ident.to_string()),
                    proc_macro2::TokenTree::Group(group) => idents(group.stream(), out),
                    proc_macro2::TokenTree::Punct(punct) => lifetime = punct.as_char() == '\'',
                    _ => {}
                }
            }
        }
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for file in [
            "lib.rs",
            "route_impl.rs",
            "macro_storage.rs",
            "source_tokens.rs",
        ] {
            let text = std::fs::read_to_string(src.join(file)).unwrap();
            let mut expected = Vec::new();
            idents(text.parse().unwrap(), &mut expected);
            let mut found = Vec::new();
            read(&text, &mut |token| {
                if let Token::Ident { name, raw, .. } = token {
                    found.push(if raw {
                        format!("r#{name}")
                    } else {
                        name.to_owned()
                    });
                }
            })
            .unwrap();
            // The prefix of a non-raw prefixed literal is read as a word, and
            // a doc comment is lexed as `#[doc = ".."]`.
            found.retain(|name| !matches!(name.as_str(), "b" | "c" | "doc"));
            expected.retain(|name| !matches!(name.as_str(), "b" | "c" | "doc"));
            assert_eq!(found, expected, "{file}");
        }
    }
}
