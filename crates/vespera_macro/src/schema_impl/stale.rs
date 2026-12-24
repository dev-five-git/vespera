//! Stored `#[derive(Schema)]` entries whose item has left its file.
//!
//! A long-lived proc-macro server (rust-analyzer) keeps
//! [`super::SCHEMA_STORAGE`] across edits: after a struct is renamed, moved
//! to another file or its file deleted, the old entry stays registered and
//! the next item of that name was rejected with a false duplicate-name error
//! until the server restarted. A clean build never sees such an entry.
//!
//! Each registration remembers its file's fingerprint; a conflicting stored
//! entry is stale when that file has changed since AND no longer holds an
//! item of that name (or is gone). A file that no longer parses mid-edit is
//! not "gone": it may still hold the item, so it keeps the strict error and
//! the variant. An unchanged file — every file of a
//! `cargo build` — keeps the strict duplicate-name error.
//!
//! Staleness is judged in two scopes. A duplicate-name check ([`left_its_file`])
//! asks the whole file: a name still declared anywhere in it is a duplicate
//! (SM0-L1), so an item moved out of its module beside a same-named twin is
//! not "left". A variant ([`left_its_module`], R34-SM-L1) asks its own inline
//! module only: a same-named item of a sibling `mod` does not keep a deleted
//! item alive.
//!
//! A `schema_type!`-generated DTO has no textual declaration. It has left its
//! file only when the invocation naming it at its recorded position is gone
//! (SM0-L2), and its records are pruned by the same test.

use std::{
    collections::HashMap,
    path::Path,
    sync::{LazyLock, Mutex},
};

use crate::metadata::StructMetadata;
use crate::parser::strip_raw_prefix_owned;
use crate::schema_macro::cfg_eval::{compiled_out, expr_compiled_out};
use crate::schema_macro::file_cache::{
    FileFingerprint, get_file_content, get_file_fingerprint, with_fallback_parse,
};

/// What a registration recorded about its item's file.
pub(super) struct Recorded {
    /// The inline modules the item sat in at registration, outermost first.
    chain: Vec<String>,
    /// The file's fingerprint at registration.
    fingerprint: Option<FileFingerprint>,
    /// No textual declaration at registration: a `schema_type!`-generated DTO.
    generated: bool,
}

/// Where a stored item must still be declared to count as present.
#[derive(Clone, Copy)]
enum Scope {
    /// Anywhere in the file (the duplicate-name check).
    File,
    /// In its own inline module (a variant).
    Module,
}

/// Registration identity (`file::Ident@line:column`) → what it recorded.
///
/// Keyed by the full identity, so two same-named items of one file never share
/// a record: a `struct User` in each of two fn bodies (SM0-L2), or two sibling
/// modules (R34-SM-L1), keep their own. An item moved under the same identity
/// into another module replaces its record instead of leaving a second one
/// (SM0-L1). A moved item's record at its old position within its module is
/// dropped by [`record`] (R27-SM0-L3); a record in another module stays for
/// its variant (R55-SM0-1), so the map is bounded by the items the session has
/// seen plus its cross-module moves, not by the edits it has made.
pub(super) static FINGERPRINTS: LazyLock<Mutex<HashMap<String, Recorded>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// `(file, ident)` of a `file::Ident@line:column` identity.
fn file_and_ident(identity: &str) -> Option<(&str, &str)> {
    let base = identity.rsplit_once('@').map_or(identity, |(base, _)| base);
    base.rsplit_once("::")
}

/// The line of a `file::Ident@line:column` identity (`0` when unreadable).
fn line_of(identity: &str) -> usize {
    identity
        .rsplit_once('@')
        .and_then(|(_, position)| position.split(':').next()?.parse().ok())
        .unwrap_or_default()
}

/// The inline `mod` chain around `line` in `file`, outermost first: empty at
/// the file's top level, or when the file cannot be parsed. The file is parsed
/// under the fallback (R35-SM-M1): inside rustc the compiler's spans would
/// place every brace on the call-site line, so the chain would be wrong.
/// Served by the module scope's per-content line index (SM0-L1): the file is
/// parsed once per content, not once per `#[derive(Schema)]`.
fn module_chain(file: &Path, line: usize) -> Vec<String> {
    crate::schema_macro::module_scope::inline_chain_at(file, line)
}

