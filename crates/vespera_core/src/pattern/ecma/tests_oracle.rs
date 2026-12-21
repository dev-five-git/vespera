//! Differential tests of [`build`] against a hand-written ECMA-262 oracle:
//! the class tables over every scalar value of the first two planes, random
//! patterns matched by a tiny backtracking matcher that knows the ECMA
//! classes, and a token-soup run that only asks `build` never to panic and
//! the respelling never to change whether a pattern parses.
//!
//! The oracle is deliberately independent of `regex`: it spells the ECMA
//! tables out as code-point lists, and its only notion of case is the handful
//! of folding orbits of [`ALPHABET`].

use std::borrow::Cow;
use std::fmt::Write as _;

use regex_syntax::ast::parse::Parser;

use super::{build, ecma_incompatibility, ecma_pattern};

/// ECMA-262 `\d`.
const fn is_digit(c: char) -> bool {
    c.is_ascii_digit()
}

/// ECMA-262 `\w` (without the `u` + `i` extension).
const fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// ECMA-262 `\s`: `WhiteSpace` (TAB, VT, FF, ZWNBSP and every `Zs`) plus
/// `LineTerminator` (LF, CR, LS, PS).  The `Zs` list is Unicode 16's.
const fn is_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\u{B}' | '\u{C}' | '\u{FEFF}' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\n'
                | '\r'
                | '\u{2028}'
                | '\u{2029}'
    )
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Perl {
    Digit,
    Word,
    Space,
}

impl Perl {
    const ALL: [Self; 3] = [Self::Digit, Self::Word, Self::Space];

    const fn has(self, c: char) -> bool {
        match self {
            Self::Digit => is_digit(c),
            Self::Word => is_word(c),
            Self::Space => is_space(c),
        }
    }

    const fn letter(self, negated: bool) -> char {
        match (self, negated) {
            (Self::Digit, false) => 'd',
            (Self::Digit, true) => 'D',
            (Self::Word, false) => 'w',
            (Self::Word, true) => 'W',
            (Self::Space, false) => 's',
            (Self::Space, true) => 'S',
        }
    }
}

/// Every Perl class, bare and in a bracketed class, agrees with the ECMA
/// table on every scalar value of planes 0 and 1 (the second plane holds the
/// mathematical digits Unicode `\d` takes).
#[test]
fn the_classes_are_the_ecma_tables_on_two_planes() {
    for kind in Perl::ALL {
        for negated in [false, true] {
            let letter = kind.letter(negated);
            let bare = build(&format!(r"^\{letter}$")).unwrap();
            let bracketed = build(&format!(r"^[\{letter}]$")).unwrap();
            let complement = build(&format!(r"^[^\{letter}]$")).unwrap();
            let mut text = String::new();
            for c in (0..0x2_0000).filter_map(char::from_u32) {
                text.clear();
                text.push(c);
                let expected = kind.has(c) != negated;
                assert_eq!(bare.is_match(&text), expected, r"\{letter} on {c:?}");
                assert_eq!(bracketed.is_match(&text), expected, r"[\{letter}] on {c:?}");
                assert_eq!(
                    complement.is_match(&text),
                    !expected,
                    r"[^\{letter}] on {c:?}"
                );
            }
        }
    }
}

/// The characters patterns and texts are drawn from: both cases of ASCII and
/// of a Latin-1 letter, the two characters Unicode folds onto ASCII (`ſ`,
/// the Kelvin sign), ASCII / Arabic-Indic / fullwidth digits, and the white
/// space where ECMA-262 and Unicode disagree (NEL, ZWNBSP).
const ALPHABET: [char; 24] = [
    'a', 'Z', 's', 'S', 'k', 'K', 'ſ', '\u{212A}', 'é', 'É', '0', '7', '٣', '３', '_', '-', ' ',
    '\t', '\n', '\u{85}', '\u{A0}', '\u{FEFF}', '\u{2028}', '\u{3000}',
];

/// Unicode simple case folding, for [`ALPHABET`] and the range bounds.
fn fold(c: char) -> char {
    match c {
        'ſ' => 's',
        '\u{212A}' => 'k',
        'É' => 'é',
        _ => c.to_ascii_lowercase(),
    }
}

/// The characters that fold like `c` when `caseless`, else `c` alone.
fn orbit(c: char, caseless: bool) -> Vec<char> {
    if !caseless {
        return vec![c];
    }
    let folded = fold(c);
    let mut orbit = vec![folded, folded.to_ascii_uppercase()];
    match folded {
        's' => orbit.push('ſ'),
        'k' => orbit.push('\u{212A}'),
        'é' => orbit.push('É'),
        _ => {}
    }
    orbit
}

