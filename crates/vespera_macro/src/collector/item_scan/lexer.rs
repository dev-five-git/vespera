//! Rust's tokens in a source text, as far as cutting it into items needs them.
//!
//! The rules are rustc's (`rustc_lexer`): nested block comments, doc comments
//! apart from the others, strings with their prefixes, raw strings by their
//! `#`s, a character literal told from a lifetime by its closing quote. The
//! loops index bytes and call nothing per byte: they run unoptimised in the
//! build a proc macro gets by default.

use std::ops::Range;

/// What a token is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    /// An identifier (`r#` included), a keyword or a number.
    Word,
    /// One punctuation character.
    Punct(u8),
    /// A string or character literal, or a lifetime.
    Literal,
    /// A whole `(..)`, `[..]` or `{..}`, by its opening delimiter.
    Group(u8),
    /// A doc comment; whether it is an inner one (`//!`, `/*!`).
    Doc { inner: bool },
}

/// A token and where it stands in the text.
#[derive(Clone, Copy)]
pub(super) struct Token {
    pub(super) kind: Kind,
    pub(super) start: usize,
    pub(super) end: usize,
}

impl Token {
    /// What a group holds, between its delimiters.
    pub(super) const fn inside(&self) -> Range<usize> {
        self.start + 1..self.end - 1
    }
}

/// What a byte starts outside comments and literals.
#[derive(Clone, Copy)]
enum Class {
    Space,
    /// A character of a word; every byte of a non-ASCII one counts.
    Word,
    Open,
    Close,
    /// `"`
    Quote,
    /// `'`
    Tick,
    /// `/`, the start of a comment or a punctuation character.
    Slash,
    Punct,
}

/// The [`Class`] of every byte: one array read per byte of a text.
static CLASS: [Class; 256] = {
    let mut table = [Class::Punct; 256];
    let mut byte = 0_u8;
    loop {
        table[byte as usize] = match byte {
            b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c => Class::Space,
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | 0x80.. => Class::Word,
            b'(' | b'[' | b'{' => Class::Open,
            b')' | b']' | b'}' => Class::Close,
            b'"' => Class::Quote,
            b'\'' => Class::Tick,
            b'/' => Class::Slash,
            _ => Class::Punct,
        };
        if byte == u8::MAX {
            break table;
        }
        byte += 1;
    }
};

fn is_word(byte: u8) -> bool {
    matches!(CLASS[byte as usize], Class::Word)
}

/// The tokens of a part of a text, in order.
pub(super) struct Lexer<'a> {
    /// The text up to the part's end.
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Lexer<'a> {
    /// The tokens of `text` in `range`.
    pub(super) fn new(text: &'a str, range: Range<usize>) -> Self {
        Self {
            bytes: text.as_bytes().get(..range.end).unwrap_or_default(),
            at: range.start,
        }
    }

    /// Every token left, a group as one; `None` where the text ends inside a
    /// token or a group, or closes one it did not open.
    pub(super) fn trees(mut self) -> Option<Vec<Token>> {
        let mut trees = Vec::new();
        while let Some(token) = self.tree()? {
            trees.push(token);
        }
        Some(trees)
    }

    /// The next token, a group as one; `Some(None)` at the end, `None` as for
    /// [`Self::trees`].
    #[allow(clippy::option_option)]
    pub(super) fn tree(&mut self) -> Option<Option<Token>> {
        let bytes = self.bytes;
        loop {
            let start = self.at;
            if start >= bytes.len() {
                return Some(None);
            }
            let byte = bytes[start];
            let kind = match CLASS[byte as usize] {
                Class::Space => {
                    self.at += 1;
                    continue;
                }
                Class::Slash if starts_comment(bytes, start) => {
                    self.at = past_comment(bytes, start)?;
                    match doc_comment(bytes, start) {
                        Some(inner) => Kind::Doc { inner },
                        None => continue,
                    }
                }
                Class::Word => {
                    let (end, kind) = past_word(bytes, start)?;
                    self.at = end;
                    kind
                }
                Class::Quote => {
                    self.at = past_string(bytes, start)?;
                    Kind::Literal
                }
                Class::Tick => {
                    self.at = past_tick(bytes, start)?;
                    Kind::Literal
                }
                Class::Open => {
                    self.at = past_group(bytes, start)?;
                    Kind::Group(byte)
                }
                Class::Close => return None,
                Class::Slash | Class::Punct => {
                    self.at += 1;
                    Kind::Punct(byte)
                }
            };
            return Some(Some(Token {
                kind,
                start,
                end: self.at,
            }));
        }
    }
}

