//! How a [`UseCollector`] is made: off the text of a file, or off a parse of it.
//!
//! The first derive of a file asks for its bindings, in every build. A parse of the whole
//! file for them took longer than all the rest of its derives together, so they are read off
//! the outline of its text (`collector::outline`): only an item with another one inside is
//! parsed, alone. What the two ways give is the same, and the tests hold them against each
//! other.

use crate::gather::Gather as _;
use proc_macro2::LineColumn;
use syn::parse::Parser as _;

use super::use_tree::derives_schema;
use super::{Binding, Declared, DeclaredAlias, GatedName, UseCollector};
use crate::collector::{Leaf, Outlined, OutlinedItem, derive_names, leaves, placed};
use crate::schema_impl::serde_repr::{Declaration, declarations_of, for_each_derive};
use crate::schema_macro::cfg_eval::{compiled_out, undecided_cfg};
use crate::schema_macro::module_scope::Alias;
use crate::tree_walk::{Node, Reader};

impl UseCollector {
    /// The bindings and declarations of the file with the outline `items`; `None` when only
    /// a parse of the file gives them.
    pub fn read(items: &[Outlined<'_>]) -> Option<Self> {
        let mut collector = Self::default();
        collector.read_items(items, false)?;
        Some(collector.finished())
    }

    /// Those of a file parsed with the fallback forced: each item's name carries its real
    /// position.
    pub fn of(file: &syn::File) -> Self {
        let mut collector = Self::default();
        collector.read_parsed(&file.items, false);
        collector.finished()
    }

    /// The collector of a whole file: its declarations in source order, for a derive finds
    /// its item by position ([`Self::place_of`]) and an item in a `where` clause is met
    /// before what stands left of the clause; nothing of the walk, and no room to grow, as
    /// it is kept for the process.
    fn finished(mut self) -> Self {
        (self.scope, self.blocks, self.origin) = (Vec::new(), 0, None);
        self.declared.sort_by_key(|item| item.at);
        self.declarations.sort_by_key(Declaration::position);
        self.bindings.shrink_to_fit();
        self.declared.shrink_to_fit();
        self.aliases.shrink_to_fit();
        self.gated.shrink_to_fit();
        self.inline_modules.shrink_to_fit();
        self.declarations.shrink_to_fit();
        self
    }

    /// Notes the parsed `items`; of those in a module a `#[cfg]` removes (`hidden`) the
    /// declarations alone.
    fn read_parsed(&mut self, items: &[syn::Item], hidden: bool) {
        let declarations = declarations_of(items, &|at| self.placed(at));
        self.declarations.extend(declarations);
        for item in items.iter().filter(|_| !hidden) {
            Reader::read(self, Node::Item(item));
        }
    }

    /// [`Self::read_parsed`] for the items of an outline; `None` when an attribute or an item
    /// that has to be parsed does not.
    fn read_items(&mut self, items: &[Outlined<'_>], outside: bool) -> Option<()> {
        for &Outlined {
            ref item,
            attributes: [outer, inner],
            gated,
            at,
        } in items
        {
            if let OutlinedItem::Whole(item) = item {
                self.origin = Some(at);
                item.read(|item| self.read_parsed(std::slice::from_ref(item), outside))?;
                self.origin = None;
                continue;
            }
            // Only an attribute that may gate the item is parsed.
            let mut parsed = Vec::new();
            let mut derives = Vec::new();
            if gated {
                parsed = syn::Attribute::parse_outer.parse_str(outer).ok()?;
                parsed.extend(syn::Attribute::parse_inner.parse_str(inner).ok()?);
            } else {
                derives = derive_names(outer);
            }
            let hidden = outside || compiled_out(&parsed);
            let mut declare = |name: &str| {
                if !hidden {
                    let schema = derives.contains(&"Schema") || derives_schema(&parsed);
                    self.declare(name, at, schema, undecided_cfg(&parsed));
                }
            };
            match item {
                OutlinedItem::Use(tree) if !hidden => {
                    self.read_use(tree, undecided_cfg(&parsed))?;
                }
                // Its own attributes are not looked at.
                OutlinedItem::ExternCrate { name, alias } if !outside => {
                    self.rename_crate(name, alias);
                }
                OutlinedItem::Struct(name) | OutlinedItem::Enum(name) => {
                    declare(name);
                    let is_struct = matches!(item, OutlinedItem::Struct(_));
                    let declaration = Declaration::new(is_struct, name, at, |visit| {
                        for derive in &derives {
                            visit(derive);
                        }
                        for_each_derive(&parsed, visit);
                    });
                    self.declarations.push(declaration);
                }
                OutlinedItem::Named(name) => declare(name),
                OutlinedItem::Alias(name, text) => {
                    declare(name);
                    if !hidden {
                        let item = syn::parse_str::<syn::ItemType>(text);
                        let alias = item.map_or(Alias::Open, |mut item| {
                            item.attrs = parsed;
                            Alias::read(&item)
                        });
                        self.alias(name, alias);
                    }
                }
                OutlinedItem::Module(name, within) => {
                    declare(name);
                    let Some(within) = within else {
                        continue;
                    };
                    self.scope.push((*name).to_owned());
                    if !hidden {
                        self.inline_modules.push(self.scope.clone());
                    }
                    self.read_items(&within.items, hidden)?;
                    self.scope.pop();
                }
                OutlinedItem::Use(_)
                | OutlinedItem::ExternCrate { .. }
                | OutlinedItem::Whole(_) => {}
            }
        }
        Some(())
    }

    /// Notes what a `use` of `tree` binds (see `flatten_use_tree`).
    fn read_use(&mut self, tree: &str, gated: bool) -> Option<()> {
        leaves(tree, 0..tree.len(), &mut Vec::new(), &mut |above, leaf| {
            // A leading `::` is an empty segment.
            let above = above.iter().filter(|segment| !segment.is_empty());
            let mut path: Vec<String> = above.map(|segment| (*segment).to_owned()).into_list();
            let binding = match leaf {
                Leaf::Name(name) => Binding::Name(name.to_owned()),
                Leaf::Rename { name, alias } => {
                    // `a::{self as b}` renames the module `a` itself.
                    let module = if name == "self" { path.pop() } else { None };
                    Binding::Rename {
                        name: module.unwrap_or_else(|| name.to_owned()),
                        alias: alias.to_owned(),
                    }
                }
                Leaf::Glob => Binding::Glob,
            };
            self.bind(path, binding, gated);
        })
    }

    /// Notes one name a `use` binds, under a `#[cfg]` nobody decided when `gated`.
    pub(super) fn bind(&mut self, path: Vec<String>, binding: Binding, gated: bool) {
        if gated {
            self.gate_use(&path, &binding);
        }
        self.bindings.push((path, binding, self.scope.clone()));
    }

    /// Notes an `extern crate name as alias;`.
    pub(super) fn rename_crate(&mut self, name: &str, alias: &str) {
        let (name, alias) = (name.to_owned(), alias.to_owned());
        let binding = Binding::Rename { name, alias };
        self.bindings
            .push((Vec::new(), binding, self.scope.clone()));
    }

    /// Notes the item `name` whose name stands at `at`, under a `#[cfg]` nobody decided when
    /// `gated`.
    pub(super) fn declare(&mut self, name: &str, at: LineColumn, derives: bool, gated: bool) {
        if gated {
            self.gated.push(GatedName {
                scope: self.scope.clone(),
                name: name.to_owned(),
                external: false,
                target: String::new(),
                written: format!("item `{name}`"),
                path: Vec::new(),
            });
        }
        self.declared.push(Declared {
            scope: self.scope.clone(),
            name: name.to_owned(),
            at,
            derives,
        });
    }

    /// Notes that the item `name` is the alias `alias`.
    pub(super) fn alias(&mut self, name: &str, alias: Alias) {
        self.aliases.push(DeclaredAlias {
            scope: self.scope.clone(),
            name: name.to_owned(),
            alias,
        });
    }

    /// Where the position `at` of the parsed text is in the file.
    pub(super) fn placed(&self, at: LineColumn) -> LineColumn {
        self.origin.map_or(at, |origin| placed(origin, at))
    }
}
