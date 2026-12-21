//! The names an alias lookup can resolve at all (sidecar of `result_alias`).
//!
//! [`super::find_alias`] returns a definition only through a `type <name>`
//! item, or through a `use .. as <name>` rename that it follows to one (a
//! renamed import, a `pub use .. as <name>` re-export): a struct, an import or a
//! glob never makes a name expandable. Every item list it reads is the
//! handler's file or a file of [`super::binary_roots::own_source_files`]. So a
//! name that none of those files declares as a `type` or renames to is never
//! an alias, and the lookup (scope clones, import and glob walks over every
//! `src/` file) is skipped before it starts: [`AliasNames`].
//!
//! The `src/` side is read off each file's token stream ([`FileNames`], once
//! per content version): every ident right after the ident `type`, and every
//! ident right after the ident `as`, at any group depth. That covers every
//! `type` item and every `use` rename the parsed items can hold (an `impl`'s
//! associated type, a `type` inside a `macro_rules!` body, a cast `x as u32`
//! only add names). A file the lexer rejects makes the set unknown: then
//! every name is looked up as before. The handler's file is read off its
//! parsed items instead (the caller may hand an AST that is not on disk).
//!
//! The idents right after `mod` serve the module lookups the same way
//! ([`may_declare_mod`]): a file whose tokens never spell `mod <name>` holds
//! no inline module `<name>`, so a module lookup does not parse it.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
};

use super::binary_roots::{self, BuildIdentity, build_identity};
use crate::{parser::ident_text, schema_macro::file_cache};

/// The names one file's tokens may declare (see the module docs).
#[derive(Default, PartialEq)]
pub(super) struct FileNames {
    /// `false` when the lexer rejects the file: it may then declare anything.
    lexed: bool,
    /// The idents right after `type`.
    types: HashSet<String>,
    /// The idents right after `as`.
    renames: HashSet<String>,
    /// The idents right after `mod`.
    mods: HashSet<String>,
}

impl FileNames {
    fn read(content: &str) -> Self {
        fn collect(tokens: proc_macro2::TokenStream, names: &mut FileNames) {
            use proc_macro2::TokenTree;
            // The text of the previous token when it was an ident.
            let mut after: Option<String> = None;
            for tree in tokens {
                let TokenTree::Ident(ident) = &tree else {
                    after = None;
                    if let TokenTree::Group(group) = &tree {
                        collect(group.stream(), names);
                    }
                    continue;
                };
                // One `to_string` per ident: under a real compiler each one
                // crosses the proc-macro bridge.
                let text = ident.to_string();
                let set = match after.as_deref() {
                    Some("type") => Some(&mut names.types),
                    Some("as") => Some(&mut names.renames),
                    Some("mod") => Some(&mut names.mods),
                    _ => None,
                };
                if let Some(set) = set {
                    set.insert(text.strip_prefix("r#").unwrap_or(&text).to_owned());
                }
                after = Some(text);
            }
        }
        // Lexed with proc-macro2's own lexer: only ident texts leave, and
        // inside the compiler every token of a bridge-lexed file (and every
        // `to_string` of one of its idents) is a round trip through the
        // bridge. Nothing lexed here outlives the hold.
        let _fallback = file_cache::force_fallback();
        let Ok(tokens) = content.parse::<proc_macro2::TokenStream>() else {
            return Self::default();
        };
        let mut names = Self {
            lexed: true,
            ..Self::default()
        };
        collect(tokens, &mut names);
        names
    }

    /// Whether the file may declare `type <name>`.
    pub(super) fn may_declare_type(&self, name: &str) -> bool {
        !self.lexed || self.types.contains(name)
    }

    /// Whether the file may declare `name` as an alias or a rename target.
    fn may_name_alias(&self, name: &str) -> bool {
        !self.lexed || self.types.contains(name) || self.renames.contains(name)
    }
}

/// The [`FileNames`] of the file at `path` (once per content version); `None`
/// when it cannot be read.
///
/// Recorded with early cut-off ([`file_cache::derived_cutoff`]): a computation
/// that read these names (the crate-wide [`src_names`] scan, and through it
/// every cached handler signature) depends on the NAMES, not on the file, so
/// editing a function body anywhere under `src/` invalidates nothing, while a
/// new `type`, `use .. as` or `mod` name does.
pub(super) fn file_names(path: &Path) -> Option<Rc<FileNames>> {
    file_cache::derived_cutoff(path, FileNames::read)
}

/// Whether the file at `path` may declare `mod <name>` (inline or file
/// module); a file that cannot be read or lexed may declare anything.
pub(super) fn may_declare_mod(path: &Path, name: &str) -> bool {
    file_names(path).is_none_or(|names| !names.lexed || names.mods.contains(name))
}

/// Every (unraw'd) ident that directly follows the ident `type` in `content`'s
/// token stream, inside any group; `None` when the lexer rejects the content.
#[cfg(test)]
pub(super) fn type_names(content: &str) -> Option<HashSet<String>> {
    let names = FileNames::read(content);
    names.lexed.then_some(names.types)
}

/// The union of [`FileNames`] over the crate's own source files: `None` when
/// one of them cannot be lexed (every name may then be an alias).
type SrcNames = Option<Rc<HashSet<String>>>;