/// The items of the inline module `name` among `items`. A `#[cfg]`-disabled twin of it is
/// skipped (R25-SM0-M1); two active ones are no one module (R27-SM0-L1).
fn inline_items<'i>(items: &'i [syn::Item], name: &str) -> Option<&'i [syn::Item]> {
    let mut active = items.iter().filter_map(|item| match item {
        syn::Item::Mod(module)
            if strip_raw_prefix_owned(module.ident.to_string()) == name
                && !compiled_out(&module.attrs) =>
        {
            Some(module)
        }
        _ => None,
    });
    let module = active.next().filter(|_| active.next().is_none())?;
    module.content.as_ref().map(|(_, items)| items.as_slice())
}

/// The items the inline module `chain` declares directly (child inline modules
/// are other modules and are left out); empty when `chain` is not in `items`.
fn module_own_items(items: &[syn::Item], chain: &[String]) -> Vec<syn::Item> {
    let mut chain = chain.iter();
    let module = chain.try_fold(items, |items, name| inline_items(items, name));
    let own = module.into_iter().flatten();
    own.filter(|item| !matches!(item, syn::Item::Mod(_)))
        .cloned()
        .collect()
}

/// How many `ident` items `items` declares directly in the inline module
/// `chain`. Child inline modules are other modules and do not count, so a
/// same-named item of a sibling module never keeps this one alive.
fn declared_in_module(items: &[syn::Item], chain: &[String], ident: &str) -> usize {
    module_own_items(items, chain)
        .iter()
        .map(|item| super::count_items_named(std::slice::from_ref(item), ident))
        .sum()
}

/// The lines of `ident` tokens in a `schema_type!` invocation's tokens (groups
/// included): the position the generated DTO's identity records.
fn ident_lines(tokens: proc_macro2::TokenStream, ident: &str, lines: &mut Vec<usize>) {
    for tree in tokens {
        match tree {
            proc_macro2::TokenTree::Ident(token) if token == ident => {
                lines.push(token.span().start().line);
            }
            proc_macro2::TokenTree::Group(group) => ident_lines(group.stream(), ident, lines),
            _ => {}
        }
    }
}

