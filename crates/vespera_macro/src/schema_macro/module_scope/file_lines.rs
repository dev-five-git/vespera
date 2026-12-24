//! Line-accurate plain data of one file (`FileLines`, one of its
//! `file_cache::facet`s): where each struct / enum and inline `mod` sits, and
//! the `mod` index the module-tree walks read.

use std::path::Path;

use super::{declared, file_cache, ident_name};

/// The inline `mod` chain of the struct / enum `name` in `items`: the one
/// whose ident starts at `line`, or the only one of that name when
/// `line` is `0`; empty (the file's top level) otherwise. `items` alone
/// cannot place a `schema_type!` DTO (its identity line is an invocation,
/// see [`item_module_chain_cached`]).
#[cfg(test)]
pub fn item_module_chain(items: &[syn::Item], name: &str, line: usize) -> Vec<String> {
    pick_chain(chain_candidates(items, name), line).unwrap_or_default()
}

/// [`item_module_chain`] for `file`, read off its cached line index: a
/// repeated name is told apart by line, which only a parse with
/// proc-macro2's fallback forced reports (inside the compiler every token of
/// re-parsed text carries the call site's span).  Items inside fn bodies
/// count (SM0-L3), with the inline modules around the fn. A `schema_type!`
/// DTO has no declaration in the file, only its invocation line: when no
/// declaration starts at `line`, the chain is the inline `mod`s enclosing
/// `line` ([`inline_chain_at`]), whatever same-named declarations exist
/// elsewhere. `None` when `file` cannot be read or parsed.
pub fn item_module_chain_cached(file: &Path, name: &str, line: usize) -> Option<Vec<String>> {
    let lines = file_lines(file)?;
    let found = lines
        .items
        .iter()
        .filter(|(item, ..)| item == name)
        .map(|(_, at, chain)| (*at, chain.clone()))
        .collect();
    Some(pick_chain(found, line).unwrap_or_else(|| inline_chain_at(file, line)))
}

/// The lines the struct / enum `name` is declared on in the inline module
/// `chain` of `file`, read off the same cached index as
/// [`item_module_chain_cached`] (fn bodies included). `None` when `file`
/// cannot be read or parsed.
pub fn item_lines_in_chain(file: &Path, name: &str, chain: &[String]) -> Option<Vec<usize>> {
    let lines = file_lines(file)?;
    Some(
        lines
            .items
            .iter()
            .filter(|(item, _, item_chain)| item == name && item_chain == chain)
            .map(|(_, at, _)| *at)
            .collect(),
    )
}

/// Line-accurate plain data of one file, read off a parse with
/// proc-macro2's fallback forced (inside the compiler every token of
/// re-parsed text carries the call site's span) and kept while the file is
/// unchanged (one of the file's `file_cache::facet`s).
pub struct FileLines {
    /// Every struct / enum (inline modules included, in source order): its
    /// name, ident line and inline `mod` chain (see [`chain_candidates`]).
    pub items: Vec<(String, usize, Vec<String>)>,
    /// The inline `mod { .. }` blocks: name, brace line range, children.
    pub(super) mods: Vec<InlineMod>,
    /// Its `mod` items as the module tree walks read them (`declared.rs`).
    pub(super) decls: std::sync::Arc<[declared::ModEntry]>,
    /// What its `use` items bring in by name, and its `type` aliases.
    pub imports: Vec<Import>,
}

/// One name a `use` item or a `type` alias of a file, or of an inline module of
/// it, binds.
#[derive(Debug, PartialEq, Eq)]
pub struct Import {
    /// The inline `mod`s around the item.
    pub chain: Vec<String>,
    /// The path it names, as written (`shared::Row`); a leading `::` is an
    /// empty first segment. Empty for an alias: its target may take arguments.
    pub path: Vec<String>,
    /// The name it binds: `Row`, or `Page` for `shared::Row as Page`.
    pub name: String,
}

pub(super) struct InlineMod {
    pub(super) name: String,
    pub(super) lines: std::ops::RangeInclusive<usize>,
    pub(super) inner: Vec<Self>,
}

