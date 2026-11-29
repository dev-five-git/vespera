//! Shared per-crate storage for attribute-macro metadata.
//!
//! `#[route]` and `#[cron]` both accumulate one metadata entry per attribute
//! expansion into a process-global map keyed by
//! [`crate::schema_impl::current_crate_key`], so a long-lived rust-analyzer
//! proc-macro server (one process, many crates) never leaks crate A's entries
//! into crate B. The bookkeeping around that map — poison-tolerant locking,
//! copy-on-write bucket mutation, and replace-insert keyed by
//! `(fn_name, file_path, scope)` — is identical for both, and lives here once.
//!
//! # Key items
//!
//! - [`CrateStorage`] - the static's type: per-crate buckets of `T`
//! - [`SourceIdentified`] - what makes two entries "the same source item"
//! - [`register`] - replace-insert one entry into the current crate's bucket
//! - [`current_crate_items`] - cheap `Arc` snapshot of the current crate's bucket

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use syn::ext::IdentExt;

/// Type of a per-crate metadata storage static.
///
/// Keyed by [`crate::schema_impl::current_crate_key`]; each bucket is an
/// [`Arc`] so [`current_crate_items`] hands out a snapshot without deep-cloning
/// every stored entry.
pub type CrateStorage<T> = LazyLock<Mutex<HashMap<String, Arc<Vec<T>>>>>;

/// Metadata that identifies the source item (function) an entry came from.
///
/// Two entries describe the same source item when they share a function name
/// AND a source path (AND a scope, when both know theirs) — what a re-expansion
/// of the same attribute produces, which must replace rather than duplicate
/// the previous entry.
pub trait SourceIdentified {
    /// Name of the annotated function (e.g., `"get_user"`).
    fn fn_name(&self) -> &str;
    /// Source file path, when the compiler exposed one.
    fn file_path(&self) -> Option<&str>;
    /// Where inside the file the item lives (e.g. its inline `mod` path), when
    /// known.  Two entries match only when their scopes are equal; two unknown
    /// scopes match each other, so an unlocated re-expansion still replaces.
    /// An unknown scope never replaces a known one: the item it could be is a
    /// different function of the same name (a `macro_rules!` expansion in
    /// another module), which must be kept beside it.
    fn scope(&self) -> Option<&str>;
}

/// Whether two entries came from the same function in the same file,
/// treating `\` and `/` as equivalent separators (scope not compared).
fn same_fn_and_file<T: SourceIdentified>(left: &T, right: &T) -> bool {
    left.fn_name() == right.fn_name()
        && crate::file_utils::paths_equal_normalized(left.file_path(), right.file_path())
}

/// Whether two entries came from the same function in the same file (and the
/// same scope inside it).
fn same_source<T: SourceIdentified>(left: &T, right: &T) -> bool {
    same_fn_and_file(left, right)
        && match (left.scope(), right.scope()) {
            (Some(left), Some(right)) => left == right,
            (None, None) => true,
            _ => false,
        }
}

/// Whether the saved on-disk text of `info`'s file (read through the
/// fingerprint-validated `file_cache`) declares `info`'s function exactly
/// once. Only the long-lived server keeps entries of edited-away text, so
/// rustc never asks.
fn single_declaration_in_ide<T: SourceIdentified>(info: &T) -> bool {
    in_long_lived_server()
        && info.file_path().is_some_and(|file| {
            crate::schema_macro::file_cache::get_file_content(std::path::Path::new(file))
                .is_some_and(|content| count_fn_declarations(&content, info.fn_name()) == 1)
        })
}

/// Replace-insert one metadata entry in the current crate's bucket.
///
/// A re-expansion of the same source item (same function name, same normalized
/// file path, and the same scope: two known scopes must be equal, two unknown
/// ones match, a known and an unknown scope do not) overwrites the previous
/// entry; anything else is appended.
///
/// An entry whose scope is unknown next to a known-scope entry of the same
/// function and file is a stale view of that function (an IDE expansion of
/// the unsaved buffer). Inside the IDE, when the saved file declares the
/// function once, the unknown entry is not kept beside the known one: a later save
/// registers the known scope and would otherwise leave the stale entry behind
/// as a twin, so `vespera!` would mount the function twice. A file declaring
/// the name more than once, and rustc, keep both (a `macro_rules!`
/// expansion of the same name is a different function).
pub fn register<T: Clone + SourceIdentified>(storage: &CrateStorage<T>, info: T) {
    let mut guard = storage.lock().unwrap_or_else(PoisonError::into_inner);
    let bucket = Arc::make_mut(
        guard
            .entry(crate::schema_impl::current_crate_key())
            .or_insert_with(|| Arc::new(Vec::new())),
    );
    if let Some(existing) = bucket
        .iter_mut()
        .find(|existing| same_source(&**existing, &info))
    {
        *existing = info;
        return;
    }
    let rival = |existing: &T| {
        existing.scope().is_some() != info.scope().is_some() && same_fn_and_file(existing, &info)
    };
    if bucket.iter().any(rival) && single_declaration_in_ide(&info) {
        if info.scope().is_none() {
            return;
        }
        bucket
            .retain(|existing| !(existing.scope().is_none() && same_fn_and_file(existing, &info)));
    }
    bucket.push(info);
}