/// The lines where a `schema_type!` invocation of `items` names `ident`.
// One override per item / statement / expression kind that can hold an
// invocation (R91-SMB0-L1 adds the arm and field values), so the body runs
// past the line cap; the same shape as `count_named_with`.
#[allow(clippy::too_many_lines)]
fn schema_type_lines(items: &[syn::Item], ident: &str) -> Vec<usize> {
    struct Invocations<'a> {
        ident: &'a str,
        lines: Vec<usize>,
    }
    impl<'ast> syn::visit::Visit<'ast> for Invocations<'_> {
        fn visit_macro(&mut self, mac: &'ast syn::Macro) {
            if mac
                .path
                .segments
                .last()
                .is_some_and(|segment| segment.ident == "schema_type")
            {
                ident_lines(mac.tokens.clone(), self.ident, &mut self.lines);
            }
            syn::visit::visit_macro(self, mac);
        }
        // A `#[cfg]` that is false on an item (or on the fn / impl / trait /
        // const / static holding it) hides every invocation inside it, as
        // `count_named_with` does: a disabled `schema_type!` names no DTO
        // (R58-SMB0-L1).
        fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_item_mod(self, item);
            }
        }
        fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_item_fn(self, item);
            }
        }
        fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_item_impl(self, item);
            }
        }
        fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_item_trait(self, item);
            }
        }
        fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_item_const(self, item);
            }
        }
        fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_item_static(self, item);
            }
        }
        fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_item_macro(self, item);
            }
        }
        fn visit_stmt_macro(&mut self, stmt: &'ast syn::StmtMacro) {
            if !compiled_out(&stmt.attrs) {
                syn::visit::visit_stmt_macro(self, stmt);
            }
        }
        // A non-macro expression statement (`#[cfg(any())] { schema_type!(..); }`,
        // an `if` / `match` / loop) holds its `#[cfg]` on the expression, so a
        // false one hides the invocations inside it (R80-SMB0-L1).
        fn visit_expr(&mut self, expr: &'ast syn::Expr) {
            if !expr_compiled_out(expr) {
                syn::visit::visit_expr(self, expr);
            }
        }
        // A `let` statement's initialiser can hold an invocation (`let _ =
        // schema_type!(..);`), so a false `#[cfg]` on the `let` hides it too
        // (R79-SMI-L1).
        fn visit_local(&mut self, local: &'ast syn::Local) {
            if !compiled_out(&local.attrs) {
                syn::visit::visit_local(self, local);
            }
        }
        // A `match` arm / struct-literal field holds its `#[cfg]` itself, so a
        // false one hides the invocations in its body (R91-SMB0-L1).
        fn visit_arm(&mut self, arm: &'ast syn::Arm) {
            if !compiled_out(&arm.attrs) {
                syn::visit::visit_arm(self, arm);
            }
        }
        fn visit_field_value(&mut self, field: &'ast syn::FieldValue) {
            if !compiled_out(&field.attrs) {
                syn::visit::visit_field_value(self, field);
            }
        }
        fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_impl_item_fn(self, item);
            }
        }
        fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_trait_item_fn(self, item);
            }
        }
        fn visit_impl_item_const(&mut self, item: &'ast syn::ImplItemConst) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_impl_item_const(self, item);
            }
        }
        fn visit_trait_item_const(&mut self, item: &'ast syn::TraitItemConst) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_trait_item_const(self, item);
            }
        }
    }
    let mut found = Invocations {
        ident,
        lines: Vec::new(),
    };
    for item in items {
        syn::visit::Visit::visit_item(&mut found, item);
    }
    found.lines
}

/// The lines of the `schema_type!` invocations that name `ident` in the scope
/// of `items`: the whole file, or only the inline module `chain` (R41-SM0-L1:
/// a same-named invocation of a sibling module on the same line is not it).
fn invoked_lines(items: &[syn::Item], chain: &[String], ident: &str, scope: Scope) -> Vec<usize> {
    match scope {
        Scope::File => schema_type_lines(items, ident),
        Scope::Module => schema_type_lines(&module_own_items(items, chain), ident),
    }
}

/// [`invoked_lines`] of the file at `path`; `None` when it is unreadable or
/// does not parse (then nothing is pruned).
fn schema_type_lines_of(path: &Path, ident: &str, chain: &[String]) -> Option<Vec<usize>> {
    let content = get_file_content(path)?;
    with_fallback_parse(&content, |parsed| {
        invoked_lines(&parsed.items, chain, ident, Scope::Module)
    })
}

/// Whether `ident` is still declared in the given scope of `items`, or a
/// `schema_type!` invocation names it at `line`.
fn still_declared(
    items: &[syn::Item],
    chain: &[String],
    ident: &str,
    line: usize,
    generated: bool,
    scope: Scope,
) -> bool {
    let textual = match scope {
        Scope::File => super::count_items_named(items, ident),
        Scope::Module => declared_in_module(items, chain, ident),
    };
    if textual > 0 {
        return true;
    }
    // Only a generated DTO has no textual declaration to check: a derived item
    // that left its position is not kept by a `schema_type!` naming it there
    // (SM0-L1, round 40). A derive a user macro produced is still declared
    // while that macro names it (R48-SM0-L1).
    if generated {
        invoked_lines(items, chain, ident, scope).contains(&line)
    } else {
        macro_may_declare(items, chain, ident, scope)
    }
}

/// Whether a macro of `scope` (a `macro_rules!` body, an item-position or a
/// statement-position invocation, never a `schema_type!`) declares `ident`:
/// the macro is what still declares a `#[derive(Schema)]` it produces, which
/// has no textual declaration (R48-SM0-L1). A macro that only names the type
/// (`impl_json!(User);`) declares nothing (R49-SM0-L1). The count is the one
/// `count_named` makes, so a fn-body statement macro declares too (R51-SM0-L1).
fn macro_may_declare(items: &[syn::Item], chain: &[String], ident: &str, scope: Scope) -> bool {
    let scoped = match scope {
        Scope::File => items.to_vec(),
        Scope::Module => module_own_items(items, chain),
    };
    // The generators of the whole file, not of the module: a top-level
    // `macro_rules!` is visible inside `mod first`, which invokes it (R52-SM0-L1).
    super::count_named_with(&scoped, ident, &super::generator_names(items)).1 > 0
}

