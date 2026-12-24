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

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use syn::ext::IdentExt;

/// Type of a per-crate metadata storage static.
///
/// Keyed by [`crate::schema_impl::current_crate_key`].
pub type CrateStorage<T> = LazyLock<Mutex<HashMap<String, Bucket<T>>>>;

/// The entries of one crate.
pub struct Bucket<T> {
    /// In registration order; an [`Arc`] so [`current_crate_items`] hands out a
    /// snapshot without deep-cloning every stored entry.
    items: Arc<Vec<T>>,
    /// The [`source_key`] of every entry: most registrations are of a function
    /// that has none yet, and looking through all entries to learn that took a
    /// third of a `#[route]` in a crate of 500.
    sources: HashSet<String>,
}

// Not derived: `T` needs no default.
impl<T> Default for Bucket<T> {
    fn default() -> Self {
        Self {
            items: Arc::default(),
            sources: HashSet::new(),
        }
    }
}

/// One text for the entries [`same_fn_and_file`] holds for.
fn source_key<T: SourceIdentified>(info: &T) -> String {
    let (name, file) = (info.fn_name(), info.file_path().unwrap_or_default());
    let mut key = String::with_capacity(name.len() + 1 + file.len());
    key.push_str(name);
    key.push('\0');
    if file.contains('\\') {
        key.push_str(&file.replace('\\', "/"));
    } else {
        key.push_str(file);
    }
    key
}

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
    /// The number of the macro call that writes the item, while nothing tells where
    /// that is (`crate_layout::Told`): the item of another call is another one.
    fn macro_call(&self) -> Option<u32> {
        None
    }
}

/// Whether two entries came from the same function in the same file,
/// treating `\` and `/` as equivalent separators (scope not compared).
fn same_fn_and_file<T: SourceIdentified>(left: &T, right: &T) -> bool {
    left.fn_name() == right.fn_name()
        && crate::file_utils::paths_equal_normalized(left.file_path(), right.file_path())
}

/// Whether two entries came from the same function in the same file (and the
/// same scope inside it). Two unknown scopes match only inside the IDE: there
/// a stale re-expansion of the buffer is the same function, while under rustc
/// two unknown scopes are two `macro_rules!`-generated functions of one name
/// in sibling modules (R51-MR2-L1), which both stay.
fn same_source<T: SourceIdentified>(left: &T, right: &T) -> bool {
    left.macro_call() == right.macro_call()
        && same_fn_and_file(left, right)
        && match (left.scope(), right.scope()) {
            (Some(left), Some(right)) => left == right,
            (None, None) => in_long_lived_server(),
            _ => false,
        }
}

/// Whether the saved on-disk text of `info`'s file (read through the
/// fingerprint-validated `file_cache`) declares `info`'s function exactly
/// once.
fn single_declaration<T: SourceIdentified>(info: &T) -> bool {
    info.file_path().is_some_and(|file| {
        crate::schema_macro::file_cache::get_file_content(std::path::Path::new(file))
            .is_some_and(|content| count_free_fn_declarations(&content, info.fn_name()) == 1)
    })
}

/// Replace-insert one metadata entry in the current crate's bucket.
///
/// A re-expansion of the same source item (same function name, same normalized
/// file path, and the same scope: two known scopes must be equal, a known and
/// an unknown scope do not match, and two unknown ones match only inside the
/// IDE, see [`same_source`]) overwrites the previous entry; anything else is
/// appended. Under rustc two unknown-scope entries of one name and file are
/// two macro-generated functions in sibling modules and both stay, so the
/// cron scan reports them as ambiguous rather than dropping one.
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
    let Bucket { items, sources } = guard
        .entry(crate::schema_impl::current_crate_key())
        .or_default();
    let bucket = Arc::make_mut(items);
    if sources.insert(source_key(&info)) {
        bucket.push(info);
        return;
    }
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
    // Only the long-lived server keeps entries of edited-away text: rustc looks
    // at no entry a second time.
    if in_long_lived_server() && bucket.iter().any(rival) && single_declaration(&info) {
        if info.scope().is_none() {
            return;
        }
        bucket
            .retain(|existing| !(existing.scope().is_none() && same_fn_and_file(existing, &info)));
    }
    bucket.push(info);
}

/// Of the entries macro calls wrote that nothing told the place of, the last one of a
/// function, file and known scope: what [`register`] keeps of any other.
pub fn merge_unplaced<T: SourceIdentified>(items: &mut Vec<T>) {
    let mut index = 0;
    while let Some(item) = items.get(index) {
        let again = |later: &T| {
            later.macro_call().is_some()
                && item
                    .scope()
                    .is_some_and(|scope| later.scope() == Some(scope))
                && same_fn_and_file(item, later)
        };
        if item.macro_call().is_some() && items[index + 1..].iter().any(again) {
            items.remove(index);
        } else {
            index += 1;
        }
    }
}