impl FileLines {
    /// The [`FileLines`] of a file parsed with the fallback forced.
    pub fn of(parsed: &syn::File) -> Self {
        fn mods(items: &[syn::Item]) -> Vec<InlineMod> {
            items
                .iter()
                .filter_map(|item| match item {
                    syn::Item::Mod(syn::ItemMod {
                        ident,
                        content: Some((brace, inner)),
                        ..
                    }) => Some(InlineMod {
                        name: ident_name(ident),
                        lines: brace.span.open().start().line..=brace.span.close().end().line,
                        inner: mods(inner),
                    }),
                    _ => None,
                })
                .collect()
        }
        let mut imports = Vec::new();
        collect_imports(&parsed.items, &mut Vec::new(), &mut imports);
        Self {
            items: all_chain_candidates(&parsed.items),
            mods: mods(&parsed.items),
            decls: declared::mod_entries(&parsed.items),
            imports,
        }
    }
}

/// The [`Import`]s of `items`, inline modules (below `chain`) included. A glob
/// binds no name of its own.
fn collect_imports(items: &[syn::Item], chain: &mut Vec<String>, found: &mut Vec<Import>) {
    fn of_tree(tree: &syn::UseTree, prefix: &[String], bind: &mut dyn FnMut(Vec<String>, String)) {
        let below = |ident: &syn::Ident| {
            let ident = ident_name(ident);
            let named = (ident != "self").then_some(ident);
            prefix.iter().cloned().chain(named).collect::<Vec<_>>()
        };
        match tree {
            syn::UseTree::Path(path) => of_tree(&path.tree, &below(&path.ident), bind),
            syn::UseTree::Group(group) => {
                for tree in &group.items {
                    of_tree(tree, prefix, bind);
                }
            }
            syn::UseTree::Name(name) => {
                let path = below(&name.ident);
                let name = path.last().cloned().unwrap_or_default();
                bind(path, name);
            }
            syn::UseTree::Rename(rename) => {
                bind(below(&rename.ident), ident_name(&rename.rename));
            }
            syn::UseTree::Glob(_) => {}
        }
    }
    for item in items {
        match item {
            syn::Item::Use(item) => {
                let root = item.leading_colon.map(|_| String::new());
                of_tree(&item.tree, root.as_slice(), &mut |path, name| {
                    let chain = chain.clone();
                    found.push(Import { chain, path, name });
                });
            }
            syn::Item::Type(alias) => found.push(Import {
                chain: chain.clone(),
                path: Vec::new(),
                name: ident_name(&alias.ident),
            }),
            syn::Item::Mod(syn::ItemMod {
                ident,
                content: Some((_, inner)),
                ..
            }) => {
                chain.push(ident_name(ident));
                collect_imports(inner, chain, found);
                chain.pop();
            }
            _ => {}
        }
    }
}

/// `file`'s [`FileLines`]; `None` when it cannot be read or parsed.
pub fn file_lines(file: &Path) -> Option<std::sync::Arc<FileLines>> {
    file_cache::line_index(file)
}

/// The inline `mod` chain whose braces enclose `line` of `file` — where a
/// macro invoked on that line resolves its names (empty at the file's top
/// level, for line `0` or an unreadable file).
pub fn inline_chain_at(file: &Path, line: usize) -> Vec<String> {
    fn enclosing(mods: &[InlineMod], line: usize, chain: &mut Vec<String>) {
        if let Some(module) = mods.iter().find(|module| module.lines.contains(&line)) {
            chain.push(module.name.clone());
            enclosing(&module.inner, line, chain);
        }
    }
    if line == 0
        || !file_cache::get_file_content(file).is_some_and(|content| content.contains("mod"))
    {
        return Vec::new();
    }
    let mut chain = Vec::new();
    if let Some(lines) = file_lines(file) {
        enclosing(&lines.mods, line, &mut chain);
    }
    chain
}

/// The chain of the candidate whose ident is at `line`; with `line` `0` (no
/// line known) the only candidate. `None` when no candidate is left to pick.
fn pick_chain(mut found: Vec<(usize, Vec<String>)>, line: usize) -> Option<Vec<String>> {
    if line != 0 || found.len() > 1 {
        found.retain(|(found_line, _)| *found_line == line);
    }
    match found.as_mut_slice() {
        [(_, chain)] => Some(std::mem::take(chain)),
        _ => None,
    }
}