/// Snapshot of the current crate's bucket — a cheap `Arc` clone, so consumers
/// never deep-clone every stored entry.
#[must_use]
pub fn current_crate_items<T>(storage: &CrateStorage<T>) -> Arc<Vec<T>> {
    storage
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&crate::schema_impl::current_crate_key())
        .cloned()
        .unwrap_or_else(|| Arc::new(Vec::new()))
}

/// The entries whose source file still declares their function.
///
/// [`register`] replaces an entry only when the SAME function is expanded
/// again, so in a long-lived rust-analyzer proc-macro server a renamed or
/// deleted handler / job leaves its old entry behind — and `vespera!` would
/// mount a function that no longer exists.  Inside that server, entries are
/// checked against the saved on-disk text (the fingerprint-validated
/// `file_cache`, so a file is read once per change; an unsaved buffer is not
/// seen); one without a file path
/// or whose file cannot be read is kept.  Under rustc the storage only ever
/// holds the current compilation, so nothing is filtered: a handler / job a
/// `macro_rules!` macro generates (`h!(list)`) has no literal `fn list` in
/// its file and must not be dropped.  Borrows when nothing is stale.
pub fn retain_declared<T: Clone + SourceIdentified>(items: &[T]) -> std::borrow::Cow<'_, [T]> {
    retain_declared_if(items, in_long_lived_server())
}

/// Whether this process is rust-analyzer's long-lived proc-macro server,
/// whose storage keeps entries of edited-away items.
pub fn in_long_lived_server() -> bool {
    static IN_IDE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *IN_IDE.get_or_init(|| is_rust_analyzer(std::env::current_exe().ok().as_deref()))
        || test_ide::forced()
}

/// Test-only switch emulating the IDE for [`retain_declared`].
#[cfg(test)]
pub mod test_ide {
    use std::cell::Cell;

    thread_local! {
        static FORCED: Cell<bool> = const { Cell::new(false) };
    }

    pub fn forced() -> bool {
        FORCED.with(Cell::get)
    }

    /// Emulates rust-analyzer on this thread until the guard drops.
    pub fn force() -> impl Drop {
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                FORCED.with(|forced| forced.set(false));
            }
        }
        FORCED.with(|forced| forced.set(true));
        Restore
    }
}

#[cfg(not(test))]
mod test_ide {
    pub(super) const fn forced() -> bool {
        false
    }
}

/// Whether `exe` is rust-analyzer's (long-lived) proc-macro server.
pub fn is_rust_analyzer(exe: Option<&std::path::Path>) -> bool {
    exe.and_then(std::path::Path::file_name)
        .is_some_and(|name| name.to_string_lossy().contains("rust-analyzer"))
}

/// [`retain_declared`], filtering only when `filter` (inside the IDE).
fn retain_declared_if<T: Clone + SourceIdentified>(
    items: &[T],
    filter: bool,
) -> std::borrow::Cow<'_, [T]> {
    let declared = |item: &T| {
        item.file_path().is_none_or(|file| {
            crate::schema_macro::file_cache::get_file_content(std::path::Path::new(file))
                .is_none_or(|content| {
                    let moved = item
                        .scope()
                        .is_some_and(|scope| moved_away(&content, item.fn_name(), scope));
                    !moved
                        && (declares_fn(&content, item.fn_name())
                            || may_come_from_macro(&content, item.fn_name())
                            || builds_names_from_fragments(&content))
                })
        })
    };
    if !filter || items.iter().all(declared) {
        std::borrow::Cow::Borrowed(items)
    } else {
        std::borrow::Cow::Owned(
            items
                .iter()
                .filter(|item| declared(item))
                .cloned()
                .collect(),
        )
    }
}

/// Whether `content` declares `name` exactly once, at a module other than
/// `scope`: an entry of `scope` is then a stale view of the function (it moved
/// between inline modules in the IDE buffer). A name declared twice, or one
/// whose module is unknown, never counts as moved (round-37 MR2-L3).
fn moved_away(content: &str, name: &str, scope: &str) -> bool {
    count_fn_declarations(content, name) == 1
        && declaring_module(content, name).is_some_and(|module| module != scope)
}

/// The inline-module path (`a::b`, `""` at the top level) of the one
/// module-level `fn name` of `content`; `None` when there is not exactly one
/// or the text does not parse.
fn declaring_module(content: &str, name: &str) -> Option<String> {
    let file = syn::parse_file(content).ok()?;
    let mut found = Vec::new();
    collect_fn_modules(&file.items, "", name, &mut found);
    let [module] = found.as_slice() else {
        return None;
    };
    Some(module.clone())
}