/// Remember the current fingerprint of `identity`'s file and item module.
///
/// A record of the same name in the same module on another line is a moved
/// item's old position (R27-SM0-L3): dropped, but only while the file still
/// declares that name in that module (an item whose file lost it keeps its
/// record, so [`left_its_file`] can still tell it left). A generated DTO has
/// no declaration to check, so its older generated records are dropped only
/// once the invocation that named them at that position is gone (SM0-L2); a
/// deleted derive keeps its record, since it was never generated.
///
/// A record of the same name in ANOTHER inline module is kept, whatever that
/// module declares now (R55-SM0-1): it is the variant of that module, and
/// [`left_its_module`] needs the record to tell the variant left (a moved item
/// with a same-named twin, a `schema_type!` removed while a sibling derives
/// the name). Such records are not pruned, so each cross-module move adds one.
///
/// Nothing is recorded while the sources cannot change for the rest of the
/// process (`file_cache::sources_stable`, a compiler run): [`left`] compares a
/// record's fingerprint with the file's current one, which is then fetched
/// once per process, so the two never differ and [`left`] answers `false`
/// with or without a record.
pub(super) fn record(identity: Option<&str>) {
    if crate::schema_macro::file_cache::sources_stable() {
        return;
    }
    let Some(identity) = identity else {
        return;
    };
    let Some((file, ident)) = file_and_ident(identity) else {
        return;
    };
    let path = Path::new(file);
    let line = line_of(identity);
    let chain = module_chain(path, line);
    let mut records = FINGERPRINTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let lines = crate::schema_macro::module_scope::item_lines_in_chain(path, ident, &chain)
        .filter(|lines| !lines.is_empty());
    // Generated only when a `schema_type!` naming it sits on its line: a derive
    // that a user macro produced has no textual declaration either, but no
    // invocation vouches for its position (R48-SM0-L1).
    let invoked = lines
        .is_none()
        .then(|| schema_type_lines_of(path, ident, &chain))
        .flatten();
    let generated = invoked
        .as_ref()
        .is_some_and(|invoked| invoked.contains(&line));
    match lines {
        // Another module's record of the name is kept whatever the file says
        // now: the variant it belongs to asks [`left_its_module`] whether its
        // item left that module, and that answer needs the record (R55-SM0-1).
        Some(lines) => records.retain(|old, recorded| {
            file_and_ident(old) != Some((file, ident))
                || recorded.chain != chain
                || lines.contains(&line_of(old))
        }),
        None => {
            if let Some(invoked) = invoked {
                records.retain(|old, recorded| {
                    file_and_ident(old) != Some((file, ident))
                        || !recorded.generated
                        || recorded.chain != chain
                        || invoked.contains(&line_of(old))
                });
            }
        }
    }
    records.insert(
        identity.to_string(),
        Recorded {
            chain,
            fingerprint: get_file_fingerprint(path),
            generated,
        },
    );
}

/// Whether the stored `existing` duplicate-name entry's item has left its file
/// since it was registered: its name is declared nowhere in the file (SM0-L1),
/// and a generated DTO's invocation at its position is gone (SM0-L2).
pub(super) fn left_its_file(existing: &StructMetadata) -> bool {
    left(existing, Scope::File)
}

/// Whether the stored variant `existing` has left its own inline module (see
/// the module docs, R34-SM-L1).
pub(super) fn left_its_module(existing: &StructMetadata) -> bool {
    left(existing, Scope::Module)
}

