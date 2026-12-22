//! The walk over one expression, type or pattern of a `#[garde(..)]` rule:
//! every path the source module names is re-rooted there, and every name the
//! expression itself declares (a binding, an item of a block) is left alone.

use proc_macro2::Span;
use quote::{ToTokens, quote};
use syn::ext::IdentExt;
use syn::punctuated::Punctuated;
use syn::visit_mut::{self, VisitMut};

use super::super::file_lookup::is_extern_crate;
use super::super::module_scope::Namespace;
use super::format::{format_captures, ident_of, named_arg};
use super::resolve::{Imports, Resolver};

/// The value namespace: bindings, functions, constants, constructors.
const VALUE: u8 = 1;
/// The type namespace: types, traits, modules.
const TYPE: u8 = 2;

/// A name the walked expression declares, and the namespaces it is in: a
/// `let` binds a value only, so the type or module of that name is still the
/// source module's (`let checks = checks::load();`).
struct Local {
    name: String,
    spaces: u8,
}

impl Local {
    fn new(ident: &syn::Ident, spaces: u8) -> Self {
        Self {
            name: ident.unraw().to_string(),
            spaces,
        }
    }
}

/// Whether `locals` declares `ident` in one of `spaces`.
fn is_local(locals: &[Local], ident: &syn::Ident, spaces: u8) -> bool {
    let ident = ident.unraw();
    locals
        .iter()
        .any(|local| local.spaces & spaces != 0 && ident == local.name.as_str())
}

/// The walker: the names of the source module, and the names in scope at the
/// node being walked (closure and `fn` parameters, `let`, match arms, `if let`
/// / `while let`, `for`, generic parameters, the items a block declares). Each
/// one ends with its own block, arm, branch or item.
pub(super) struct Walker<'a> {
    names: &'a mut Resolver,
    locals: Vec<Local>,
    /// The blocks around the node being walked that glob-import names nobody
    /// can list (`use self::inner::*;`): such a glob shadows the names of the
    /// source module, so a name under it is not re-rooted
    /// ([`Resolver::keep`]).
    shadowed: usize,
    /// The `mod`s a block declares around the node being walked: a module
    /// sees none of the names around it, only what it declares and imports,
    /// and reaches the source module by `super::` alone
    /// ([`Self::reroot_in_mod`]).
    mods: usize,
    /// Nothing can be imported around what is walked (a type outside any
    /// expression): a name the crate does not name is guessed
    /// ([`Resolver::reroot_or_guess`]).
    guess: bool,
}

/// Whether `path` starts at a root no glob import can shadow.
fn rooted(path: &syn::Path) -> bool {
    let head = path.segments.first().map(|head| head.ident.to_string());
    path.leading_colon.is_some()
        || matches!(head.as_deref(), Some("crate" | "self" | "super" | "Self"))
}

/// Whether the head of `path` is a crate (`std::..`, an `--extern` one) when
/// more follows it (`more`): it names the same item in every module, so no
/// glob import is read for it. A name alone is no crate.
fn crate_rooted(path: &syn::Path, more: bool) -> bool {
    let head = path.segments.first().filter(|_| more);
    head.is_some_and(|head| {
        let head = head.ident.unraw().to_string();
        matches!(head.as_str(), "std" | "core" | "alloc") || is_extern_crate(&head)
    })
}

impl<'a> Walker<'a> {
    /// A walker over an expression, which imports can be written around.
    pub const fn new(names: &'a mut Resolver) -> Self {
        Self {
            names,
            locals: Vec::new(),
            shadowed: 0,
            mods: 0,
            guess: false,
        }
    }

    /// A walker over a type outside any expression.
    pub const fn of_type(names: &'a mut Resolver) -> Self {
        let mut walker = Self::new(names);
        walker.guess = true;
        walker
    }