/// Every struct / enum `name` in `items` (inline modules included): its
/// ident's line and inline `mod` chain.
#[cfg(test)]
fn chain_candidates(items: &[syn::Item], name: &str) -> Vec<(usize, Vec<String>)> {
    let mut found = Vec::new();
    walk_chains(items, &mut Vec::new(), &mut |ident, chain| {
        if ident_name(ident) == name {
            found.push((ident.span().start().line, chain.to_vec()));
        }
    });
    found
}

/// [`chain_candidates`] of every name at once: `(name, line, chain)`.
fn all_chain_candidates(items: &[syn::Item]) -> Vec<(String, usize, Vec<String>)> {
    let mut found = Vec::new();
    walk_chains(items, &mut Vec::new(), &mut |ident, chain| {
        found.push((ident_name(ident), ident.span().start().line, chain.to_vec()));
    });
    found
}

/// Visit every struct / enum ident of `items` (inline modules, fn bodies and
/// the bodies of impl / trait methods included, in source order) with its
/// inline `mod` chain. A body's items take the chain of the module the
/// fn / impl / trait sits in (SM0-L3, R44-SM-L1).
fn walk_chains(
    items: &[syn::Item],
    chain: &mut Vec<String>,
    visit: &mut dyn FnMut(&syn::Ident, &[String]),
) {
    for item in items {
        let ident = match item {
            syn::Item::Struct(item) => &item.ident,
            syn::Item::Enum(item) => &item.ident,
            syn::Item::Mod(module) => {
                if let Some((_, inner)) = &module.content {
                    chain.push(ident_name(&module.ident));
                    walk_chains(inner, chain, visit);
                    chain.pop();
                }
                continue;
            }
            syn::Item::Fn(function) => {
                walk_body(&function.block, chain, visit);
                continue;
            }
            syn::Item::Impl(imp) => {
                for method in &imp.items {
                    if let syn::ImplItem::Fn(method) = method {
                        walk_body(&method.block, chain, visit);
                    }
                }
                continue;
            }
            syn::Item::Trait(tr) => {
                for method in &tr.items {
                    if let syn::TraitItem::Fn(syn::TraitItemFn {
                        default: Some(block),
                        ..
                    }) = method
                    {
                        walk_body(block, chain, visit);
                    }
                }
                continue;
            }
            _ => continue,
        };
        visit(ident, chain);
    }
}

/// [`walk_chains`] over the items a block declares.
fn walk_body(
    block: &syn::Block,
    chain: &mut Vec<String>,
    visit: &mut dyn FnMut(&syn::Ident, &[String]),
) {
    let mut body = BodyItems(Vec::new());
    syn::visit::Visit::visit_block(&mut body, block);
    walk_chains(&body.0, chain, visit);
}

/// The items a block declares, at any depth of its statements. Each item is
/// taken whole (not descended into): [`walk_chains`] visits its own nested
/// items.
struct BodyItems(Vec<syn::Item>);

impl<'ast> syn::visit::Visit<'ast> for BodyItems {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        self.0.push(item.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The imports of a file are the names its `use` items bind, in groups and
    /// in inline modules, and those of its `type` aliases; a glob binds none.
    #[test]
    fn imports_are_read_off_the_use_items() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.rs");
        std::fs::write(
            &file,
            "use m::{User as UserModel, r#Z as r#W, self as me, n::{self, Plain}, glob::*};\n\
             mod inner { mod deep { use super::super::User; } use ::k::A as _; }\n\
             fn f(len: usize) -> u64 { len as u64 }\ntype Id = m::Raw<u8>;\n",
        )
        .unwrap();
        file_cache::bump_epoch();
        let lines = file_lines(&file).unwrap();
        let imports = lines.imports.iter().map(|import| {
            let chain = import.chain.join("::");
            format!("{chain}: {} = {}", import.name, import.path.join("::"))
        });
        assert_eq!(
            imports.collect::<Vec<_>>(),
            [
                ": UserModel = m::User",
                ": W = m::Z",
                ": me = m",
                ": n = m::n",
                ": Plain = m::n::Plain",
                "inner::deep: User = super::super::User",
                "inner: _ = ::k::A",
                ": Id = ",
            ]
        );
        assert!(file_lines(&dir.path().join("missing.rs")).is_none());
    }
}