/// Whether the inline module `metadata` is registered from declares its name
/// more than once (active under the build's `#[cfg]`s): a same-named item
/// beside it, so no one variant of that module is the item (R65-SM0-1).
pub(super) fn declared_more_than_once_in_module(metadata: &StructMetadata) -> bool {
    metadata.source_identity.as_deref().is_some_and(|identity| {
        file_and_ident(identity).is_some_and(|(file, ident)| {
            let path = Path::new(file);
            let chain = module_chain(path, line_of(identity));
            crate::schema_macro::file_cache::get_parsed_file(path)
                .is_some_and(|parsed| declared_in_module(&parsed.items, &chain, ident) > 1)
        })
    })
}

fn left(existing: &StructMetadata, scope: Scope) -> bool {
    let Some(identity) = existing.source_identity.as_deref() else {
        return false;
    };
    let Some((file, ident)) = file_and_ident(identity) else {
        return false;
    };
    // The registration's own record: its module chain and fingerprint, found by
    // the stored identity that names the registration.
    let recorded = FINGERPRINTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(identity)
        .map(|recorded| {
            (
                recorded.chain.clone(),
                recorded.fingerprint,
                recorded.generated,
            )
        });
    let path = Path::new(file);
    let line = line_of(identity);
    match recorded {
        Some((chain, fingerprint, generated)) if fingerprint != get_file_fingerprint(path) => {
            // Unparseable mid-edit but present: the item may still be in it
            // (R26-SM-L1), so only a file that is gone counts as left.
            get_file_content(path).is_none_or(|content| {
                with_fallback_parse(&content, |parsed| {
                    !still_declared(&parsed.items, &chain, ident, line, generated, scope)
                })
                .unwrap_or(false)
            })
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[rstest::rstest]
    #[case::full("src/a.rs::User@1:7", Some(("src/a.rs", "User")))]
    #[case::no_position("src/a.rs::User", Some(("src/a.rs", "User")))]
    #[case::no_file("User@1:7", None)]
    fn identity_parts(#[case] identity: &str, #[case] expected: Option<(&str, &str)>) {
        assert_eq!(file_and_ident(identity), expected);
    }

    /// The items a module declares itself, of the one active module of its name.
    #[rstest::rstest]
    #[case::the_file_itself(&[], 2)]
    #[case::one_down(&["inner"], 1)]
    #[case::raw(&["inner", "type"], 3)]
    #[case::one_active_twin(&["kept"], 1)]
    #[case::undecided_twins(&["dup"], 0)]
    #[case::of_another_file(&["other"], 0)]
    #[case::absent(&["inner", "absent"], 0)]
    fn a_module_declares_its_own_items(#[case] chain: &[&str], #[case] expected: usize) {
        let file = syn::parse_file(
            "struct A; struct B;
            mod inner { struct A; mod r#type { struct A; struct B; struct C; } }
            #[cfg(any())] mod kept { struct A; struct B; }
            mod kept { struct A; }
            #[cfg(unix)] mod dup { struct A; }
            #[cfg(windows)] mod dup { struct A; }
            mod other;",
        )
        .unwrap();
        let chain: Vec<String> = chain.iter().map(ToString::to_string).collect();
        assert_eq!(module_own_items(&file.items, &chain).len(), expected);
    }

    /// R35-SM-M1: the chain comes from the braces of the parsed file, so two
    /// same-named items of sibling inline modules get their own module.
    #[test]
    fn module_chain_follows_the_braces_of_sibling_modules() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("pages.rs");
        std::fs::write(
            &file,
            "pub mod first {
    pub struct Page {}
}
pub mod second {
    pub struct Page {}
}
pub struct Top {}
",
        )
        .unwrap();
        assert_eq!(module_chain(&file, 2), ["first"]);
        assert_eq!(module_chain(&file, 5), ["second"]);
        assert_eq!(module_chain(&file, 7), Vec::<String>::new());
        assert_eq!(
            module_chain(&dir.path().join("missing.rs"), 2),
            Vec::<String>::new()
        );
    }

    /// SM0-L1 (round 36): every `#[derive(Schema)]` of a file asks for its
    /// module chain, and the file is parsed (under the fallback) once for all
    /// of them, not once per derive.
    #[test]
    fn module_chain_parses_a_file_once_for_all_its_derives() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("pages.rs");
        std::fs::write(
            &file,
            "pub mod first {
    pub struct Page {}
}
pub struct Top {}
",
        )
        .unwrap();
        let before = crate::schema_macro::file_cache::derived_computes();
        assert_eq!(module_chain(&file, 2), ["first"]);
        assert_eq!(module_chain(&file, 2), ["first"]);
        assert_eq!(module_chain(&file, 4), Vec::<String>::new());
        assert_eq!(
            crate::schema_macro::file_cache::derived_computes() - before,
            1
        );
    }

    #[test]
    fn unrecorded_or_fileless_identity_is_never_stale() {
        let stored = |identity: Option<&str>| StructMetadata {
            source_identity: identity.map(str::to_string),
            ..StructMetadata::new("User".to_string(), String::new())
        };
        record(None);
        record(Some("User@1:7"));
        assert!(!left_its_file(&stored(None)));
        assert!(!left_its_file(&stored(Some("User@1:7"))));
        assert!(!left_its_file(&stored(Some("never/recorded.rs::User@1:7"))));
    }

    /// R27-SM0-L3: an item that edits move keeps one fingerprint entry, not one
    /// per position it was registered at.
    #[test]
    fn moved_item_keeps_one_fingerprint_entry() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("moved.rs");
        for line in [1, 2, 9] {
            let source = format!("{}pub struct Stable {{}}\n", "\n".repeat(line - 1));
            std::fs::write(&file, source).unwrap();
            crate::schema_macro::file_cache::bump_epoch();
            record(Some(&format!("{}::Stable@{line}:11", file.display())));
        }
        let entries = FINGERPRINTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .filter(|key| key.starts_with(&format!("{}::Stable", file.display())))
            .count();
        assert_eq!(entries, 1);
    }

    /// SM0-L1 (IDE-only): an item moved into an inline module at the SAME
    /// `line:column` leaves one record for its identity, under its new module
    /// chain. Two records under one identity made `left_its_file` pick one by
    /// hash-map order.
    #[test]
    fn item_moved_into_a_module_at_the_same_position_has_one_record() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("sl1.rs");
        let identity = format!("{}::Relocated@1:11", file.display());
        std::fs::write(&file, "pub struct Relocated {}\n").unwrap();
        crate::schema_macro::file_cache::bump_epoch();
        record(Some(&identity));
        std::fs::write(&file, "pub mod inner { pub struct Relocated {} }\n").unwrap();
        crate::schema_macro::file_cache::bump_epoch();
        record(Some(&identity));
        let records = FINGERPRINTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let chains: Vec<&Vec<String>> = records
            .iter()
            .filter(|(key, _)| key.as_str() == identity)
            .map(|(_, recorded)| &recorded.chain)
            .collect();
        assert_eq!(chains, [&vec!["inner".to_string()]]);
    }

    /// SM0-L2 (IDE-only): two same-named items in two fn bodies of one module
    /// keep their own records. With one shared record for the name, deleting
    /// both items left the first one's record gone and a false duplicate-name
    /// error followed.
    #[test]
    fn same_named_items_of_two_fn_bodies_keep_their_own_records() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("bodies.rs");
        std::fs::write(
            &file,
            "fn one() {\n    struct Twin { a: i32 }\n}\nfn two() {\n    struct Twin { b: i32 }\n}\n",
        )
        .unwrap();
        crate::schema_macro::file_cache::bump_epoch();
        let first = format!("{}::Twin@2:11", file.display());
        let second = format!("{}::Twin@5:11", file.display());
        record(Some(&first));
        record(Some(&second));
        std::fs::write(&file, "fn one() {}\nfn two() {}\n").unwrap();
        crate::schema_macro::file_cache::bump_epoch();
        let stored = |identity: &str| StructMetadata {
            source_identity: Some(identity.to_string()),
            ..StructMetadata::new("Twin".to_string(), String::new())
        };
        assert!(left_its_file(&stored(&first)));
        assert!(left_its_file(&stored(&second)));
    }

    fn records_of(file: &Path, ident: &str) -> Vec<String> {
        let prefix = format!("{}::{ident}@", file.display());
        FINGERPRINTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .filter(|key| key.starts_with(&prefix))
            .cloned()
            .collect()
    }

    /// R54-SM0-L1 / R55-SM0-1: an item moved from one inline module to another
    /// keeps the old record beside the new one. The `mod a` record is the
    /// variant of `a`, which [`left_its_module`] must still be able to judge
    /// (it reports the variant left); dropping it made `a`'s stale variant
    /// resolve.
    #[test]
    fn item_moved_to_another_module_keeps_the_old_record_for_its_variant() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("cross.rs");
        std::fs::write(&file, "pub mod a {\n    pub struct Moved {}\n}\n").unwrap();
        crate::schema_macro::file_cache::bump_epoch();
        record(Some(&format!("{}::Moved@2:15", file.display())));
        std::fs::write(
            &file,
            "pub mod a {}\npub mod b {\n\n    pub struct Moved {}\n}\n",
        )
        .unwrap();
        crate::schema_macro::file_cache::bump_epoch();
        record(Some(&format!("{}::Moved@4:15", file.display())));
        let mut records = records_of(&file, "Moved");
        records.sort();
        assert_eq!(
            records,
            [
                format!("{}::Moved@2:15", file.display()),
                format!("{}::Moved@4:15", file.display()),
            ]
        );
    }

    /// R54-SM0-L1: a same-named item of a sibling module that is still declared
    /// at its recorded line keeps its own record next to the new one.
    #[test]
    fn same_named_sibling_module_item_keeps_its_record() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("siblings.rs");
        std::fs::write(
            &file,
            "pub mod a {\n    pub struct Twin {}\n}\npub mod b {\n    pub struct Twin {}\n}\n",
        )
        .unwrap();
        crate::schema_macro::file_cache::bump_epoch();
        record(Some(&format!("{}::Twin@2:15", file.display())));
        record(Some(&format!("{}::Twin@5:15", file.display())));
        assert_eq!(records_of(&file, "Twin").len(), 2);
    }

    /// R58-SMB0-L1: every item kind that can hold a `schema_type!` invocation
    /// counts it while compiled and not once a `#[cfg]` on the item (or on the
    /// fn / impl / trait holding it) is statically false. `{attr}` is where the
    /// gate goes.
    #[rstest::rstest]
    #[case::item_mod("{attr} mod m { schema_type!(User from Model); }")]
    #[case::item_fn("{attr} fn f() { schema_type!(User from Model); }")]
    #[case::item_impl("{attr} impl S { fn f() { schema_type!(User from Model); } }")]
    #[case::impl_fn("impl S { {attr} fn f() { schema_type!(User from Model); } }")]
    #[case::item_trait("{attr} trait T { fn f() { schema_type!(User from Model); } }")]
    #[case::trait_fn("trait T { {attr} fn f() { schema_type!(User from Model); } }")]
    #[case::item_const("{attr} const C: () = { schema_type!(User from Model); };")]
    #[case::item_static("{attr} static S: () = { schema_type!(User from Model); };")]
    #[case::impl_const("impl S { {attr} const C: () = { schema_type!(User from Model); }; }")]
    #[case::trait_const("trait T { {attr} const C: () = { schema_type!(User from Model); }; }")]
    #[case::item_macro("{attr} schema_type!(User from Model);")]
    #[case::stmt_macro("fn f() { {attr} schema_type!(User from Model); }")]
    // R79-SMI-L1: a `let` statement's initialiser is gated by the `let`'s cfg.
    #[case::let_initialiser("fn f() { {attr} let _ = schema_type!(User from Model); }")]
    fn invocation_under_each_item_kind_counts_only_while_compiled(#[case] template: &str) {
        let enabled = template.replace("{attr}", "");
        let disabled = template.replace("{attr}", "#[cfg(any())]");
        let lines_of = |source: &str| {
            let items = syn::parse_file(source).unwrap().items;
            super::schema_type_lines(&items, "User")
        };
        assert_eq!(lines_of(&enabled), vec![1], "{enabled}");
        assert!(lines_of(&disabled).is_empty(), "{disabled}");
    }
}