    /// Whether the first segment of `path` is a name in scope: a single name
    /// in the namespace it is used in, the head of a longer path as a type or
    /// module (`Local::get()`).
    fn bound(&self, path: &syn::Path, ns: Namespace) -> bool {
        let spaces = match ns {
            Namespace::Value if path.segments.len() == 1 => VALUE,
            _ => TYPE,
        };
        let head = path.segments.first();
        path.leading_colon.is_none()
            && head.is_some_and(|head| is_local(&self.locals, &head.ident, spaces))
    }

    /// `path` re-rooted unless the expression declares its head; `self` is the
    /// validated value. Whether it was re-rooted.
    fn reroot(&mut self, path: &mut syn::Path, ns: Namespace) -> bool {
        if self.mods > 0 {
            return self.reroot_in_mod(path, ns);
        }
        if path.is_ident("self") || self.bound(path, ns) {
            return false;
        }
        if self.guess {
            return self.names.reroot_or_guess(path, ns);
        }
        if self.shadowed > 0 && !rooted(path) {
            self.names.keep(path, ns);
            return false;
        }
        self.known(path, ns)
    }

    /// `path` re-rooted when the crate names it in the source module. A name
    /// it does not name stays as written (the prelude's, a name garde binds
    /// such as the context's), and only rustc can tell whether a glob import
    /// of the module that cannot be read supplies it: those are imported
    /// around the rule ([`Resolver::read_globs`]), where the name reads as it
    /// does in the source module. Nothing is guessed: the one external glob of
    /// a module is not what names `ctx`, `LIMIT` of a macro, or a prelude name
    /// this crate does not list.
    fn known(&mut self, path: &mut syn::Path, ns: Namespace) -> bool {
        let known = self.names.reroot(path, ns);
        if !known && !rooted(path) && !crate_rooted(path, path.segments.len() > 1) {
            self.names.read_globs();
        }
        known
    }

    /// A path inside a `mod` a block declares. Such a module sees nothing
    /// around it: its names are its own items and imports, written out with
    /// it, and stay as written. Only a `super::` that leaves every such `mod`
    /// names the source module (the parent of a block's `mod` is the module
    /// the block is in), which is `super` of nothing where the rule is
    /// emitted: `super::MAX` is the source module's `MAX`, one `super` more
    /// its parent's.
    fn reroot_in_mod(&mut self, path: &mut syn::Path, ns: Namespace) -> bool {
        let is_super = |segment: &&syn::PathSegment| segment.ident == "super";
        let supers = path.segments.iter().take_while(is_super).count();
        if path.leading_colon.is_some() || supers < self.mods {
            return false;
        }
        let this = syn::PathSegment::from(syn::Ident::new("self", Span::call_site()));
        let this = (supers == self.mods).then_some(this);
        let outside = path.segments.iter().skip(self.mods).cloned();
        let mut outside = syn::Path {
            leading_colon: None,
            segments: this.into_iter().chain(outside).collect(),
        };
        let rerooted = self.names.reroot(&mut outside, ns).then_some(outside);
        rerooted.is_some_and(|rerooted| {
            *path = rerooted;
            true
        })
    }

    /// A path with its optional `<T as Trait>::` qualifier: `T` (a type) and
    /// `Trait` (a type path) are re-rooted and the member kept (R81-SM4-L1: the
    /// call site cannot see the source's `super::T`). The generic arguments of
    /// every segment name types too (`Vec::<Wire>::new()`).
    fn qualified(&mut self, qself: &mut Option<syn::QSelf>, path: &mut syn::Path, ns: Namespace) {
        if let Some(qself) = qself {
            self.qualifier(qself, path);
        } else {
            self.reroot(path, ns);
        }
        for segment in &mut path.segments {
            self.visit_path_arguments_mut(&mut segment.arguments);
        }
    }

    /// The `<T as Trait>::` of [`Self::qualified`]: the trait is the path up to
    /// the qualifier's position, which moves with the re-rooted trait.
    fn qualifier(&mut self, qself: &mut syn::QSelf, path: &mut syn::Path) {
        self.visit_type_mut(&mut qself.ty);
        let mut segments: Vec<syn::PathSegment> =
            std::mem::take(&mut path.segments).into_iter().collect();
        let member = segments.split_off(qself.position);
        path.segments = segments.into_iter().collect();
        // `<T>::f` names no trait.
        if qself.position > 0 {
            self.reroot(path, Namespace::Type);
        }
        qself.position = path.segments.len();
        path.segments.extend(member);
    }