/// Pushes the inline-module path of every module-level `fn name` under
/// `items` (`module` is the path of `items`' own module).
fn collect_fn_modules(items: &[syn::Item], module: &str, name: &str, found: &mut Vec<String>) {
    for item in items {
        match item {
            syn::Item::Fn(function) if function.sig.ident.unraw() == name => {
                found.push(module.to_owned());
            }
            syn::Item::Mod(syn::ItemMod {
                ident,
                content: Some((_, inner)),
                ..
            }) => {
                let path = if module.is_empty() {
                    ident.unraw().to_string()
                } else {
                    format!("{module}::{}", ident.unraw())
                };
                collect_fn_modules(inner, &path, name, found);
            }
            _ => {}
        }
    }
}

/// Whether `content` builds item names from fragments (`paste!` with
/// `[<get_ $x>]`, `concat_idents!`): such a handler / job has no literal
/// `fn name` text, so the file cannot show whether it still exists, and its
/// entries are kept (IDE filter only; rustc never filters).
fn builds_names_from_fragments(content: &str) -> bool {
    content.contains("[<")
        || contains_ident(content, "paste")
        || contains_ident(content, "concat_idents")
}

/// Reserved words that take a `!` without being a macro name (`if!(x)`,
/// `match!(x)`): an invocation's name is never one of them.
const RUST_KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "dyn", "else", "enum", "extern", "fn",
    "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref",
    "return", "static", "struct", "trait", "type", "unsafe", "use", "where", "while", "yield",
];

/// Whether a macro invocation of `content` names `name` (`h!(list);` may
/// generate `list` from `macro_rules! h`): such a handler / job has no
/// literal `fn name` in its file, so its entry is kept. A name a
/// `macro_rules!` body spells out keeps its `fn name` text and is covered by
/// [`declares_fn`]. Textual like [`declares_fn`], but only the arguments of
/// an `ident!(` / `ident![` / `ident!{` invocation count, outside string
/// literals: `tracing::info!("list called")` does not keep `list`.
fn may_come_from_macro(content: &str, name: &str) -> bool {
    // The whole text, not line by line: an invocation's argument group may
    // run over several lines (`gen!(` / `list,` / `);`).
    let code = content
        .lines()
        .map(strip_string_literals)
        .collect::<Vec<_>>()
        .join("\n");
    code.match_indices('!').any(|(bang, _)| {
        // `ident!(`: the `!` follows a name, so `if !(x)` and `a != (b)`
        // are not invocations, and neither is a keyword's `if!(x)`.
        let word = &code[code[..bang].trim_end_matches(is_ident_char).len()..bang];
        let follows_name = !word.is_empty() && !RUST_KEYWORDS.contains(&word);
        let rest = code[bang + 1..].trim_start();
        follows_name
            && rest.starts_with(['(', '[', '{'])
            && contains_ident(invocation_arguments(&rest[1..]), name)
    })
}

/// The text of a macro invocation's argument group, given the text after its
/// opening bracket: up to the matching close bracket, so `log!(x); list();`
/// does not hand `list` to `log!`. An unclosed group (the invocation runs past
/// the end of the text) yields the rest of the text.
fn invocation_arguments(rest: &str) -> &str {
    let mut depth = 0usize;
    for (at, c) in rest.char_indices() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' if depth == 0 => return &rest[..at],
            ')' | ']' | '}' => depth -= 1,
            _ => {}
        }
    }
    rest
}