/// Snapshot of the current crate's bucket — a cheap `Arc` clone, so consumers
/// never deep-clone every stored entry.
#[must_use]
pub fn current_crate_items<T>(storage: &CrateStorage<T>) -> Arc<Vec<T>> {
    storage
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&crate::schema_impl::current_crate_key())
        .map(|bucket| Arc::clone(&bucket.items))
        .unwrap_or_default()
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
    count_free_fn_declarations(content, name) == 1
        && declaring_module(content, name).is_some_and(|module| module != scope)
        && !invoked_in_module(content, name, scope)
}

/// Whether the inline module at `scope` (`a::b`, `""` at the top level)
/// invokes a macro at its own level whose arguments name `name`: such a
/// macro (`mod b { job!(sweep); }`) generates `b::sweep`, so an entry of
/// `b` is not a stale view even when the one textual `fn sweep` sits in
/// another module (R58-MR2-2). A `macro_rules!` definition there mentions
/// names without invoking them, so it does not count (R98-MR2-L1).
fn invoked_in_module(content: &str, name: &str, scope: &str) -> bool {
    parse_counted(content).is_ok_and(|file| {
        let mut items: &[syn::Item] = &file.items;
        for segment in scope.split("::").filter(|segment| !segment.is_empty()) {
            items = inline_module_items(items, segment);
        }
        items.iter().any(|item| match item {
            // A `macro_rules!` body counts only when it invokes a macro naming
            // `name` (`mk!` expanding to `job!(sweep)`); a body that merely
            // defines is not an invocation (R99-S-3).
            syn::Item::Macro(made) if made.mac.path.is_ident("macro_rules") => {
                may_come_from_macro(&made.mac.tokens.to_string(), name)
            }
            syn::Item::Macro(made) => contains_ident(&made.mac.tokens.to_string(), name),
            _ => false,
        })
    })
}

/// The items of the inline module `segment` among `items` (none when it is
/// not an inline module there).
fn inline_module_items<'a>(items: &'a [syn::Item], segment: &str) -> &'a [syn::Item] {
    items
        .iter()
        .find_map(|item| match item {
            syn::Item::Mod(syn::ItemMod {
                ident,
                content: Some((_, inner)),
                ..
            }) if ident.unraw() == segment => Some(inner.as_slice()),
            _ => None,
        })
        .unwrap_or(&[])
}

/// The inline-module path (`a::b`, `""` at the top level) of the one
/// module-level `fn name` of `content`; `None` when there is not exactly one
/// or the text does not parse.
fn declaring_module(content: &str, name: &str) -> Option<String> {
    let file = parse_counted(content).ok()?;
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
            // A stored name keeps its `r#` (`route_impl` stores `to_string()`),
            // while the AST ident is unraw: compare both without the prefix.
            syn::Item::Fn(function)
                if function.sig.ident.unraw() == name.strip_prefix("r#").unwrap_or(name) =>
            {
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
    // The whole text as code (R70-MR2-L1: block comments too, as rustc reads
    // them): an invocation's argument group may run over several lines
    // (`gen!(` / `list,` / `);`), and a `/* gen!(list); */` is no invocation.
    let code = code_only(content);
    code.match_indices('!').any(|(bang, _)| {
        // `ident!(`: the `!` follows a name, so `if !(x)` and `a != (b)`
        // are not invocations, and neither is a keyword's `if!(x)`.
        // Whitespace may sit between the name and the `!` (`gen ! (list);`).
        let before = code[..bang].trim_end();
        let word = &before[before.trim_end_matches(is_ident_char).len()..];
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
/// text, newlines included (rustc reads it the same way and rejects the file;
/// nothing after its opening quote is kept).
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

/// `syn::parse_file`, counted in the profile report.
fn parse_counted(content: &str) -> syn::Result<syn::File> {
    use crate::schema_macro::file_cache::profile;
    profile::bump(profile::Counter::StorageParse);
    syn::parse_file(content)
}

/// How many free `fn <name>` declarations `content` holds (R63-MR2-L1): its
/// module-level fn items, inline modules included, plus the `fn <name>` text
/// of a `macro_rules!` body, which may expand to a second declaration. An
/// impl method, a trait item or a nested fn of the same name is not one of
/// them. Textual ([`count_fn_declarations`]) when the text does not parse.
fn count_free_fn_declarations(content: &str, name: &str) -> usize {
    let Ok(file) = parse_counted(content) else {
        return count_fn_declarations(content, name);
    };
    let mut found = Vec::new();
    collect_fn_modules(&file.items, "", name, &mut found);
    found.len() + macro_rules_mentions(&file.items, name)
}

/// The `fn <name>` declarations in the `macro_rules!` bodies among `items`
/// (inline modules included).
fn macro_rules_mentions(items: &[syn::Item], name: &str) -> usize {
    items
        .iter()
        .map(|item| match item {
            syn::Item::Macro(made) if made.mac.path.is_ident("macro_rules") => {
                count_fn_declarations(&made.mac.tokens.to_string(), name)
            }
            syn::Item::Mod(syn::ItemMod {
                content: Some((_, inner)),
                ..
            }) => macro_rules_mentions(inner, name),
            _ => 0,
        })
        .sum()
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
mod tests;
#[cfg(test)]
mod tests_count;