    /// The names `pat` binds are values in scope from here on.
    fn bind(&mut self, pat: &syn::Pat) {
        let bindings = pat_bindings(pat);
        self.locals
            .extend(bindings.iter().map(|ident| Local::new(ident, VALUE)));
    }

    /// The generic parameters of an item are in scope for all of it.
    fn declare(&mut self, generics: &syn::Generics) {
        self.locals
            .extend(generics.params.iter().filter_map(|param| match param {
                syn::GenericParam::Type(param) => Some(Local::new(&param.ident, TYPE)),
                syn::GenericParam::Const(param) => Some(Local::new(&param.ident, TYPE | VALUE)),
                syn::GenericParam::Lifetime(_) => None,
            }));
    }

    /// The identifier patterns of `pat` that name a constant, a unit struct or
    /// a variant of the source module become path patterns of that module
    /// ([`Resolver::pattern`]); the others bind. An identifier with a subpattern
    /// or a `ref` / `mut` binding is never a constant (its subpattern still is
    /// one: `x @ MAX`), and a name in scope (a block's `const`) is the local
    /// one. Inside a `mod` a block declares, a name is that module's own.
    fn constant_patterns(&mut self, pat: &mut syn::Pat) {
        if self.mods == 0 {
            ConstantPatterns(self.names, &self.locals, self.shadowed > 0).visit_pat_mut(pat);
        }
    }

    /// A block's `use` is written where the block is: its path resolves in the
    /// source module (`use self::inner::LIMIT;`, `use Kind::*;`), unless the
    /// block declares its head: `own`, the names this very `use` imports, are
    /// in scope too and are not what its path names (`use Wire;`). A name
    /// imported alone (`use limit as cap;`) keeps the name it is imported
    /// under.
    fn reroot_use(&mut self, tree: &mut syn::UseTree, own: &[Local]) {
        if let syn::UseTree::Group(group) = tree {
            for tree in &mut group.items {
                self.reroot_use(tree, own);
            }
            return;
        }
        let mut path = syn::Path {
            leading_colon: None,
            segments: Punctuated::new(),
        };
        let mut leaf = &*tree;
        while let syn::UseTree::Path(step) = leaf {
            path.segments.push(step.ident.clone().into());
            leaf = &step.tree;
        }
        let mut leaf = leaf.clone();
        let alone = path.segments.is_empty();
        if alone {
            let (ident, rename) = match &leaf {
                syn::UseTree::Rename(rename) => (rename.ident.clone(), rename.rename.clone()),
                syn::UseTree::Name(name) => (name.ident.clone(), name.ident.clone()),
                _ => return,
            };
            path.segments.push(ident.clone().into());
            leaf = syn::UseTree::Rename(syn::UseRename {
                ident,
                as_token: <syn::Token![as]>::default(),
                rename,
            });
        }
        let spaces = if alone { TYPE | VALUE } else { TYPE };
        let declared = |locals: &[Local]| {
            let head = path.segments[0].ident.unraw();
            let named = |local: &&Local| local.spaces & spaces != 0 && head == local.name.as_str();
            locals.iter().filter(named).count()
        };
        let found = if self.mods > 0 {
            self.reroot_in_mod(&mut path, Namespace::Type)
        } else {
            let mine = declared(&self.locals) == declared(own);
            let found = mine
                && (self.names.reroot(&mut path, Namespace::Type)
                    || (alone && self.names.reroot(&mut path, Namespace::Value)));
            // A head nobody names is read through the module's glob imports.
            if mine && !found && !rooted(&path) && !crate_rooted(&path, !alone) {
                self.names.read_globs();
            }
            found
        };
        if !found {
            return;
        }
        if alone
            && let (Some(last), syn::UseTree::Rename(rename)) = (path.segments.pop(), &mut leaf)
        {
            rename.ident = last.ident;
        }
        *tree = path.segments.iter().rev().fold(leaf, |tree, segment| {
            syn::UseTree::Path(syn::UsePath {
                ident: segment.ident.clone(),
                colon2_token: <syn::Token![::]>::default(),
                tree: Box::new(tree),
            })
        });
    }