/// `line` as code: the contents of its string literals removed (the quotes,
/// and a raw string's `#`s, stay), the body of each char literal removed too
/// (`')'` becomes `''`, so its `)` closes no group) and a `//` line comment
/// cut off (round-40 MR2-L1). The `"` of `'"'` opens no string, and a string
/// literal spanning lines is not seen as one.
fn strip_string_literals(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '/' && chars.get(i + 1) == Some(&'/') {
            break;
        }
        if let Some(end) = char_literal_end(&chars, i) {
            out.push('\'');
            out.push('\'');
            i = end;
        } else if let Some((open_end, close_start, end)) = string_literal_span(&chars, i) {
            out.extend(&chars[i..open_end]);
            out.extend(&chars[close_start..end]);
            i = end;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// The end (exclusive) of the char literal starting at `start` (`'x'`,
/// `'"'`, `'\n'`, `'\''`, `'\u{..}'`); `None` when the quote opens a lifetime
/// or label.
fn char_literal_end(chars: &[char], start: usize) -> Option<usize> {
    if chars.get(start) != Some(&'\'') {
        return None;
    }
    if chars.get(start + 1) == Some(&'\\') {
        let escape = chars.get(start + 3..)?;
        return escape
            .iter()
            .take(10)
            .position(|c| *c == '\'')
            .map(|at| start + 3 + at + 1);
    }
    (chars.get(start + 2) == Some(&'\'')).then_some(start + 3)
}

/// The string literal starting at `start` (`"…"`, or `r#"…"#` with any number
/// of `#`s) as `(open_end, close_start, end)`: `chars[..open_end]` is the
/// opening quote, `chars[close_start..end]` the closing one, and the body
/// between them is dropped. An unterminated literal runs to the end of the
/// line (nothing after its opening quote is kept).
fn string_literal_span(chars: &[char], start: usize) -> Option<(usize, usize, usize)> {
    let (open_end, hashes) = match chars.get(start)? {
        '"' => (start + 1, None),
        'r' if raw_prefix_starts_at(chars, start) => {
            let hashes = chars[start + 1..].iter().take_while(|c| **c == '#').count();
            if chars.get(start + 1 + hashes) != Some(&'"') {
                return None;
            }
            (start + 2 + hashes, Some(hashes))
        }
        _ => return None,
    };
    let len = chars.len();
    let mut at = open_end;
    while at < len {
        match hashes {
            // A raw string has no escapes; it closes at `"` plus its `#`s.
            Some(hashes) if closes_raw(chars, at, hashes) => break,
            None if chars[at] == '"' => break,
            None if chars[at] == '\\' => at += 2,
            _ => at += 1,
        }
    }
    let at = at.min(len);
    if at == len {
        return Some((open_end, len, len));
    }
    Some((open_end, at, at + 1 + hashes.unwrap_or(0)))
}

/// Whether the `r` at `start` opens a raw string: it is not glued to a
/// preceding identifier, and a `b` (`br"…"`) or `c` (`cr"…"`, C string) prefix
/// must not be either.
fn raw_prefix_starts_at(chars: &[char], start: usize) -> bool {
    let prefix_start = if start > 0 && matches!(chars[start - 1], 'b' | 'c') {
        start - 1
    } else {
        start
    };
    prefix_start == 0 || !is_ident_char(chars[prefix_start - 1])
}

/// Whether `chars[at..]` is a `"` followed by `hashes` `#`s.
fn closes_raw(chars: &[char], at: usize, hashes: usize) -> bool {
    chars.get(at) == Some(&'"')
        && chars
            .get(at + 1..at + 1 + hashes)
            .is_some_and(|tail| tail.iter().all(|c| *c == '#'))
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Whether `text` contains `name` as a whole identifier (an unraw `name`
/// also matches `r#name`).
fn contains_ident(text: &str, name: &str) -> bool {
    let is_ident = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(name).any(|(at, _)| {
        let before = text[..at].chars().next_back().is_none_or(|c| !is_ident(c));
        let after = text[at + name.len()..]
            .chars()
            .next()
            .is_none_or(|c| !is_ident(c));
        before && after
    })
}

/// Whether `content` contains `fn <name>` (the name as a whole identifier,
/// separated from `fn` by whitespace).  Textual on purpose — a cheap check
/// that never parses; a mention in a comment only keeps an entry alive.  An
/// unraw `name` (cron jobs store `r#match` as `match`) also matches its raw
/// spelling `fn r#match`.
fn declares_fn(content: &str, name: &str) -> bool {
    count_fn_in_text(content, name) > 0
}

/// How many times `content` declares `fn <name>` in its code: a comment or a
/// string literal that spells the declaration is not one (so a doc comment
/// mentioning `fn ide_list` does not count as a second copy of `ide_list`).
fn count_fn_declarations(content: &str, name: &str) -> usize {
    count_fn_in_text(&code_only(content), name)
}

/// `content` as code, in one pass over the whole text (R48-MR2-L1): a `//`
/// line comment is cut off, each `/* .. */` block comment (nested, as rustc
/// reads them) becomes a space, and string / char literal bodies are removed
/// (the quotes stay). Comments and literals are recognised where rustc meets
/// them, so a `//` or a `"` inside a block comment and a `/*` inside a string
/// do not hide the code around them; a string literal may span lines.
fn code_only(content: &str) -> String {
    let chars: Vec<char> = content.chars().collect();
    let mut out = String::with_capacity(content.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
            i = block_comment_end(&chars, i);
            out.push(' ');
        } else if chars[i] == '/' && chars.get(i + 1) == Some(&'/') {
            // The newline ends the comment and stays for the next line.
            i = chars[i..]
                .iter()
                .position(|c| *c == '\n')
                .map_or(chars.len(), |at| i + at);
        } else if let Some(end) = char_literal_end(&chars, i) {
            out.push_str("''");
            i = end;
        } else if let Some((open_end, close_start, end)) = string_literal_span(&chars, i) {
            out.extend(&chars[i..open_end]);
            out.extend(&chars[close_start..end]);
            i = end;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// The index just past the `/* .. */` block comment opening at `start`, nesting
/// counted; the end of the text when it never closes.
fn block_comment_end(chars: &[char], start: usize) -> usize {
    let mut depth = 0usize;
    let mut at = start;
    while at < chars.len() {
        match (chars[at], chars.get(at + 1).copied()) {
            ('/', Some('*')) => {
                depth += 1;
                at += 2;
            }
            ('*', Some('/')) => {
                depth -= 1;
                at += 2;
                if depth == 0 {
                    return at;
                }
            }
            _ => at += 1,
        }
    }
    chars.len()
}

/// How many times `text` spells `fn <name>` as a declaration: the matching
/// of [`declares_fn`] (the name as a whole identifier, an unraw `name` also
/// matching its raw spelling).
fn count_fn_in_text(text: &str, name: &str) -> usize {
    let is_ident = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(name)
        .filter(|&(at, _)| {
            let ends_ident = text[at + name.len()..]
                .chars()
                .next()
                .is_none_or(|c| !is_ident(c));
            let before = &text[..at];
            let before = before.strip_suffix("r#").unwrap_or(before);
            let keyword = before.trim_end();
            ends_ident
                && keyword.len() < before.len()
                && keyword
                    .strip_suffix("fn")
                    .is_some_and(|rest| rest.chars().next_back().is_none_or(|c| !is_ident(c)))
        })
        .count()
}

#[cfg(test)]
mod tests_count;

#[cfg(test)]
mod tests {
    use super::*;

    #[rstest::rstest]
    #[case::plain("pub async fn get_user() {}", "get_user", true)]
    #[case::newline("fn\n  get_user()", "get_user", true)]
    #[case::raw("pub fn r#type() {}", "r#type", true)]
    #[case::unraw_name_of_raw_fn("pub async fn r#match() {}", "match", true)]
    #[case::raw_without_space("pub fnr#match() {}", "match", false)]
    #[case::at_start_of_file("fn a() {}", "a", true)]
    #[case::renamed("pub async fn get_user_v2() {}", "get_user", false)]
    #[case::prefix_ident("pub async fn my_get_user() {}", "get_user", false)]
    #[case::not_a_declaration("let get_user = 1; get_user();", "get_user", false)]
    #[case::fn_suffix_of_ident("pub async fnx get_user() {}", "get_user", false)]
    #[case::no_space("fn(get_user)", "get_user", false)]
    #[case::absent("", "get_user", false)]
    fn declares_fn_matches_whole_declarations(
        #[case] content: &str,
        #[case] name: &str,
        #[case] expected: bool,
    ) {
        assert_eq!(declares_fn(content, name), expected);
    }

    /// A renamed handler's old entry is dropped; entries without a readable
    /// file are kept, and nothing is cloned when nothing is stale.
    #[test]
    fn retain_declared_drops_entries_whose_function_is_gone() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = temp.path().join("users.rs");
        std::fs::write(&file, "pub async fn renamed() {}").unwrap();
        crate::schema_macro::file_cache::bump_epoch();
        let path = file.display().to_string();
        let items = vec![
            entry("old_name", &path, "stale"),
            entry("renamed", &path, "live"),
            entry("anything", "missing/file.rs", "unreadable"),
            TestEntry {
                file_path: None,
                ..entry("pathless", "", "pathless")
            },
        ];
        let kept = retain_declared_if(&items, true);
        assert!(matches!(kept, std::borrow::Cow::Owned(_)));
        let payloads: Vec<_> = kept.iter().map(|item| item.payload).collect();
        assert_eq!(payloads, ["live", "unreadable", "pathless"]);
        let live = retain_declared_if(&items[1..], true);
        assert!(matches!(live, std::borrow::Cow::Borrowed(_)));
        // Outside the IDE (rustc, this test binary) nothing is filtered: a
        // `macro_rules!`-generated function has no literal `fn name`.
        assert!(
            matches!(retain_declared(&items), std::borrow::Cow::Borrowed(all) if all.len() == 4)
        );
    }

    /// An entry a `macro_rules!` expansion may generate is kept even without a
    /// literal `fn <name>` (the IDE filter must not drop it).
    #[test]
    fn retain_declared_keeps_entries_a_macro_may_generate() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = temp.path().join("generated_routes.rs");
        std::fs::write(
            &file,
            "macro_rules! handler { ($n:ident) => { pub async fn $n() {} } }\nhandler!(list);\n",
        )
        .unwrap();
        crate::schema_macro::file_cache::bump_epoch();
        let path = file.display().to_string();
        let items = vec![
            entry("list", &path, "generated"),
            entry("gone", &path, "stale"),
        ];
        let kept = retain_declared_if(&items, true);
        let payloads: Vec<_> = kept.iter().map(|item| item.payload).collect();
        assert_eq!(payloads, ["generated"]);
    }

    #[test]
    fn retain_declared_drops_a_name_only_a_string_or_a_non_invocation_mentions() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = temp.path().join("renamed_routes.rs");
        std::fs::write(
            &file,
            "#[route(get)]\npub async fn list_all() {}\ntracing::info!(\"list_users called\");\ntracing::info!(\"say \\\"list_users\\\"\");\nlet done = list_users != other;\n",
        )
        .unwrap();
        crate::schema_macro::file_cache::bump_epoch();
        let path = file.display().to_string();
        let items = vec![entry("list_users", &path, "stale")];
        assert!(retain_declared_if(&items, true).is_empty());
    }

    /// A char literal `'"'` does not open a string, so the invocation after it
    /// on the same line still names the generated `list`.
    #[test]
    fn retain_declared_sees_an_invocation_after_a_char_literal_quote() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = temp.path().join("generated_routes.rs");
        std::fs::write(&file, "let q = '\"'; gen!(list);\n").unwrap();
        crate::schema_macro::file_cache::bump_epoch();
        let path = file.display().to_string();
        let items = vec![entry("list", &path, "generated")];
        assert_eq!(retain_declared_if(&items, true).len(), 1);
    }

    /// A handler named by a `paste!` / `concat_idents!` fragment has no
    /// literal `fn` text, so the IDE filter keeps its entry (round-39 MR2-L2).
    #[rstest::rstest]
    #[case::paste_fragment("paste::paste! { pub async fn [<get_ $x>]() {} }")]
    #[case::concat_idents("concat_idents!(get_, list)")]
    fn retain_declared_keeps_entries_a_fragment_built_name_may_have(#[case] source: &str) {
        let temp = tempfile::TempDir::new().unwrap();
        let file = temp.path().join("pasted_routes.rs");
        std::fs::write(
            &file,
            format!(
                "{source}
"
            ),
        )
        .unwrap();
        crate::schema_macro::file_cache::bump_epoch();
        let path = file.display().to_string();
        let items = vec![entry("get_list", &path, "pasted")];
        assert_eq!(retain_declared_if(&items, true).len(), 1);
    }

    /// Only the argument group of an `ident!` invocation may generate the
    /// name: a negation, a `!=`, or a call that follows the invocation on the
    /// same line does not.
    #[rstest::rstest]
    #[case::paren_invocation("gen!(list);", true)]
    #[case::bracket_invocation("gen![list];", true)]
    #[case::brace_invocation("gen! { list }", true)]
    #[case::space_before_group("gen! (list);", true)]
    #[case::nested_group("gen!(a(list));", true)]
    #[case::group_running_past_the_line("gen!(list,", true)]
    #[case::negated_group("if !(list()) {}", false)]
    #[case::call_after_invocation("log!(x); list();", false)]
    #[case::not_equal("let d = list != (other);", false)]
    #[case::bang_after_space("if ! (list()) {}", false)]
    #[case::group_over_several_lines("gen!(\n    list,\n);", true)]
    #[case::call_after_multi_line_group("gen!(\n    x,\n); list();", false)]
    #[case::keyword_if_no_space("if!(list());", false)]
    #[case::keyword_while("while!(list());", false)]
    #[case::keyword_match("match!(list);", false)]
    #[case::keyword_return("return!(list);", false)]
    #[case::keyword_in("in!(list);", false)]
    #[case::name_ending_in_keyword("gen_if!(list);", true)]
    // A char literal's bracket and a `//` comment's bracket do not end the
    // group (round-40 MR2-L1): the list still lies inside the invocation.
    #[case::char_paren_before_list("gen!(')', list);", true)]
    #[case::char_paren_then_call("log!('('); list();", false)]
    #[case::line_comment_before_list("gen!( // )\n list);", true)]
    #[case::line_comment_after_group("gen!(x); // list", false)]
    fn may_come_from_macro_names_only_invocation_arguments(
        #[case] line: &str,
        #[case] expected: bool,
    ) {
        assert_eq!(may_come_from_macro(line, "list"), expected);
    }

    #[rstest::rstest]
    #[case::plain_string(r#"say("list")"#, r#"say("")"#)]
    #[case::escaped_quote(r#"say("a\"b") x"#, r#"say("") x"#)]
    #[case::char_quote(r#"let q = '"'; gen!(list);"#, r"let q = ''; gen!(list);")]
    #[case::escaped_char(r"let q = '\''; x", r"let q = ''; x")]
    #[case::unicode_char(r"let c = '\u{1F600}'; x", r"let c = ''; x")]
    #[case::char_paren(r"gen!(')', list);", r"gen!('', list);")]
    #[case::line_comment(r"gen!(list); // ) x", r"gen!(list); ")]
    #[case::line_comment_at_start(r#"// say("list")"#, "")]
    #[case::slashes_in_string(r#"say("//") x"#, r#"say("") x"#)]
    #[case::char_escape_at_end(r"let c = '\", r"let c = '\")]
    #[case::lifetime(r"fn f<'a>(x: &'a str) {}", r"fn f<'a>(x: &'a str) {}")]
    #[case::raw_string_backslash(r#"let p = r"C:\"; x"#, r#"let p = r""; x"#)]
    #[case::byte_raw_string_backslash(
        r#"let p = br"C:\"; gen!(list);"#,
        r#"let p = br""; gen!(list);"#
    )]
    #[case::byte_raw_string_hashes(r##"br#"a"b"# x"##, "br#\"\"# x")]
    #[case::ident_ending_in_b_is_not_a_prefix(r#"nb"x" y"#, r#"nb"" y"#)]
    #[case::raw_string_hashes(r##"r#"a "q" b"# x"##, "r#\"\"# x")]
    #[case::raw_ident(r"let r#type = 1;", r"let r#type = 1;")]
    #[case::r_inside_word(r"for x in y {}", r"for x in y {}")]
    #[case::unterminated(r#"say("list"#, r#"say(""#)]
    fn strip_string_literals_keeps_code_and_quotes(#[case] line: &str, #[case] expected: &str) {
        assert_eq!(strip_string_literals(line), expected);
    }

    #[rstest::rstest]
    #[case::server(Some("rust-analyzer-proc-macro-srv"), true)]
    #[case::exe(Some("rust-analyzer.exe"), true)]
    #[case::rustc(Some("rustc"), false)]
    #[case::unknown(None, false)]
    fn is_rust_analyzer_matches_the_server_exe(#[case] exe: Option<&str>, #[case] expected: bool) {
        assert_eq!(is_rust_analyzer(exe.map(std::path::Path::new)), expected);
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct TestEntry {
        fn_name: String,
        file_path: Option<String>,
        payload: &'static str,
        scope: Option<&'static str>,
    }

    impl SourceIdentified for TestEntry {
        fn fn_name(&self) -> &str {
            &self.fn_name
        }
        fn file_path(&self) -> Option<&str> {
            self.file_path.as_deref()
        }
        fn scope(&self) -> Option<&str> {
            self.scope
        }
    }

    static TEST_STORAGE: CrateStorage<TestEntry> = LazyLock::new(|| Mutex::new(HashMap::new()));

    fn entry(fn_name: &str, file_path: &str, payload: &'static str) -> TestEntry {
        TestEntry {
            fn_name: fn_name.to_string(),
            file_path: Some(file_path.to_string()),
            payload,
            scope: None,
        }
    }

    fn scoped(scope: Option<&'static str>, payload: &'static str) -> TestEntry {
        TestEntry {
            scope,
            ..entry("__scoped", "C:/vespera/jobs.rs", payload)
        }
    }

    /// Known scopes must match. An unknown scope never replaces a known one (it
    /// is a different function of that name, kept beside it), but two unknown
    /// scopes of one item do replace each other.
    #[test]
    fn register_keys_by_scope_when_both_know_it() {
        register(&TEST_STORAGE, scoped(Some("a"), "a1"));
        register(&TEST_STORAGE, scoped(Some("b"), "b1"));
        assert_eq!(payloads_for("__scoped"), vec!["a1", "b1"]);
        register(&TEST_STORAGE, scoped(Some("b"), "b2"));
        assert_eq!(payloads_for("__scoped"), vec!["a1", "b2"]);
        register(&TEST_STORAGE, scoped(None, "unknown"));
        assert_eq!(payloads_for("__scoped"), vec!["a1", "b2", "unknown"]);
        register(&TEST_STORAGE, scoped(None, "unknown-again"));
        assert_eq!(payloads_for("__scoped"), vec!["a1", "b2", "unknown-again"]);
    }

    fn payloads_for(fn_name: &str) -> Vec<&'static str> {
        current_crate_items(&TEST_STORAGE)
            .iter()
            .filter(|found| found.fn_name == fn_name)
            .map(|found| found.payload)
            .collect()
    }

    #[test]
    fn register_replaces_same_fn_with_separator_equivalent_path() {
        // `\` vs `/` must compare equal, so the second registration REPLACES.
        register(
            &TEST_STORAGE,
            entry("__replace_me", r"C:\vespera\routes\a.rs", "before"),
        );
        register(
            &TEST_STORAGE,
            entry("__replace_me", "C:/vespera/routes/a.rs", "after"),
        );

        assert_eq!(payloads_for("__replace_me"), vec!["after"]);
    }

    #[test]
    fn register_pushes_different_fn_name_at_same_path() {
        register(
            &TEST_STORAGE,
            entry("__push_first", "C:/vespera/routes/b.rs", "first"),
        );
        register(
            &TEST_STORAGE,
            entry("__push_second", "C:/vespera/routes/b.rs", "second"),
        );

        assert_eq!(payloads_for("__push_first"), vec!["first"]);
        assert_eq!(payloads_for("__push_second"), vec!["second"]);
    }

    fn located(
        fn_name: &str,
        file_path: &str,
        scope: Option<&'static str>,
        payload: &'static str,
    ) -> TestEntry {
        TestEntry {
            scope,
            ..entry(fn_name, file_path, payload)
        }
    }

    /// `src/<name>.rs` holding `text`, with the file cache refreshed.
    fn write_source(name: &str, text: &str) -> (tempfile::TempDir, String) {
        let temp = tempfile::TempDir::new().unwrap();
        let file = temp.path().join(name);
        std::fs::write(&file, text).unwrap();
        crate::schema_macro::file_cache::bump_epoch();
        let path = file.display().to_string();
        (temp, path)
    }

    /// Edit without save: the IDE expands the buffer's `ide_list` with an
    /// unknown scope, then the saved file registers it with a known scope.
    /// The stale twin is gone, and so is a later unknown re-expansion.
    #[test]
    fn ide_stale_unknown_scope_entry_does_not_twin_the_saved_one() {
        let (_temp, path) = write_source("ide_once.rs", "pub async fn ide_list() {}");
        let _ide = test_ide::force();
        register(
            &TEST_STORAGE,
            located("ide_list", &path, None, "stale-buffer"),
        );
        register(&TEST_STORAGE, located("ide_list", &path, Some(""), "saved"));
        assert_eq!(payloads_for("ide_list"), vec!["saved"]);
        register(&TEST_STORAGE, located("ide_list", &path, None, "again"));
        assert_eq!(payloads_for("ide_list"), vec!["saved"]);
    }

    /// When the file declares the name twice, an unknown scope may be the
    /// other declaration: both entries stay (IDE).
    #[test]
    fn ide_unknown_scope_entry_is_kept_when_the_name_is_declared_twice() {
        let (_temp, path) = write_source(
            "ide_twice.rs",
            "pub fn twice_list() {}\nmod inner { pub fn twice_list() {} }",
        );
        let _ide = test_ide::force();
        register(&TEST_STORAGE, located("twice_list", &path, None, "unknown"));
        register(
            &TEST_STORAGE,
            located("twice_list", &path, Some(""), "known"),
        );
        assert_eq!(payloads_for("twice_list"), vec!["unknown", "known"]);
    }

    /// Outside the IDE (rustc) the unknown-scope entry is never dropped.
    #[test]
    fn rustc_keeps_unknown_scope_entry_beside_the_known_one() {
        let (_temp, path) = write_source("rustc_once.rs", "pub fn rustc_list() {}");
        register(&TEST_STORAGE, located("rustc_list", &path, None, "unknown"));
        register(
            &TEST_STORAGE,
            located("rustc_list", &path, Some(""), "known"),
        );
        assert_eq!(payloads_for("rustc_list"), vec!["unknown", "known"]);
    }

    /// A handler moved from inline module `a` to `b` in the IDE buffer: the
    /// entry of the module it left is a stale view once the file declares the
    /// name once, in `b`; the entry of `b` stays (round-37 MR2-L3).
    #[test]
    fn ide_entry_of_the_module_a_handler_left_is_dropped() {
        let (_temp, path) = write_source("ide_moved.rs", "mod b { pub async fn moved_list() {} }");
        let _ide = test_ide::force();
        register(
            &TEST_STORAGE,
            located("moved_list", &path, Some("a"), "old"),
        );
        register(
            &TEST_STORAGE,
            located("moved_list", &path, Some("b"), "new"),
        );
        let items = current_crate_items(&TEST_STORAGE);
        let kept: Vec<&str> = retain_declared(items.as_slice())
            .iter()
            .filter(|found| found.fn_name == "moved_list")
            .map(|found| found.payload)
            .collect();
        assert_eq!(kept, vec!["new"]);
    }

    /// The same name declared in two modules is not a move: both known scopes
    /// stay, and so does a top-level entry of a top-level declaration.
    #[test]
    fn ide_known_scopes_stay_when_the_name_is_declared_twice() {
        let (_temp, path) = write_source(
            "ide_moved_twice.rs",
            "mod b { pub async fn twice_moved() {} }\nmod c { pub async fn twice_moved() {} }\npub async fn top_once() {}",
        );
        let _ide = test_ide::force();
        register(
            &TEST_STORAGE,
            located("twice_moved", &path, Some("a"), "old"),
        );
        register(
            &TEST_STORAGE,
            located("twice_moved", &path, Some("b"), "new"),
        );
        register(&TEST_STORAGE, located("top_once", &path, Some(""), "top"));
        let items = current_crate_items(&TEST_STORAGE);
        let kept = retain_declared(items.as_slice());
        let payloads = |name: &str| -> Vec<&str> {
            kept.iter()
                .filter(|found| found.fn_name == name)
                .map(|found| found.payload)
                .collect()
        };
        assert_eq!(payloads("twice_moved"), vec!["old", "new"]);
        assert_eq!(payloads("top_once"), vec!["top"]);
    }

    /// A name the file declares once, but not as a module-level function, or
    /// a text that does not parse, names no module: the known-scope entry is
    /// kept (round-37 MR2-L3).
    #[rstest::rstest]
    #[case::nested_in_a_body("fn host() { pub async fn nested_moved() {} }")]
    #[case::unparsable("pub async fn broken_moved( {")]
    fn ide_entry_is_kept_when_the_declaring_module_is_unknown(#[case] text: &str) {
        let name = if text.contains("nested_moved") {
            "nested_moved"
        } else {
            "broken_moved"
        };
        let (_temp, path) = write_source(&format!("{name}.rs"), text);
        let _ide = test_ide::force();
        register(&TEST_STORAGE, located(name, &path, Some("a"), "known"));
        let items = current_crate_items(&TEST_STORAGE);
        let kept = retain_declared(items.as_slice());
        assert!(kept.iter().any(|found| found.fn_name == name), "{name}");
    }

    #[test]
    fn current_crate_items_is_empty_for_unused_storage() {
        static EMPTY_STORAGE: CrateStorage<TestEntry> =
            LazyLock::new(|| Mutex::new(HashMap::new()));
        assert!(current_crate_items(&EMPTY_STORAGE).is_empty());
    }
}