/// Past the group whose opening delimiter stands at `at`.
fn past_group(bytes: &[u8], mut at: usize) -> Option<usize> {
    let mut open = Vec::new();
    while at < bytes.len() {
        let byte = bytes[at];
        match CLASS[byte as usize] {
            Class::Space | Class::Punct => at += 1,
            Class::Word => {
                // Only these start the prefix of a raw string.
                if matches!(byte, b'r' | b'b' | b'c') {
                    at = past_word(bytes, at)?.0;
                } else {
                    at += 1;
                    while at < bytes.len() && is_word(bytes[at]) {
                        at += 1;
                    }
                }
            }
            Class::Open => {
                open.push(byte);
                at += 1;
            }
            Class::Close => {
                let opened = match byte {
                    b')' => b'(',
                    b']' => b'[',
                    _ => b'{',
                };
                if open.pop() != Some(opened) {
                    return None;
                }
                at += 1;
                if open.is_empty() {
                    return Some(at);
                }
            }
            Class::Quote => at = past_string(bytes, at)?,
            Class::Tick => at = past_tick(bytes, at)?,
            Class::Slash => {
                at = if starts_comment(bytes, at) {
                    past_comment(bytes, at)?
                } else {
                    at + 1
                };
            }
        }
    }
    None
}

/// Past the word at `at`, with the raw string it is the prefix of (`r"..`,
/// `br#"..`, `cr"..`). The prefix of any other literal (`b"..`, `b'..`) is a
/// word of its own: the literal after it is read like one without a prefix.
fn past_word(bytes: &[u8], at: usize) -> Option<(usize, Kind)> {
    let mut end = at;
    while end < bytes.len() && is_word(bytes[end]) {
        end += 1;
    }
    let raw = matches!(&bytes[at..end], b"r" | b"br" | b"cr");
    if !raw {
        return Some((end, Kind::Word));
    }
    let mut quote = end;
    while quote < bytes.len() && bytes[quote] == b'#' {
        quote += 1;
    }
    if quote < bytes.len() && bytes[quote] == b'"' {
        return Some((past_raw_string(bytes, quote, quote - end)?, Kind::Literal));
    }
    // `r#name`
    let raw_name = quote == end + 1 && quote < bytes.len() && is_word(bytes[quote]);
    if raw_name && end == at + 1 {
        while quote < bytes.len() && is_word(bytes[quote]) {
            quote += 1;
        }
        end = quote;
    }
    Some((end, Kind::Word))
}

/// Past the raw string whose quote stands at `at`, after `hashes` `#`s.
fn past_raw_string(bytes: &[u8], mut at: usize, hashes: usize) -> Option<usize> {
    loop {
        at += 1;
        while at < bytes.len() && bytes[at] != b'"' {
            at += 1;
        }
        if at >= bytes.len() {
            return None;
        }
        let mut found = 0;
        while found < hashes && at + 1 + found < bytes.len() && bytes[at + 1 + found] == b'#' {
            found += 1;
        }
        if found == hashes {
            return Some(at + 1 + hashes);
        }
    }
}

/// Past the string whose quote stands at `at`.
fn past_string(bytes: &[u8], mut at: usize) -> Option<usize> {
    at += 1;
    while at < bytes.len() {
        match bytes[at] {
            b'"' => return Some(at + 1),
            b'\\' => at += 2,
            _ => at += 1,
        }
    }
    None
}