    /// A macro argument: a `name = value` format argument keeps its name (a
    /// format argument, not a path of the source module) and re-roots its value.
    fn visit_macro_arg(&mut self, arg: &mut syn::Expr) {
        match arg {
            syn::Expr::Assign(assign) if ident_of(&assign.left).is_some() => {
                self.visit_expr_mut(&mut assign.right);
            }
            _ => self.visit_expr_mut(arg),
        }
    }

    /// `matches!(scrutinee, pattern if guard)`: the pattern's names bind in the
    /// guard only, and the guard is walked (a plain argument list does not
    /// parse a guard). `false` when the arguments are not that shape.
    fn matches_macro(&mut self, mac: &mut syn::Macro) -> bool {
        let Ok((mut scrutinee, mut pat, mut guard)) =
            syn::parse::Parser::parse2(matches_args, mac.tokens.clone())
        else {
            return false;
        };
        self.visit_expr_mut(&mut scrutinee);
        self.constant_patterns(&mut pat);
        let depth = self.locals.len();
        self.visit_pat_mut(&mut pat);
        self.bind(&pat);
        if let Some(guard) = guard.as_mut() {
            self.visit_expr_mut(guard);
        }
        self.locals.truncate(depth);
        let guard = guard.map(|guard| quote!(if #guard));
        mac.tokens = quote!(#scrutinee, #pat #guard);
        true
    }
}

/// The [`Walker::constant_patterns`] walker: the names of the source module,
/// the names in scope, and whether a block's glob import shadows the module.
struct ConstantPatterns<'a>(&'a mut Resolver, &'a [Local], bool);

impl VisitMut for ConstantPatterns<'_> {
    fn visit_pat_mut(&mut self, pat: &mut syn::Pat) {
        if let syn::Pat::Ident(ident) = pat
            && ident.by_ref.is_none()
            && ident.mutability.is_none()
            && ident.subpat.is_none()
            && !is_local(self.1, &ident.ident, VALUE)
            && let Some(path) = self.0.pattern(&ident.ident, self.2)
        {
            *pat = syn::Pat::Path(syn::PatPath {
                attrs: ident.attrs.clone(),
                qself: None,
                path,
            });
            return;
        }
        visit_mut::visit_pat_mut(self, pat);
    }

    /// A shorthand field (`Limits { MAX }`) that is a constant is written in
    /// full: a path is no shorthand.
    fn visit_field_pat_mut(&mut self, field: &mut syn::FieldPat) {
        visit_mut::visit_field_pat_mut(self, field);
        if !matches!(*field.pat, syn::Pat::Ident(_)) {
            field.colon_token.get_or_insert_default();
        }
    }

    /// The patterns inside an expression of the pattern (a range bound's
    /// block) are the main walker's, with their own scope.
    fn visit_expr_mut(&mut self, _expr: &mut syn::Expr) {}
}

/// The identifiers `pat` binds, however nested the pattern is (tuple-struct,
/// struct, slice, or-patterns). Only the identifiers
/// [`Walker::constant_patterns`] left as they are bind: a constant, unit
/// struct or variant pattern is a path by then. The expressions of the pattern
/// name no binding.
fn pat_bindings(pat: &syn::Pat) -> Vec<&syn::Ident> {
    struct Binders<'ast>(Vec<&'ast syn::Ident>);

    impl<'ast> syn::visit::Visit<'ast> for Binders<'ast> {
        fn visit_pat_ident(&mut self, pat: &'ast syn::PatIdent) {
            self.0.push(&pat.ident);
            syn::visit::visit_pat_ident(self, pat);
        }

        fn visit_expr(&mut self, _expr: &'ast syn::Expr) {}
    }

    let mut binders = Binders(Vec::new());
    syn::visit::Visit::visit_pat(&mut binders, pat);
    binders.0
}

/// The names a block declares: the ones that can be listed, and whether a
/// glob import brings in more (`opaque`).
#[derive(Default)]
struct BlockNames {
    locals: Vec<Local>,
    opaque: bool,
}

/// The names the items of `stmts` declare, and the names its `use` items
/// import: items are visible in their whole block, before their declaration.
fn item_names(stmts: &[syn::Stmt]) -> BlockNames {
    let mut names = BlockNames::default();
    for stmt in stmts {
        let syn::Stmt::Item(item) = stmt else {
            continue;
        };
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
                use_names(&item.tree, None, false, stmts, &mut names);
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
fn use_names<'ast>(
    tree: &'ast syn::UseTree,
    parent: Option<&'ast syn::Ident>,
    first: bool,
    stmts: &'ast [syn::Stmt],
    names: &mut BlockNames,
) {
    let both = TYPE | VALUE;
    match tree {
        syn::UseTree::Path(path) => use_names(
            &path.tree,
            Some(&path.ident),
            parent.is_none(),
            stmts,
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
            let variants = block_enum.flat_map(|parent| block_variants(stmts, parent));
            names.locals.extend(variants);
            names.opaque |= names.locals.len() == listed;
        }
        syn::UseTree::Group(group) => group
            .items
            .iter()
            .for_each(|tree| use_names(tree, parent, first, stmts, names)),
    }
}

/// The variants of the enum `name` that `stmts` declares.
fn block_variants<'ast>(
    stmts: &'ast [syn::Stmt],
    name: &'ast syn::Ident,
) -> impl Iterator<Item = Local> + 'ast {
    stmts
        .iter()
        .filter_map(move |stmt| match stmt {
            syn::Stmt::Item(syn::Item::Enum(item)) if item.ident == *name => Some(&item.variants),
            _ => None,
        })
        .flatten()
        .map(|variant| Local::new(&variant.ident, TYPE | VALUE))
}

