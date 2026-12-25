//! The walk over one expression, type or pattern of a `#[garde(..)]` rule:
//! every path the source module names is re-rooted there, and every name the
//! expression itself declares (a binding, an item of a block) is left alone.

use crate::gather::Gather as _;
use proc_macro2::Span;
use quote::{ToTokens, quote};
use syn::ext::IdentExt;
use syn::punctuated::Punctuated;

use super::super::file_lookup::is_extern_crate;
use super::super::module_scope::Namespace;
use super::format::{format_captures, ident_of, named_arg};
use super::resolve::{Imports, Resolver};
use super::scope::{
    BlockNames, Local, TYPE, VALUE, block_items, globs_out, is_local, item_generics, item_names,
    pat_bindings, use_names,
};
use crate::tree_walk::{NodeMut, Rewriter, walk_mut};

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
    /// The innermost of those `mod`s glob-imports the source module (`use
    /// super::*;`): the names it does not declare are read as the source
    /// module's ([`Self::visit_block_mod`]).
    open: bool,
    /// Nothing can be imported around what is walked (a type outside any
    /// expression): a name the crate does not name is guessed
    /// ([`Resolver::reroot_or_guess`]).
    guess: bool,
    /// The second walk over an expression that reads names garde binds and
    /// needs imports around it ([`Self::reborrowing`]): nothing is re-rooted.
    reborrow: bool,
}

/// Whether `path` starts at a root no glob import can shadow.
fn rooted(path: &syn::Path) -> bool {
    let head = path.segments.first().map(|head| head.ident.to_string());
    path.leading_colon.is_some()
        || matches!(head.as_deref(), Some("crate" | "self" | "super" | "Self"))
}