#[derive(Clone, Debug)]
enum Item {
    Char(char),
    Range(char, char),
    Perl(Perl, bool),
    Nested(bool, Vec<Self>),
}

#[derive(Clone, Debug)]
enum Node {
    Char(char),
    Perl(Perl, bool),
    Class(bool, Vec<Item>),
    /// `\b` (`false`) or `\B` (`true`).
    Boundary(bool),
    /// Alternatives; `true` = capturing.
    Group(bool, Vec<Vec<Self>>),
    Optional(Box<Self>),
    Star(Box<Self>),
    Start,
    End,
}

/// Whether the bracketed class holds `c`.
///
/// Under `(?i)` `regex` closes every class under case folding before it
/// negates it, nested classes first; a Perl class inside brackets is such a
/// nested class, which is where a caseless `[\w]` picks up `ſ` and the
/// Kelvin sign (the documented difference).
fn class_has(negated: bool, items: &[Item], c: char, caseless: bool) -> bool {
    let hit = orbit(c, caseless).into_iter().any(|member| {
        items.iter().any(|item| match item {
            Item::Char(literal) => *literal == member,
            Item::Range(low, high) => (*low..=*high).contains(&member),
            Item::Perl(kind, negated) => {
                *negated != orbit(member, caseless).into_iter().any(|c| kind.has(c))
            }
            Item::Nested(negated, items) => class_has(*negated, items, member, caseless),
        })
    });
    negated != hit
}

/// Backtracking matcher: does `nodes` match at `at`, with `rest` accepting
/// the position it ends at?
fn matches_at(
    nodes: &[Node],
    text: &[char],
    at: usize,
    caseless: bool,
    rest: &dyn Fn(usize) -> bool,
) -> bool {
    let Some((node, tail)) = nodes.split_first() else {
        return rest(at);
    };
    let then = |next: usize| matches_at(tail, text, next, caseless, rest);
    let one = |accepts: &dyn Fn(char) -> bool| text.get(at).is_some_and(|c| accepts(*c));
    match node {
        Node::Char(literal) => one(&|c| orbit(*literal, caseless).contains(&c)) && then(at + 1),
        // A bare Perl class is the ECMA class whatever the case flag.
        Node::Perl(kind, negated) => one(&|c| kind.has(c) != *negated) && then(at + 1),
        Node::Class(negated, items) => {
            one(&|c| class_has(*negated, items, c, caseless)) && then(at + 1)
        }
        Node::Boundary(negated) => {
            let before = at.checked_sub(1).is_some_and(|i| is_word(text[i]));
            let after = text.get(at).is_some_and(|c| is_word(*c));
            ((before != after) != *negated) && then(at)
        }
        Node::Group(_, alternatives) => alternatives
            .iter()
            .any(|alternative| matches_at(alternative, text, at, caseless, &then)),
        Node::Optional(inner) => {
            matches_at(std::slice::from_ref(inner), text, at, caseless, &then) || then(at)
        }
        Node::Star(inner) => {
            then(at)
                || matches_at(std::slice::from_ref(inner), text, at, caseless, &|next| {
                    // An iteration that consumed nothing cannot help.
                    next > at && matches_at(nodes, text, next, caseless, rest)
                })
        }
        Node::Start => at == 0 && then(at),
        Node::End => at == text.len() && then(at),
    }
}

/// `Regex::is_match`: an unanchored search.
fn oracle_is_match(nodes: &[Node], text: &str, caseless: bool) -> bool {
    let text: Vec<char> = text.chars().collect();
    (0..=text.len()).any(|start| matches_at(nodes, &text, start, caseless, &|_| true))
}

/// A literal, spelled so that it means itself in and out of a class.
fn write_char(out: &mut String, c: char) {
    if c.is_alphanumeric() {
        out.push(c);
    } else {
        write!(out, r"\x{{{:X}}}", u32::from(c)).unwrap();
    }
}

fn write_items(out: &mut String, negated: bool, items: &[Item]) {
    out.push('[');
    if negated {
        out.push('^');
    }
    for item in items {
        match item {
            Item::Char(c) => write_char(out, *c),
            Item::Range(low, high) => {
                write_char(out, *low);
                out.push('-');
                write_char(out, *high);
            }
            Item::Perl(kind, negated) => {
                out.push('\\');
                out.push(kind.letter(*negated));
            }
            Item::Nested(negated, items) => write_items(out, *negated, items),
        }
    }
    out.push(']');
}