/// Past the character literal or the lifetime whose `'` stands at `at`.
fn past_tick(bytes: &[u8], at: usize) -> Option<usize> {
    let first = *bytes.get(at + 1)?;
    if first == b'\\' {
        // `'\''`, `'\u{41}'`: the escaped character, then up to the quote.
        let mut end = at + 3;
        while end < bytes.len() && bytes[end] != b'\'' {
            end += 1;
        }
        return (end < bytes.len()).then_some(end + 1);
    }
    let width = match first {
        0xf0.. => 4,
        0xe0.. => 3,
        0xc0.. => 2,
        _ => 1,
    };
    if bytes.get(at + 1 + width) == Some(&b'\'') {
        return Some(at + 2 + width);
    }
    let mut end = at + 1;
    while end < bytes.len() && is_word(bytes[end]) {
        end += 1;
    }
    Some(end)
}

/// Whether the `/` at `at` starts a comment.
fn starts_comment(bytes: &[u8], at: usize) -> bool {
    matches!(bytes.get(at + 1), Some(b'/' | b'*'))
}

/// Past the comment at `at`: up to the end of its line, or past the `*/` that
/// closes it. A `\r\n` is one line end: a doc comment cut out with its `\r`
/// alone does not lex.
fn past_comment(bytes: &[u8], mut at: usize) -> Option<usize> {
    if bytes[at + 1] == b'/' {
        while at < bytes.len() && bytes[at] != b'\n' {
            at += 1;
        }
        return Some(at - usize::from(at < bytes.len() && bytes[at - 1] == b'\r'));
    }
    at += 2;
    let mut depth = 1;
    while at + 1 < bytes.len() {
        match (bytes[at], bytes[at + 1]) {
            (b'*', b'/') => {
                depth -= 1;
                at += 2;
                if depth == 0 {
                    return Some(at);
                }
            }
            (b'/', b'*') => {
                depth += 1;
                at += 2;
            }
            _ => at += 1,
        }
    }
    None
}

/// Whether the comment at `at` is a doc comment, and if so an inner one.
fn doc_comment(bytes: &[u8], at: usize) -> Option<bool> {
    match (bytes[at + 1], bytes.get(at + 2)?, bytes.get(at + 3)) {
        (_, b'!', _) => Some(true),
        // `////` and `/***` are plain comments, so is `/**/`.
        (b'/', b'/', next) if next != Some(&b'/') => Some(false),
        (b'*', b'*', next) if !matches!(next, Some(b'*' | b'/')) => Some(false),
        _ => None,
    }
}

/// Where each `macro_rules!` among the tokens of `text` in `range` starts and ends, in
/// order: at any depth, but for those another one writes. `None` as for [`Lexer::trees`].
pub(super) fn macro_definitions(text: &str, range: Range<usize>) -> Option<Vec<Range<usize>>> {
    const WORD: &str = "macro_rules";
    let mut found = Vec::new();
    // Few macro calls have the word.
    let may_hold_one = text.get(range.clone())?.contains(WORD);
    let mut open = Vec::from_iter(may_hold_one.then_some(range));
    while let Some(range) = open.pop() {
        let trees = Lexer::new(text, range).trees()?;
        for (at, tree) in trees.iter().enumerate() {
            if matches!(tree.kind, Kind::Group(_)) {
                // `macro_rules`, `!`, the name, the rules.
                let word = at.checked_sub(3).map(|at| trees[at]);
                match word.filter(|word| text.get(word.start..word.end) == Some(WORD)) {
                    Some(word) => found.push(word.start..tree.end),
                    None => open.push(tree.inside()),
                }
            }
        }
    }
    found.sort_unstable_by_key(|definition| definition.start);
    Some(found)
}

/// Whether an item is written among the tokens of `text` in `range`, at any depth:
/// whether one of the words that takes is there. A macro call, a `const` and a `static`
/// need none: they declare no type, and an item inside one has its own word. `true` where
/// the text ends inside a token.
pub(super) fn holds_item(text: &str, range: Range<usize>) -> bool {
    holds_word(text, range, &starts_item)
}

/// Whether `mod` is written among the tokens of `text` in `range`, at any depth. `true`
/// where the text ends inside a token.
pub(super) fn holds_module(text: &str, range: Range<usize>) -> bool {
    holds_word(text, range, &|word| word == b"mod")
}

/// Whether a `cfg` or a `cfg_attr` is written among the tokens of `text` in `range`, at any
/// depth. `true` where the text ends inside a token.
pub(super) fn holds_gate(text: &str, range: Range<usize>) -> bool {
    holds_word(text, range, &gates)
}