/// Whether the head of `path` is a crate (`std::..`, an `--extern` one) when
/// more follows it (`more`): it names the same item in every module, so no
/// glob import is read for it. A name alone is no crate, and neither is
/// `alloc` unless it is linked by that name: without an `extern crate alloc;`
/// it is a module a glob import supplies (`use std::*;`).
fn crate_rooted(path: &syn::Path, more: bool) -> bool {
    let head = path.segments.first().filter(|_| more);
    head.is_some_and(|head| {
        let head = head.ident.unraw().to_string();
        matches!(head.as_str(), "std" | "core") || is_extern_crate(&head)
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
            open: false,
            guess: false,
            reborrow: false,
        }
    }

    /// A walker over an expression already walked, whose imports
    /// ([`import_around`]) bind again the names garde binds that it reads.
    /// Those bindings end with the block of the imports, and a closure that
    /// reads one as it is (`check(v, ctx)`, `"{ctx}"`) borrows the binding
    /// itself, which it then outlives (E0597; `ctx.max` borrows what the
    /// binding refers to). Every such name is a reference: each read becomes
    /// `(&*name)`, the same reference, borrowed from what it refers to. A
    /// name under a block's glob import, which may be that import's, stays.
    pub const fn reborrowing(names: &'a mut Resolver) -> Self {
        let mut walker = Self::new(names);
        walker.reborrow = true;
        walker
    }

    /// Whether the value `ident` is a name garde binds around the rule
    /// ([`Resolver::local`], which the first walk tells of each one it reads).
    fn garde_binds(&mut self, ident: &syn::Ident) -> bool {
        if self.reborrow {
            self.names.binds(ident)
        } else {
            self.names.local(ident)
        }
    }

    /// Whether the second walk reads the expression `path` as a name garde
    /// binds.
    fn reborrows(&self, path: &syn::ExprPath) -> bool {
        let ident = path.path.get_ident().filter(|_| path.qself.is_none());
        let unshadowed = self.reborrow && self.mods == 0 && self.shadowed == 0;
        unshadowed
            && ident.is_some_and(|ident| {
                !self.bound(&path.path, Namespace::Value) && self.names.binds(ident)
            })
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
        if self.reborrow {
            return false;
        }
        if self.sealed(path) {
            return self.reroot_in_mod(path, ns);
        }
        if path.is_ident("self") || self.bound(path, ns) {
            return false;
        }
        // A value garde binds around the rule (the context, a sibling field)
        // is that binding, whatever the source module names. A `mod` sees no
        // binding.
        if self.mods == 0
            && ns == Namespace::Value
            && let Some(ident) = path.get_ident()
            && self.garde_binds(ident)
        {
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

    /// Whether `path` is read by [`Self::reroot_in_mod`]: any path inside a
    /// `mod` a block declares, unless that `mod` glob-imports the source
    /// module and the path starts at a name (which that import may supply).
    fn sealed(&self, path: &syn::Path) -> bool {
        self.mods > 0 && (!self.open || rooted(path))
    }

    /// Whether a name alone is read as the source module names it: outside
    /// every `mod` a block declares, or in one that glob-imports the source
    /// module.
    const fn reads_source(&self) -> bool {
        !self.reborrow && (self.mods == 0 || self.open)
    }

    /// A `mod` a block declares. It sees nothing around it: not the names of
    /// the rule's blocks, not what garde binds, not what is imported around
    /// the rule. One that glob-imports the source module (`use super::*;`)
    /// reads every name it does not declare as that module names it, private
    /// items and imports included, which the same glob import does not bring
    /// where the rule is emitted: its body is walked like the rule itself,
    /// with the names it declares in scope, and what such a walk imports
    /// around a rule is imported into the `mod`, with every glob import of
    /// the source module that cannot be read.
    fn visit_block_mod(&mut self, module: &mut syn::ItemMod) {
        let Some((_, items)) = module.content.as_mut().filter(|_| !self.reborrow) else {
            return;
        };
        self.mods += 1;
        let depth = self.mods;
        let leaves = |item: &syn::Item| matches!(item, syn::Item::Use(item) if item.leading_colon.is_none() && globs_out(&item.tree, depth));
        let open = items.iter().any(leaves);
        let declared = open.then(|| item_names(&items.iter().into_list()).locals);
        let locals = std::mem::replace(&mut self.locals, declared.unwrap_or_default());
        let shadowed = std::mem::take(&mut self.shadowed);
        let around = open.then(|| self.names.enter_mod());
        let was_open = std::mem::replace(&mut self.open, open);
        for item in items.iter_mut() {
            self.item(item);
        }
        if let Some(around) = around {
            let imports = self.names.leave_mod(around);
            let imports: syn::File = syn::parse_quote!(#imports);
            items.extend(imports.items);
        }
        (self.locals, self.shadowed, self.open) = (locals, shadowed, was_open);
        self.mods -= 1;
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
            walk_mut(self, NodeMut::PathArguments(&mut segment.arguments));
        }
    }

    /// The `<T as Trait>::` of [`Self::qualified`]: the trait is the path up to
    /// the qualifier's position, which moves with the re-rooted trait.
    fn qualifier(&mut self, qself: &mut syn::QSelf, path: &mut syn::Path) {
        self.rewrite(NodeMut::Type(&mut qself.ty));
        let mut segments: Vec<syn::PathSegment> =
            std::mem::take(&mut path.segments).into_iter().into_list();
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
    /// one. Inside a `mod` a block declares, a name is that module's own, unless
    /// the `mod` glob-imports the source module.
    fn constant_patterns(&mut self, pat: &mut syn::Pat) {
        if self.reads_source() {
            ConstantPatterns(self.names, &self.locals, self.shadowed > 0)
                .rewrite(NodeMut::Pat(pat));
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
        let found = if self.sealed(&path) {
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
                self.expr(&mut assign.right);
            }
            _ => self.expr(arg),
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
        self.expr(&mut scrutinee);
        self.constant_patterns(&mut pat);
        let depth = self.locals.len();
        self.pat(&mut pat);
        self.bind(&pat);
        if let Some(guard) = guard.as_mut() {
            self.expr(guard);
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

impl Rewriter for ConstantPatterns<'_> {
    fn rewrite(&mut self, node: NodeMut<'_>) {
        match node {
            NodeMut::Pat(pat) => {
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
                walk_mut(self, NodeMut::Pat(pat));
            }
            // A shorthand field (`Limits { MAX }`) that is a constant is written in
            // full: a path is no shorthand.
            NodeMut::FieldPat(field) => {
                walk_mut(self, NodeMut::FieldPat(field));
                if !matches!(*field.pat, syn::Pat::Ident(_)) {
                    field.colon_token.get_or_insert_default();
                }
            }
            // The patterns inside an expression of the pattern (a range bound's
            // block) are the main walker's, with their own scope.
            NodeMut::Expr(_) => {}
            node => walk_mut(self, node),
        }
    }
}

impl Rewriter for Walker<'_> {
    fn rewrite(&mut self, node: NodeMut<'_>) {
        match node {
            NodeMut::Expr(expr) => self.expr(expr),
            // A path pattern (`Kind::Low`, `<T as Limits>::MAX`): an expression path
            // is re-rooted in [`Self::expr`].
            NodeMut::ExprPath(path) => {
                self.qualified(&mut path.qself, &mut path.path, Namespace::Value);
            }
            NodeMut::Pat(pat) => self.pat(pat),
            // A type in the expression (`x as Wire`, `collect::<Vec<Wire>>()`) names a
            // type of the source module like a type of a field does, unless a block
            // of the expression declares it.
            NodeMut::Type(syn::Type::Path(ty)) => {
                self.qualified(&mut ty.qself, &mut ty.path, Namespace::Type);
            }
            // Any other path names a trait (`dyn Check`, `impl Check for Local`, a
            // bound).
            NodeMut::Path(path) => {
                self.reroot(path, Namespace::Type);
                walk_mut(self, NodeMut::Path(path));
            }
            // An attribute (`#[allow(..)]`, `#[inline]`) names no item of the module,
            // and `pub(super)` on an item of a block is not a path to re-root.
            NodeMut::Attribute(_) | NodeMut::Visibility(_) => {}
            NodeMut::GenericArgument(argument) => self.generic_argument(argument),
            NodeMut::Block(block) => self.block(block),
            NodeMut::Item(item) => self.item(item),
            // What a method declares ([`Self::signature`]) is in scope in it only.
            node @ (NodeMut::ImplItem(_) | NodeMut::TraitItem(_)) => {
                let depth = self.locals.len();
                walk_mut(self, node);
                self.locals.truncate(depth);
            }
            NodeMut::Signature(signature) => self.signature(signature),
            // A match arm's pattern binds its names for its guard and body only.
            NodeMut::Arm(arm) => {
                let depth = self.locals.len();
                self.constant_patterns(&mut arm.pat);
                self.bind(&arm.pat);
                walk_mut(self, NodeMut::Arm(arm));
                self.locals.truncate(depth);
            }
            NodeMut::Macro(mac) => self.macro_tokens(mac),
            node => walk_mut(self, node),
        }
    }
}

impl Walker<'_> {
    fn expr(&mut self, expr: &mut syn::Expr) {
        match expr {
            syn::Expr::Path(path) => {
                self.qualified(&mut path.qself, &mut path.path, Namespace::Value);
                if self.reborrows(path) {
                    let name = &path.path;
                    *expr = syn::parse_quote!((&*#name));
                }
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
                walk_mut(self, NodeMut::Expr(expr));
                self.locals.truncate(depth);
            }
            syn::Expr::Struct(literal) => self.expr_struct(literal),
            // An `if let` binds its names in the then-branch only (`else` does not see
            // them).
            syn::Expr::If(expr) => {
                let depth = self.locals.len();
                self.expr(&mut expr.cond);
                self.block(&mut expr.then_branch);
                self.locals.truncate(depth);
                if let Some((_, else_branch)) = &mut expr.else_branch {
                    self.expr(else_branch);
                }
            }
            // The names of a `let` condition, after its scrutinee (the `if` / `while`
            // that holds it scopes them).
            syn::Expr::Let(condition) => {
                self.constant_patterns(&mut condition.pat);
                self.pat(&mut condition.pat);
                self.expr(&mut condition.expr);
                self.bind(&condition.pat);
            }
            // A `while let` binds its names in its body only.
            syn::Expr::While(expr) => {
                let depth = self.locals.len();
                self.expr(&mut expr.cond);
                self.block(&mut expr.body);
                self.locals.truncate(depth);
            }
            // A `for` pattern binds its names in the body only (the iterated
            // expression does not see them).
            syn::Expr::ForLoop(expr) => {
                self.expr(&mut expr.expr);
                let depth = self.locals.len();
                self.constant_patterns(&mut expr.pat);
                self.pat(&mut expr.pat);
                self.bind(&expr.pat);
                self.block(&mut expr.body);
                self.locals.truncate(depth);
            }
            _ => walk_mut(self, NodeMut::Expr(expr)),
        }
    }

    /// A struct literal names a type or a variant; its field names are no
    /// paths.
    fn expr_struct(&mut self, node: &mut syn::ExprStruct) {
        self.qualified(&mut node.qself, &mut node.path, Namespace::Type);
        for field in &mut node.fields {
            self.expr(&mut field.expr);
            // A shorthand field (`Limits { MAX }`) that is a path now is
            // written in full.
            if !matches!(&field.expr, syn::Expr::Path(path) if path.path.get_ident().is_some()) {
                field.colon_token.get_or_insert_default();
            }
        }
        if let Some(rest) = &mut node.rest {
            self.expr(rest);
        }
    }

    fn pat(&mut self, pat: &mut syn::Pat) {
        match pat {
            // A tuple-struct pattern names a constructor, a value: the variant a glob
            // import brings in, not the braced struct of that name (`Circle(c)` with
            // `struct Circle { .. }` beside `enum Shape { Circle(Circle) }`).
            syn::Pat::TupleStruct(node) => {
                self.qualified(&mut node.qself, &mut node.path, Namespace::Value);
                for elem in &mut node.elems {
                    self.pat(elem);
                }
            }
            syn::Pat::Struct(node) => {
                self.qualified(&mut node.qself, &mut node.path, Namespace::Type);
                for field in &mut node.fields {
                    self.pat(&mut field.pat);
                }
            }
            _ => walk_mut(self, NodeMut::Pat(pat)),
        }
    }

    /// A generic argument that is a single name parses as a type: a constant
    /// of the source module (`Buf::<MAX>`) is re-rooted as the value it is.
    fn generic_argument(&mut self, argument: &mut syn::GenericArgument) {
        if self.reads_source()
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
        walk_mut(self, NodeMut::GenericArgument(argument));
    }

    /// A `let` binds its names for the rest of its block: its initialiser (and
    /// `else`) still sees the outer names. The items the block declares are in
    /// scope for all of it.
    fn block(&mut self, block: &mut syn::Block) {
        let depth = self.locals.len();
        let names = item_names(&block_items(&block.stmts));
        self.locals.extend(names.locals);
        self.shadowed += usize::from(names.opaque);
        for stmt in &mut block.stmts {
            if let syn::Stmt::Local(local) = stmt {
                self.constant_patterns(&mut local.pat);
            }
            walk_mut(self, NodeMut::Stmt(stmt));
            if let syn::Stmt::Local(local) = stmt {
                self.bind(&local.pat);
            }
        }
        self.shadowed -= usize::from(names.opaque);
        self.locals.truncate(depth);
    }

    /// An item's generic parameters, and a `fn`'s parameters, are in scope in
    /// that item only.
    fn item(&mut self, item: &mut syn::Item) {
        let depth = self.locals.len();
        if let syn::Item::Use(item) = item {
            if item.leading_colon.is_none() && !self.reborrow {
                let mut own = BlockNames::default();
                use_names(&item.tree, None, false, &[], &mut own);
                self.reroot_use(&mut item.tree, &own.locals);
            }
            return;
        }
        if let Some(generics) = item_generics(item) {
            self.declare(generics);
        }
        if let syn::Item::Mod(module) = item {
            self.visit_block_mod(module);
            return;
        }
        walk_mut(self, NodeMut::Item(item));
        self.locals.truncate(depth);
    }

    /// The generic parameters and the parameters of a `fn` (an item, a method
    /// of an `impl` or a `trait`): the item that holds the signature ends
    /// their scope.
    fn signature(&mut self, signature: &mut syn::Signature) {
        self.declare(&signature.generics);
        for input in &mut signature.inputs {
            if let syn::FnArg::Typed(typed) = input {
                self.constant_patterns(&mut typed.pat);
                self.bind(&typed.pat);
            }
        }
        walk_mut(self, NodeMut::Signature(signature));
    }

    /// A macro's argument tokens are not visited by syn's default walker, so
    /// `vec![MAX_NAME]` / `format!("{}", PREFIX)` kept a bare const name the
    /// call site cannot resolve (R84-SM2B-L1). The arguments are re-rooted
    /// when they parse as a comma list (`vec![a, b]`, `format!(..)`) or as
    /// an array repeat (`vec![x; n]`); `matches!` is walked as its pattern and
    /// guard; other tokens stay as written.
    fn macro_tokens(&mut self, mac: &mut syn::Macro) {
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
            let mut named: Vec<String> = args.iter().filter_map(named_arg).into_list();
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
                if named.contains(&capture) || local {
                    continue;
                }
                // What garde binds is captured as written (no `mod` sees it),
                // and on the second walk by an argument of its name.
                if self.mods == 0 && self.garde_binds(&ident) {
                    if self.reborrow && self.shadowed == 0 {
                        args.push(syn::parse_quote!(#ident = (&*#ident)));
                        named.push(capture);
                    }
                    continue;
                }
                if !self.reads_source() {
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
            self.expr(&mut value);
            self.expr(&mut count);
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
///
/// A glob import of a block shadows what is bound outside the block, which a
/// glob import of a module does not: the names garde binds that the
/// expression reads (`bound`: the context, a sibling field) are kept in a
/// tuple before the imports and bound again after them, where a `let` shadows
/// every import of its block.
pub(super) fn import_around(expr: &mut syn::Expr, imports: &Imports) {
    let Imports {
        outer,
        inner,
        bound,
    } = imports;
    let again = (!bound.is_empty()).then(|| quote!(let (#(#bound,)*) = __vespera_bound;));
    let imported: syn::Expr = if inner.is_empty() {
        syn::parse_quote!({ #outer #again #expr })
    } else {
        syn::parse_quote!({ #outer { #inner #again #expr } })
    };
    *expr = if again.is_some() {
        syn::parse_quote!({ let __vespera_bound = (#(#bound,)*); #imported })
    } else {
        imported
    };
}