/// The generic parameters an item declares for its fields, methods or body
/// (a `fn` declares its own with its signature).
const fn item_generics(item: &syn::Item) -> Option<&syn::Generics> {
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

impl VisitMut for Walker<'_> {
    fn visit_expr_mut(&mut self, expr: &mut syn::Expr) {
        match expr {
            syn::Expr::Path(path) => {
                self.qualified(&mut path.qself, &mut path.path, Namespace::Value);
            }
            // The body names the source module's constants like any other
            // expression (`|v| v.len() <= MAX`); the parameters shadow the
            // names they bind for the body only.
            syn::Expr::Closure(closure) => {
                let depth = self.locals.len();
                for input in &mut closure.inputs {
                    self.constant_patterns(input);
                    self.bind(input);
                }
                visit_mut::visit_expr_closure_mut(self, closure);
                self.locals.truncate(depth);
            }
            _ => visit_mut::visit_expr_mut(self, expr),
        }
    }

    /// A path pattern (`Kind::Low`, `<T as Limits>::MAX`): an expression path
    /// is re-rooted in [`Self::visit_expr_mut`].
    fn visit_expr_path_mut(&mut self, path: &mut syn::ExprPath) {
        self.qualified(&mut path.qself, &mut path.path, Namespace::Value);
    }

    /// A struct literal names a type or a variant; its field names are no
    /// paths.
    fn visit_expr_struct_mut(&mut self, node: &mut syn::ExprStruct) {
        self.qualified(&mut node.qself, &mut node.path, Namespace::Type);
        for field in &mut node.fields {
            self.visit_expr_mut(&mut field.expr);
            // A shorthand field (`Limits { MAX }`) that is a path now is
            // written in full.
            if !matches!(&field.expr, syn::Expr::Path(path) if path.path.get_ident().is_some()) {
                field.colon_token.get_or_insert_default();
            }
        }
        if let Some(rest) = &mut node.rest {
            self.visit_expr_mut(rest);
        }
    }

    /// A tuple-struct pattern names a constructor, a value: the variant a glob
    /// import brings in, not the braced struct of that name (`Circle(c)` with
    /// `struct Circle { .. }` beside `enum Shape { Circle(Circle) }`).
    fn visit_pat_tuple_struct_mut(&mut self, node: &mut syn::PatTupleStruct) {
        self.qualified(&mut node.qself, &mut node.path, Namespace::Value);
        for elem in &mut node.elems {
            self.visit_pat_mut(elem);
        }
    }

    fn visit_pat_struct_mut(&mut self, node: &mut syn::PatStruct) {
        self.qualified(&mut node.qself, &mut node.path, Namespace::Type);
        for field in &mut node.fields {
            self.visit_pat_mut(&mut field.pat);
        }
    }

    /// A type in the expression (`x as Wire`, `collect::<Vec<Wire>>()`) names a
    /// type of the source module like a type of a field does, unless a block
    /// of the expression declares it.
    fn visit_type_path_mut(&mut self, node: &mut syn::TypePath) {
        self.qualified(&mut node.qself, &mut node.path, Namespace::Type);
    }

    /// Any other path names a trait (`dyn Check`, `impl Check for Local`, a
    /// bound).
    fn visit_path_mut(&mut self, path: &mut syn::Path) {
        self.reroot(path, Namespace::Type);
        visit_mut::visit_path_mut(self, path);
    }

    /// An attribute (`#[allow(..)]`, `#[inline]`) names no item of the module.
    fn visit_attribute_mut(&mut self, _attr: &mut syn::Attribute) {}

    /// `pub(super)` on an item of a block is not a path to re-root.
    fn visit_visibility_mut(&mut self, _vis: &mut syn::Visibility) {}

    /// A generic argument that is a single name parses as a type: a constant
    /// of the source module (`Buf::<MAX>`) is re-rooted as the value it is.
    fn visit_generic_argument_mut(&mut self, argument: &mut syn::GenericArgument) {
        if self.mods == 0
            && let syn::GenericArgument::Type(syn::Type::Path(ty)) = argument
            && ty.qself.is_none()
            && let Some(ident) = ty.path.get_ident()
            && !is_local(&self.locals, ident, TYPE | VALUE)
            && let Some(path) = self.names.const_argument(ident)
        {
            // Under a block's glob import the name stays, a type or a value.
            if self.shadowed > 0 {
                self.names.keep(&ty.path, Namespace::Value);
                return;
            }
            *argument = syn::GenericArgument::Const(syn::Expr::Path(syn::ExprPath {
                attrs: Vec::new(),
                qself: None,
                path,
            }));
            return;
        }
        visit_mut::visit_generic_argument_mut(self, argument);
    }

    /// A `let` binds its names for the rest of its block: its initialiser (and
    /// `else`) still sees the outer names. The items the block declares are in
    /// scope for all of it.
    fn visit_block_mut(&mut self, block: &mut syn::Block) {
        let depth = self.locals.len();
        let names = item_names(&block.stmts);
        self.locals.extend(names.locals);
        self.shadowed += usize::from(names.opaque);
        for stmt in &mut block.stmts {
            if let syn::Stmt::Local(local) = stmt {
                self.constant_patterns(&mut local.pat);
                visit_mut::visit_local_mut(self, local);
                self.bind(&local.pat);
            } else {
                visit_mut::visit_stmt_mut(self, stmt);
            }
        }
        self.shadowed -= usize::from(names.opaque);
        self.locals.truncate(depth);
    }

    /// An item's generic parameters, and a `fn`'s parameters, are in scope in
    /// that item only.
    fn visit_item_mut(&mut self, item: &mut syn::Item) {
        let depth = self.locals.len();
        if let syn::Item::Use(item) = item {
            if item.leading_colon.is_none() {
                let mut own = BlockNames::default();
                use_names(&item.tree, None, false, &[], &mut own);
                self.reroot_use(&mut item.tree, &own.locals);
            }
            return;
        }
        if let Some(generics) = item_generics(item) {
            self.declare(generics);
        }
        let module = usize::from(matches!(item, syn::Item::Mod(_)));
        self.mods += module;
        visit_mut::visit_item_mut(self, item);
        self.mods -= module;
        self.locals.truncate(depth);
    }

    fn visit_impl_item_mut(&mut self, item: &mut syn::ImplItem) {
        let depth = self.locals.len();
        visit_mut::visit_impl_item_mut(self, item);
        self.locals.truncate(depth);
    }

    fn visit_trait_item_mut(&mut self, item: &mut syn::TraitItem) {
        let depth = self.locals.len();
        visit_mut::visit_trait_item_mut(self, item);
        self.locals.truncate(depth);
    }

    /// The generic parameters and the parameters of a `fn` (an item, a method
    /// of an `impl` or a `trait`): the item that holds the signature ends
    /// their scope.
    fn visit_signature_mut(&mut self, signature: &mut syn::Signature) {
        self.declare(&signature.generics);
        for input in &mut signature.inputs {
            if let syn::FnArg::Typed(typed) = input {
                self.constant_patterns(&mut typed.pat);
                self.bind(&typed.pat);
            }
        }
        visit_mut::visit_signature_mut(self, signature);
    }

    /// A match arm's pattern binds its names for its guard and body only.
    fn visit_arm_mut(&mut self, arm: &mut syn::Arm) {
        let depth = self.locals.len();
        self.constant_patterns(&mut arm.pat);
        self.bind(&arm.pat);
        visit_mut::visit_arm_mut(self, arm);
        self.locals.truncate(depth);
    }

    /// An `if let` binds its names in the then-branch only (`else` does not see
    /// them).
    fn visit_expr_if_mut(&mut self, expr: &mut syn::ExprIf) {
        let depth = self.locals.len();
        self.visit_expr_mut(&mut expr.cond);
        self.visit_block_mut(&mut expr.then_branch);
        self.locals.truncate(depth);
        if let Some((_, else_branch)) = &mut expr.else_branch {
            self.visit_expr_mut(else_branch);
        }
    }

    /// The names of a `let` condition, after its scrutinee (the `if` / `while`
    /// that holds it scopes them).
    fn visit_expr_let_mut(&mut self, expr: &mut syn::ExprLet) {
        self.constant_patterns(&mut expr.pat);
        visit_mut::visit_expr_let_mut(self, expr);
        self.bind(&expr.pat);
    }

    /// A `while let` binds its names in its body only.
    fn visit_expr_while_mut(&mut self, expr: &mut syn::ExprWhile) {
        let depth = self.locals.len();
        self.visit_expr_mut(&mut expr.cond);
        self.visit_block_mut(&mut expr.body);
        self.locals.truncate(depth);
    }

    /// A `for` pattern binds its names in the body only (the iterated
    /// expression does not see them).
    fn visit_expr_for_loop_mut(&mut self, expr: &mut syn::ExprForLoop) {
        self.visit_expr_mut(&mut expr.expr);
        let depth = self.locals.len();
        self.constant_patterns(&mut expr.pat);
        self.visit_pat_mut(&mut expr.pat);
        self.bind(&expr.pat);
        self.visit_block_mut(&mut expr.body);
        self.locals.truncate(depth);
    }

    /// A macro's argument tokens are not visited by syn's default walker, so
    /// `vec![MAX_NAME]` / `format!("{}", PREFIX)` kept a bare const name the
    /// call site cannot resolve (R84-SM2B-L1). The arguments are re-rooted
    /// when they parse as a comma list (`vec![a, b]`, `format!(..)`) or as
    /// an array repeat (`vec![x; n]`); `matches!` is walked as its pattern and
    /// guard; other tokens stay as written.
    fn visit_macro_mut(&mut self, mac: &mut syn::Macro) {
        let name = mac
            .path
            .segments
            .last()
            .map_or_else(String::new, |segment| segment.ident.to_string());
        if NON_EXPRESSION_MACROS.contains(&name.as_str()) {
            return;
        }
        if name == "matches" && self.matches_macro(mac) {
            return;
        }
        let list = syn::parse::Parser::parse2(
            Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated,
            mac.tokens.clone(),
        );
        if let Ok(mut args) = list {
            let captures = format_captures(&name, &args);
            let mut named: Vec<String> = args.iter().filter_map(named_arg).collect();
            for arg in &mut args {
                self.visit_macro_arg(arg);
            }
            // `format!("{MAX_NAME}")` names its constant inside the literal: the
            // capture becomes an explicit `MAX_NAME = <re-rooted path>` argument
            // (the literal stays as written). A capture of a name in scope is
            // that local, and under a block's glob import the capture stays, as
            // does one the crate does not name (read like any such name) and
            // any capture inside a `mod` a block declares.
            for capture in captures {
                let ident = syn::Ident::new(&capture, Span::call_site());
                let local = is_local(&self.locals, &ident, VALUE);
                if named.contains(&capture) || local || self.mods > 0 {
                    continue;
                }
                if self.shadowed > 0 {
                    self.names.keep(&ident.into(), Namespace::Value);
                } else if let Some(target) = self.names.value(&ident) {
                    args.push(syn::parse_quote!(#ident = #target));
                    named.push(capture);
                } else {
                    self.names.read_globs();
                }
            }
            mac.tokens = args.to_token_stream();
            return;
        }
        let repeat = syn::parse::Parser::parse2(
            |input: syn::parse::ParseStream<'_>| {
                let value: syn::Expr = input.parse()?;
                input.parse::<syn::Token![;]>()?;
                let count: syn::Expr = input.parse()?;
                Ok((value, count))
            },
            mac.tokens.clone(),
        );
        if let Ok((mut value, mut count)) = repeat {
            self.visit_expr_mut(&mut value);
            self.visit_expr_mut(&mut count);
            mac.tokens = quote!(#value ; #count);
        }
    }
}

/// The arguments of `matches!`: a scrutinee, a pattern (with its leading and
/// `|` alternatives) and an optional `if` guard.
fn matches_args(
    input: syn::parse::ParseStream<'_>,
) -> syn::Result<(syn::Expr, syn::Pat, Option<syn::Expr>)> {
    let scrutinee: syn::Expr = input.parse()?;
    input.parse::<syn::Token![,]>()?;
    let pat = syn::Pat::parse_multi_with_leading_vert(input)?;
    let guard = input
        .parse::<Option<syn::Token![if]>>()?
        .map(|_| input.parse::<syn::Expr>())
        .transpose()?;
    input.parse::<Option<syn::Token![,]>>()?;
    Ok((scrutinee, pat, guard))
}

/// Macros whose arguments are not expressions of the source module: their
/// tokens are kept, since re-rooting a name would change what they produce
/// (`stringify!(MAX)` is the text `"MAX"`).
const NON_EXPRESSION_MACROS: &[&str] = &[
    "stringify",
    "concat",
    "env",
    "option_env",
    "include",
    "include_str",
    "include_bytes",
    "file",
    "module_path",
    "line",
    "column",
    "cfg",
    "compile_error",
    "macro_rules",
];

/// `expr` in a block that starts with `imports` ([`Resolver::take_imports`]):
/// the names of the source module rustc has to read itself where the rule is
/// emitted (`Less`, with `use std::cmp::Ordering::*;`, is a variant there and
/// a catch-all binding in the DTO's module). The block stands where the
/// expression stood, so a closure's parameters and their types read the
/// imports too, as they read the source module's.
pub(super) fn import_around(expr: &mut syn::Expr, imports: &Imports) {
    let Imports { outer, inner } = imports;
    *expr = if inner.is_empty() {
        syn::parse_quote!({ #outer #expr })
    } else {
        syn::parse_quote!({ #outer { #inner #expr } })
    };
}
