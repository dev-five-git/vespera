//! Line-accurate plain data of one file ([`FileLines`]): where each struct /
//! enum and inline `mod` sits, read off the outline of its text.

use crate::gather::Gather as _;
use std::path::Path;

use super::{file_cache, ident_name};
use crate::collector::{Outlined, OutlinedItem, placed};
use crate::tree_walk::{Node, Reader, walk};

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
/// repeated name is told apart by line.  Items inside fn bodies
/// count (SM0-L3), with the inline modules around the fn. A `schema_type!`
/// DTO has no declaration in the file, only its invocation line: when no
/// declaration starts at `line`, the chain is the inline `mod`s enclosing
/// `line` ([`inline_chain_at`]), whatever same-named declarations exist
/// elsewhere. `None` when `file` cannot be read or parsed.
pub fn item_module_chain_cached(file: &Path, name: &str, line: usize) -> Option<Vec<String>> {
    let lines = file_cache::file_lines(file)?;
    let named = lines.named(name).iter();
    let found = named.map(|(_, at, chain)| (*at, chain.clone())).into_list();
    Some(pick_chain(found, line).unwrap_or_else(|| lines.modules_at(line)))
}

/// The lines the struct / enum `name` is declared on in the inline module
/// `chain` of `file`, read off the same cached index as
/// [`item_module_chain_cached`] (fn bodies included). `None` when `file`
/// cannot be read or parsed.
pub fn item_lines_in_chain(file: &Path, name: &str, chain: &[String]) -> Option<Vec<usize>> {
    let lines = file_cache::file_lines(file)?;
    let named = lines.named(name).iter();
    let in_chain = named.filter(|(.., item_chain)| item_chain == chain);
    Some(in_chain.map(|(_, at, _)| *at).into_list())
}

/// Line-accurate plain data of one file, kept while the file is unchanged
/// ([`file_cache::file_lines`]).
#[derive(Default)]
#[cfg_attr(test, derive(Debug, PartialEq))]
pub struct FileLines {
    /// Every struct / enum (inline modules included): its name, ident line and
    /// inline `mod` chain (see [`walk_chains`]), by name, those of one
    /// name in source order. The document asks for one name at a time, once or
    /// twice for each of the file's items ([`Self::named`]).
    items: Vec<(String, usize, Vec<String>)>,
    /// The inline `mod { .. }` blocks: name, brace line range, children.
    mods: Vec<InlineMod>,
}

#[cfg_attr(test, derive(Debug, PartialEq))]
struct InlineMod {
    name: String,
    lines: std::ops::RangeInclusive<usize>,
    inner: Vec<Self>,
}

impl FileLines {
    /// The names of the inline `mod`s whose braces enclose `line`, outermost first.
    pub fn modules_at(&self, line: usize) -> Vec<String> {
        let mut chain = Vec::new();
        let mut mods = &self.mods;
        while let Some(module) = mods.iter().find(|module| module.lines.contains(&line)) {
            chain.push(module.name.clone());
            mods = &module.inner;
        }
        chain
    }

    /// The structs / enums `name` of the file.
    fn named(&self, name: &str) -> &[(String, usize, Vec<String>)] {
        let from = self
            .items
            .partition_point(|(item, ..)| item.as_str() < name);
        let named = &self.items[from..];
        let count = named.iter().take_while(|(item, ..)| item == name).count();
        &named[..count]
    }

    /// Those of the file with the outline `items`; `None` when only a parse of
    /// the file gives them.
    pub fn read(items: &[Outlined<'_>]) -> Option<Self> {
        let mut lines = Self::default();
        lines.mods = lines.read_items(items, &mut Vec::new())?;
        Some(lines.by_name())
    }

    /// Notes the types among `items`, in the inline module `chain`. The inline
    /// modules among them.
    fn read_items(
        &mut self,
        items: &[Outlined<'_>],
        chain: &mut Vec<String>,
    ) -> Option<Vec<InlineMod>> {
        let unraw = |name: &str| name.strip_prefix("r#").unwrap_or(name).to_owned();
        let mut mods = Vec::new();
        for Outlined { item, at, .. } in items {
            match item {
                OutlinedItem::Struct(name) | OutlinedItem::Enum(name) => {
                    self.items.push((unraw(name), at.line, chain.clone()));
                }
                OutlinedItem::Module(name, Some(within)) => {
                    chain.push(unraw(name));
                    let inner = self.read_items(&within.items, chain)?;
                    mods.extend(chain.pop().map(|name| InlineMod {
                        name,
                        lines: within.lines.clone(),
                        inner,
                    }));
                }
                OutlinedItem::Whole(whole) => {
                    whole.read(|item| {
                        let line_of = |start| placed(*at, start).line;
                        self.walk(std::slice::from_ref(item), chain, line_of);
                    })?;
                }
                _ => {}
            }
        }
        Some(mods)
    }

    /// Notes the types among the parsed `items`, in the inline module `chain`;
    /// `line_of` gives the line of the file a span's start is on.
    fn walk(
        &mut self,
        items: &[syn::Item],
        chain: &mut Vec<String>,
        line_of: impl Fn(proc_macro2::LineColumn) -> usize,
    ) {
        walk_chains(items, chain, &mut |ident, chain| {
            let line = line_of(ident.span().start());
            self.items.push((ident_name(ident), line, chain.to_vec()));
        });
    }

    /// With its types by name; no room to grow, as it is kept for the process.
    fn by_name(mut self) -> Self {
        self.items.sort_by(|(a, ..), (b, ..)| a.cmp(b));
        self.items.shrink_to_fit();
        self
    }

    /// Those of a file parsed with proc-macro2's fallback forced (inside the
    /// compiler every token of re-parsed text carries the call site's span).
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
                .into_list()
        }
        let mut lines = Self::default();
        lines.walk(&parsed.items, &mut Vec::new(), |start| start.line);
        lines.mods = mods(&parsed.items);
        lines.by_name()
    }
}

/// The inline `mod` chain whose braces enclose `line` of `file` — where a
/// macro invoked on that line resolves its names (empty at the file's top
/// level, for line `0` or an unreadable file).
pub fn inline_chain_at(file: &Path, line: usize) -> Vec<String> {
    let content = file_cache::get_file_content(file).filter(|_| line != 0);
    let lines = content
        .filter(|content| content.contains("mod"))
        .and_then(|_| file_cache::file_lines(file));
    lines.map_or_else(Vec::new, |lines| lines.modules_at(line))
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
    body.read(Node::Block(block));
    walk_chains(&body.0, chain, visit);
}

/// The items a block declares, at any depth of its statements. Each item is
/// taken whole (not descended into): [`walk_chains`] visits its own nested
/// items.
struct BodyItems(Vec<syn::Item>);

impl Reader<'_> for BodyItems {
    fn read(&mut self, node: Node<'_>) {
        if let Node::Item(item) = node {
            self.0.push(item.clone());
        } else {
            walk(self, node);
        }
    }
}