/// [`SrcNames`] of `src_dir`, memoised across invocations while every file and
/// listing it read is unchanged (`file_cache::Tracked`, revalidated once per
/// epoch, and replayed into an enclosing tracked computation on every hit, so
/// an edit, a new file or a new `type` anywhere under `src/` is seen).
fn src_names(src_dir: &Path) -> SrcNames {
    type Memo = HashMap<(PathBuf, BuildIdentity), file_cache::Tracked<SrcNames>>;
    thread_local! {
        static MEMO: RefCell<Memo> = RefCell::new(Memo::new());
    }
    let key = (src_dir.to_path_buf(), build_identity());
    let hit = MEMO.with(|memo| {
        memo.borrow_mut()
            .get_mut(&key)
            .and_then(file_cache::Tracked::get)
    });
    if let Some(hit) = hit {
        return hit;
    }
    let entry = file_cache::Tracked::compute(|| scan_src_names(src_dir));
    let found = entry.peek().clone();
    MEMO.with(|memo| memo.borrow_mut().insert(key, entry));
    found
}

#[cfg(test)]
thread_local! {
    /// Test-only: every name passes [`AliasNames::may_be_alias`] (the lookup
    /// before the gate existed), for the differential tests.
    pub(super) static GATE_OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// How many times [`scan_src_names`] ran (memo misses).
    pub(super) static NAME_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn scan_src_names(src_dir: &Path) -> SrcNames {
    #[cfg(test)]
    NAME_SCANS.with(|scans| scans.set(scans.get() + 1));
    let mut union = HashSet::new();
    // An unreadable file holds no item the lookup could read either.
    for names in binary_roots::own_source_files(src_dir)
        .iter()
        .filter_map(|path| file_names(path))
    {
        if !names.lexed {
            return None;
        }
        union.extend(names.types.iter().cloned());
        union.extend(names.renames.iter().cloned());
    }
    Some(Rc::new(union))
}

/// Every `type` item and `use` rename target among `items`, inline modules
/// included (test-only ones too: a superset is all the gate needs).
fn collect_item_names(items: &[syn::Item], out: &mut HashSet<String>) {
    fn renames(tree: &syn::UseTree, out: &mut HashSet<String>) {
        match tree {
            syn::UseTree::Path(path) => renames(&path.tree, out),
            syn::UseTree::Rename(rename) => {
                out.insert(ident_text(&rename.rename));
            }
            syn::UseTree::Group(group) => {
                for tree in &group.items {
                    renames(tree, out);
                }
            }
            syn::UseTree::Name(_) | syn::UseTree::Glob(_) => {}
        }
    }
    for item in items {
        match item {
            syn::Item::Type(alias) => {
                out.insert(ident_text(&alias.ident));
            }
            syn::Item::Use(item_use) => renames(&item_use.tree, out),
            syn::Item::Mod(syn::ItemMod {
                content: Some((_, inner)),
                ..
            }) => collect_item_names(inner, out),
            _ => {}
        }
    }
}

/// Whether the crate's [`SrcNames`] (`None`: no `src/` is searched) may hold
/// `name`.
fn src_may_name(src: Option<&SrcNames>, name: &str) -> bool {
    src.is_some_and(|src| src.as_ref().is_none_or(|src| src.contains(name)))
}

/// The names that may be an alias for one return-type expansion: those the
/// handler's file and the crate's own sources declare (see the module docs).
pub(super) struct AliasNames {
    /// The handler's file's names (empty without a file).
    handler: HashSet<String>,
    /// `None`: no `src/` is searched; `Some(None)`: unknown (any name).
    src: Option<SrcNames>,
}

impl AliasNames {
    /// The names of `handler_file` (the handler's parsed file) and of the
    /// crate under `src_dir`.
    pub(super) fn new(handler_file: Option<&syn::File>, src_dir: Option<&Path>) -> Self {
        let mut handler = HashSet::new();
        if let Some(file) = handler_file {
            collect_item_names(&file.items, &mut handler);
        }
        Self {
            handler,
            src: src_dir.map(src_names),
        }
    }

    /// Whether a lookup of `name` can find an alias.
    pub(super) fn may_be_alias(&self, name: &str) -> bool {
        #[cfg(test)]
        if GATE_OFF.with(std::cell::Cell::get) {
            return true;
        }
        self.handler.contains(name) || src_may_name(self.src.as_ref(), name)
    }
}

/// Whether expanding `sig`'s return type (written in `source_file`, a crate
/// under `src_dir`) can change it: [`super::needs_alias_expansion`] holds and
/// one of the names at the positions an alias can apply to may be an alias
/// (see the module docs), the file's own read off its tokens like the `src/`
/// files. `false` means `expand_return_type_alias` would leave the signature
/// as written, so the caller may skip parsing the file. A file that cannot be
/// read or lexed may declare any name.
pub fn return_type_may_name_alias(
    sig: &syn::Signature,
    source_file: &Path,
    src_dir: Option<&Path>,
) -> bool {
    let syn::ReturnType::Type(_, ty) = &sig.output else {
        return false;
    };
    let src = src_dir.map(src_names);
    let file = file_names(source_file);
    let mut found = false;
    super::expansion::for_each_alias_candidate(ty, &mut |name| {
        found = found
            || file.as_ref().is_none_or(|file| file.may_name_alias(name))
            || src_may_name(src.as_ref(), name);
    });
    found
}

#[cfg(test)]
mod tests;
