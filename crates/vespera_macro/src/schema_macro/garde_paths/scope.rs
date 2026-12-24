//! The names an expression of a `#[garde(..)]` rule declares itself: its
//! bindings, the items of its blocks and of the `mod`s they declare, and what
//! their `use` items import.

use crate::gather::Gather as _;
use syn::ext::IdentExt;

use crate::tree_walk::{Node, Reader, walk};

/// The value namespace: bindings, functions, constants, constructors.
pub(super) const VALUE: u8 = 1;
/// The type namespace: types, traits, modules.
pub(super) const TYPE: u8 = 2;

/// A name the walked expression declares, and the namespaces it is in: a
/// `let` binds a value only, so the type or module of that name is still the
/// source module's (`let checks = checks::load();`).
pub(super) struct Local {
    pub name: String,
    pub spaces: u8,
}

impl Local {
    pub fn new(ident: &syn::Ident, spaces: u8) -> Self {
        Self {
            name: ident.unraw().to_string(),
            spaces,
        }
    }
}

/// Whether `locals` declares `ident` in one of `spaces`.
pub(super) fn is_local(locals: &[Local], ident: &syn::Ident, spaces: u8) -> bool {
    let ident = ident.unraw();
    locals
        .iter()
        .any(|local| local.spaces & spaces != 0 && ident == local.name.as_str())
}

/// The identifiers `pat` binds, however nested the pattern is (tuple-struct,
/// struct, slice, or-patterns). Only the identifiers
/// [`Walker::constant_patterns`] left as they are bind: a constant, unit
/// struct or variant pattern is a path by then. The expressions of the pattern
/// name no binding.
pub(super) fn pat_bindings(pat: &syn::Pat) -> Vec<&syn::Ident> {
    struct Binders<'ast>(Vec<&'ast syn::Ident>);

    impl<'ast> Reader<'ast> for Binders<'ast> {
        fn read(&mut self, node: Node<'ast>) {
            if let Node::Pat(syn::Pat::Ident(pat)) = node {
                self.0.push(&pat.ident);
            }
            if !matches!(node, Node::Expr(_)) {
                walk(self, node);
            }
        }
    }

    let mut binders = Binders(Vec::new());
    binders.read(Node::Pat(pat));
    binders.0
}

/// The names a block declares: the ones that can be listed, and whether a
/// glob import brings in more (`opaque`).
#[derive(Default)]
pub(super) struct BlockNames {
    pub locals: Vec<Local>,
    pub opaque: bool,
}

/// The items of a block.
pub(super) fn block_items(stmts: &[syn::Stmt]) -> Vec<&syn::Item> {
    let items = stmts.iter().filter_map(|stmt| match stmt {
        syn::Stmt::Item(item) => Some(item),
        _ => None,
    });
    items.into_list()
}

/// The names `items` (of a block, or of a `mod`) declare, and the names
/// their `use` items import: items are visible in their whole block, before
/// their declaration.
pub(super) fn item_names(items: &[&syn::Item]) -> BlockNames {
    let mut names = BlockNames::default();
    for item in items {
        let (ident, spaces) = match item {
            syn::Item::Const(item) => (&item.ident, VALUE),
            syn::Item::Static(item) => (&item.ident, VALUE),
            syn::Item::Fn(item) => (&item.sig.ident, VALUE),
            syn::Item::Enum(item) => (&item.ident, TYPE),
            syn::Item::Mod(item) => (&item.ident, TYPE),
            syn::Item::Trait(item) => (&item.ident, TYPE),
            syn::Item::Type(item) => (&item.ident, TYPE),
            syn::Item::Union(item) => (&item.ident, TYPE),
            // A tuple or unit struct is its own constructor, a value.
            syn::Item::Struct(item) => match item.fields {
                syn::Fields::Named(_) => (&item.ident, TYPE),
                _ => (&item.ident, TYPE | VALUE),
            },
            syn::Item::Use(item) => {
                use_names(&item.tree, None, false, items, &mut names);
                continue;
            }
            _ => continue,
        };
        names.locals.push(Local::new(ident, spaces));
    }
    names
}

/// The names a `use` tree brings in, in either namespace: `parent` is the
/// segment the tree hangs from, `first` whether that segment starts the path.
/// A glob of an enum the block declares (`use Loc::*;`) brings in its
/// variants; any other glob brings in names nobody can list.
pub(super) fn use_names<'ast>(
    tree: &'ast syn::UseTree,
    parent: Option<&'ast syn::Ident>,
    first: bool,
    items: &[&'ast syn::Item],
    names: &mut BlockNames,
) {
    let both = TYPE | VALUE;
    match tree {
        syn::UseTree::Path(path) => use_names(
            &path.tree,
            Some(&path.ident),
            parent.is_none(),
            items,
            names,
        ),
        // `use a::{self};` imports `a`.
        syn::UseTree::Name(name) if name.ident == "self" => {
            let module = parent.map(|ident| Local::new(ident, both));
            names.locals.extend(module);
        }
        syn::UseTree::Name(name) => names.locals.push(Local::new(&name.ident, both)),
        syn::UseTree::Rename(rename) => names.locals.push(Local::new(&rename.rename, both)),
        syn::UseTree::Glob(_) => {
            let block_enum = parent.filter(|_| first).into_iter();
            let listed = names.locals.len();
            let variants = block_enum.flat_map(|parent| block_variants(items, parent));
            names.locals.extend(variants);
            names.opaque |= names.locals.len() == listed;
        }
        syn::UseTree::Group(group) => group
            .items
            .iter()
            .for_each(|tree| use_names(tree, parent, first, items, names)),
    }
}

/// The variants of the enum `name` that `items` declare.
fn block_variants(items: &[&syn::Item], name: &syn::Ident) -> Vec<Local> {
    let variants = items.iter().filter_map(|item| match item {
        syn::Item::Enum(item) if item.ident == *name => Some(&item.variants),
        _ => None,
    });
    let variants = variants.flatten();
    variants
        .map(|variant| Local::new(&variant.ident, TYPE | VALUE))
        .into_list()
}

/// Whether the `use` tree `tree` glob-imports the module `supers` levels up
/// (`use super::*;`): from a `mod` a block declares at that depth, the
/// source module.
pub(super) fn globs_out(tree: &syn::UseTree, supers: usize) -> bool {
    match tree {
        syn::UseTree::Path(path) => {
            supers > 0 && path.ident == "super" && globs_out(&path.tree, supers - 1)
        }
        syn::UseTree::Glob(_) => supers == 0,
        syn::UseTree::Group(group) => group.items.iter().any(|tree| globs_out(tree, supers)),
        syn::UseTree::Name(_) | syn::UseTree::Rename(_) => false,
    }
}

/// The generic parameters an item declares for its fields, methods or body
/// (a `fn` declares its own with its signature).
pub(super) const fn item_generics(item: &syn::Item) -> Option<&syn::Generics> {
    match item {
        syn::Item::Enum(item) => Some(&item.generics),
        syn::Item::Impl(item) => Some(&item.generics),
        syn::Item::Struct(item) => Some(&item.generics),
        syn::Item::Trait(item) => Some(&item.generics),
        syn::Item::Type(item) => Some(&item.generics),
        syn::Item::Union(item) => Some(&item.generics),
        _ => None,
    }
}