fn write_nodes(out: &mut String, nodes: &[Node]) {
    for node in nodes {
        match node {
            Node::Char(c) => write_char(out, *c),
            Node::Perl(kind, negated) => {
                out.push('\\');
                out.push(kind.letter(*negated));
            }
            Node::Class(negated, items) => write_items(out, *negated, items),
            Node::Boundary(negated) => out.push_str(if *negated { r"\B" } else { r"\b" }),
            Node::Group(capturing, alternatives) => {
                out.push_str(if *capturing { "(" } else { "(?:" });
                for (index, alternative) in alternatives.iter().enumerate() {
                    if index > 0 {
                        out.push('|');
                    }
                    write_nodes(out, alternative);
                }
                out.push(')');
            }
            Node::Optional(inner) => {
                write_nodes(out, std::slice::from_ref(inner));
                out.push('?');
            }
            Node::Star(inner) => {
                write_nodes(out, std::slice::from_ref(inner));
                out.push('*');
            }
            Node::Start => out.push('^'),
            Node::End => out.push('$'),
        }
    }
}

/// xorshift64*: a fixed seed, so a failure names a reproducible pattern.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, bound: usize) -> usize {
        usize::try_from(self.next() % bound as u64).unwrap()
    }

    fn flip(&mut self) -> bool {
        self.below(2) == 0
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }

    fn items(&mut self, depth: usize) -> Vec<Item> {
        (0..=self.below(3))
            .map(|_| match self.below(if depth == 0 { 7 } else { 8 }) {
                0..=2 => Item::Perl(self.pick(&Perl::ALL), self.flip()),
                3 | 4 => Item::Char(self.pick(&ALPHABET)),
                5 => Item::Range('a', 'z'),
                6 => {
                    let (low, high) = self.pick(&[('0', '9'), ('A', 'Z'), ('\u{80}', '\u{FF}')]);
                    Item::Range(low, high)
                }
                _ => Item::Nested(self.flip(), self.items(depth - 1)),
            })
            .collect()
    }

    /// A node that consumes exactly one character (what `?` / `*` repeat).
    fn atom(&mut self, depth: usize) -> Node {
        match self.below(if depth == 0 { 9 } else { 11 }) {
            0..=2 => Node::Perl(self.pick(&Perl::ALL), self.flip()),
            3..=5 => Node::Class(self.flip(), self.items(2)),
            6..=8 => Node::Char(self.pick(&ALPHABET)),
            _ => Node::Group(
                self.flip(),
                (0..=self.below(2))
                    .map(|_| self.sequence(depth - 1))
                    .collect(),
            ),
        }
    }

    fn sequence(&mut self, depth: usize) -> Vec<Node> {
        (0..=self.below(3))
            .map(|_| match self.below(12) {
                0 => Node::Boundary(false),
                1 => Node::Boundary(true),
                2 => Node::Start,
                3 => Node::End,
                4 => Node::Optional(Box::new(self.atom(depth))),
                5 => Node::Star(Box::new(self.atom(depth))),
                _ => self.atom(depth),
            })
            .collect()
    }

    fn text(&mut self) -> String {
        (0..self.below(5)).map(|_| self.pick(&ALPHABET)).collect()
    }
}

/// Random patterns over the Perl classes (bare, bracketed, negated, nested),
/// word boundaries, groups, repetition and `(?i)`: the compiled regex matches
/// exactly the texts the ECMA oracle matches.
#[test]
fn random_patterns_match_like_the_ecma_oracle() {
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    let mut texts: Vec<String> = ALPHABET.iter().map(char::to_string).collect();
    texts.push(String::new());
    for _ in 0..2_000 {
        let nodes = random.sequence(2);
        let caseless = random.below(3) == 0;
        let mut pattern = String::from(if caseless { "(?i)" } else { "" });
        write_nodes(&mut pattern, &nodes);
        // The macro refuses a construct ECMA-262 reads differently (see
        // `ecma_incompatibility`); this oracle models the ECMA subset only.
        if ecma_incompatibility(&pattern).is_some() {
            continue;
        }
        let regex = build(&pattern).unwrap_or_else(|error| panic!("{pattern}: {error}"));
        let random_texts: Vec<String> = (0..24).map(|_| random.text()).collect();
        for text in texts.iter().chain(&random_texts) {
            assert_eq!(
                regex.is_match(text),
                oracle_is_match(&nodes, text, caseless),
                "pattern {pattern:?} (compiled as {:?}) on {text:?}",
                regex.as_str()
            );
        }
    }
}