/// [`holds_item`] or [`holds_gate`].
pub(super) fn holds_gated_item(text: &str, range: Range<usize>) -> bool {
    holds_word(text, range, &|word| gates(word) || starts_item(word))
}

fn gates(word: &[u8]) -> bool {
    matches!(word, b"cfg" | b"cfg_attr")
}

fn starts_item(word: &[u8]) -> bool {
    matches!(
        word,
        b"enum"
            | b"extern"
            | b"fn"
            | b"impl"
            | b"mod"
            | b"struct"
            | b"trait"
            | b"type"
            | b"union"
            | b"use"
    )
}

/// Whether a word `wanted` holds for is among the tokens of `text` in `range`, at any
/// depth; `true` where the text ends inside a token.
fn holds_word(text: &str, range: Range<usize>, wanted: &dyn Fn(&[u8]) -> bool) -> bool {
    let bytes = text.as_bytes().get(..range.end).unwrap_or_default();
    let mut at = range.start;
    while at < bytes.len() {
        let end = match CLASS[bytes[at] as usize] {
            Class::Space | Class::Punct | Class::Open | Class::Close => {
                at += 1;
                continue;
            }
            Class::Slash if starts_comment(bytes, at) => past_comment(bytes, at),
            Class::Slash => Some(at + 1),
            Class::Quote => past_string(bytes, at),
            Class::Tick => past_tick(bytes, at),
            Class::Word => past_word(bytes, at).map(|(end, _)| end),
        };
        let Some(end) = end else {
            return true;
        };
        // The shortest of the words has two letters, the longest eight.
        if matches!(end - at, 2..=8) && wanted(&bytes[at..end]) {
            return true;
        }
        at = end;
    }
    false
}

/// The hash of the tokens of `text` with each of the `left_out` parts (in
/// order, each from the end of a token to the start of one) read as nothing.
///
/// What is hashed is the text itself, the tokens that touch in one piece, so every
/// run of whitespace and plain comments between two tokens is the end of one: the
/// same pieces give the same tokens, with the same ones touching (which is what
/// printing a token stream shows). `None` where the text ends inside a token.
pub(super) fn token_hash(text: &str, left_out: &[Range<usize>]) -> Option<u64> {
    use crate::trust::{HASH_SEED, hash_bytes, hash_word};
    /// The word a part left out counts as: eight bytes UTF-8 text never holds.
    const LEFT_OUT: u64 = 0xfefe_fefe_fefe_fefe;
    let bytes = text.as_bytes();
    let mut hash = HASH_SEED;
    let mut skip = 0;
    // The tokens from `piece` to `at` touch.
    let mut piece = 0;
    let mut at = 0;
    while at < bytes.len() {
        if skip < left_out.len() && at >= left_out[skip].start {
            hash = hash_word(hash_bytes(hash, &bytes[piece..at]), LEFT_OUT);
            at = left_out[skip].end;
            piece = at;
            skip += 1;
            continue;
        }
        let gap = match CLASS[bytes[at] as usize] {
            Class::Space => {
                let mut end = at + 1;
                while end < bytes.len() && bytes[end] == b' ' {
                    end += 1;
                }
                Some(end)
            }
            Class::Slash if starts_comment(bytes, at) && doc_comment(bytes, at).is_none() => {
                Some(past_comment(bytes, at)?)
            }
            _ => None,
        };
        if let Some(end) = gap {
            if piece < at {
                hash = hash_bytes(hash, &bytes[piece..at]);
            }
            at = end;
            piece = end;
            continue;
        }
        at = match CLASS[bytes[at] as usize] {
            Class::Slash if starts_comment(bytes, at) => past_comment(bytes, at)?,
            Class::Quote => past_string(bytes, at)?,
            Class::Tick => past_tick(bytes, at)?,
            Class::Word => past_word(bytes, at)?.0,
            _ => at + 1,
        };
    }
    if piece < at {
        hash = hash_bytes(hash, bytes.get(piece..at)?);
    }
    Some(hash)
}

#[cfg(test)]
pub(super) mod tests;