/// The oracle's own reading of the one documented `(?i)` difference, so the
/// random run above is known to cover it: a bare caseless `\w` stays ASCII,
/// a bracketed one also takes `ſ` and the Kelvin sign.
#[test]
fn the_caseless_bracketed_word_class_is_the_documented_difference() {
    for (pattern, long_s) in [(r"(?i)^\w$", false), (r"(?i)^[\w-]$", true)] {
        let regex = build(pattern).unwrap();
        assert_eq!(regex.is_match("ſ"), long_s, "{pattern}");
        assert_eq!(regex.is_match("\u{212A}"), long_s, "{pattern}");
        assert!(regex.is_match("S") && regex.is_match("k"), "{pattern}");
    }
    let bracketed = [Node::Class(false, vec![Item::Perl(Perl::Word, false)])];
    assert!(oracle_is_match(&bracketed, "ſ", true));
    assert!(!oracle_is_match(&bracketed, "ſ", false));
    assert!(!oracle_is_match(
        &[Node::Perl(Perl::Word, false)],
        "ſ",
        true
    ));
}

/// Pieces of pattern syntax glued at random — mostly invalid, often
/// nonsensical.
const TOKENS: [&str; 44] = [
    r"\d",
    r"\w",
    r"\s",
    r"\D",
    r"\W",
    r"\S",
    r"\b",
    r"\B",
    "[",
    "]",
    "[^",
    "^",
    "-",
    "(",
    ")",
    "(?i)",
    "(?-u)",
    "(?x)",
    "(?i:",
    "(?-u:",
    "(?s-u)",
    "|",
    "*",
    "+",
    "?",
    "{2}",
    "{1,",
    r"\\",
    "\\",
    r"\p{L}",
    r"\P{Greek}",
    r"\pN",
    "a",
    "é",
    ".",
    " ",
    "#",
    "\n",
    "&&",
    "--",
    "~~",
    "[:alpha:]",
    r"\x41",
    r"\u{A0}",
];

/// `build` never panics, whatever it is given, and the respelling keeps a
/// pattern's syntax intact: one that parses still parses once respelled, and
/// the outcome of `build` is that of the respelled pattern, or of the pattern
/// as written when only the respelling fails to compile.  The outcome is a
/// function of the pattern alone, so the derive macro (expansion time) and
/// the generated validator (first use), which both call `build`, agree.
#[test]
fn build_never_panics_and_falls_back_to_the_pattern_as_written() {
    let mut random = Random(0xD1B5_4A32_D192_ED03);
    let (mut respelled, mut fell_back, mut refused) = (0_u32, 0_u32, 0_u32);
    for _ in 0..20_000 {
        let pattern: String = (0..=random.below(8))
            .map(|_| random.pick(&TOKENS))
            .collect();
        // A construct the macro refuses (see `ecma_incompatibility`) is an
        // error whatever the respelling does.
        if ecma_incompatibility(&pattern).is_some() {
            assert!(build(&pattern).is_err(), "{pattern:?}");
            refused += 1;
            continue;
        }
        let built = build(&pattern);
        let as_written = super::build_as_written(&pattern);
        let ecma = ecma_pattern(&pattern);
        let parses = Parser::new().parse(&pattern).is_ok();
        match &ecma {
            Cow::Borrowed(_) => {
                assert_eq!(built.is_ok(), as_written.is_ok(), "{pattern:?}");
            }
            Cow::Owned(ecma) => {
                respelled += 1;
                assert!(
                    parses,
                    "only a pattern that parses is respelled: {pattern:?}"
                );
                assert!(
                    Parser::new().parse(ecma).is_ok(),
                    "{pattern:?} was respelled as {ecma:?}, which does not parse"
                );
                let respelled_regex = super::build_as_written(ecma);
                fell_back += u32::from(respelled_regex.is_err() && as_written.is_ok());
                let expected = respelled_regex.as_ref().or(as_written.as_ref());
                assert_eq!(
                    built.as_ref().map(regex::Regex::as_str).ok(),
                    expected.map(regex::Regex::as_str).ok(),
                    "{pattern:?}"
                );
                // Built twice, it is the same regex.
                assert_eq!(
                    build(&pattern).map(|regex| regex.as_str().to_owned()).ok(),
                    built.map(|regex| regex.as_str().to_owned()).ok()
                );
            }
        }
    }
    assert!(respelled > 1_000, "the run respelled {respelled} patterns");
    assert!(fell_back > 0, "the run never took the as-written fallback");
    assert!(refused > 0, "the run never met a refused construct");
}
