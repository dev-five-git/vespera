//! The one walk over a `syn` tree, shared by everything in the crate that looks for something
//! in a tree ([`Reader`]) or changes it in place ([`Rewriter`]).
//!
//! `syn::visit::Visit` and `VisitMut` have 180 provided methods each, and every type that
//! implements one gets all of them compiled for itself, with the function below each: the
//! crate's twenty readers and eleven rewriters were a seventh of all the functions the build
//! of an application compiles for `vespera_macro`. So both traits are implemented here, once,
//! and what a reader does at a node is one method behind a `dyn`. NEVER implement `Visit` or
//! `VisitMut` anywhere else; a kind of node nobody asked for so far is one more variant.

use syn::meta::ParseNestedMeta;
use syn::visit::{self, Visit};
use syn::visit_mut::{self, VisitMut};

/// `attr.parse_nested_meta(read)`, compiled once: the parser around `read` is
/// five functions that would be compiled again for every closure.
pub fn nested_meta(
    attr: &syn::Attribute,
    read: &mut dyn FnMut(ParseNestedMeta<'_>) -> syn::Result<()>,
) -> syn::Result<()> {
    attr.parse_nested_meta(read)
}

/// A place of a tree a [`Reader`] is shown.
///
/// A kind that stands in one place only is told by its parent: a function is
/// `Node::Item(syn::Item::Fn(..))`, a path in a type `Node::Type(syn::Type::Path(..))`.
/// [`syn::ExprPath`] and [`syn::ExprMacro`] stand in expressions and in patterns.
#[derive(Clone, Copy)]
pub enum Node<'ast> {
    /// Where a walk starts: no file stands in another node.
    File(&'ast syn::File),
    Item(&'ast syn::Item),
    ImplItem(&'ast syn::ImplItem),
    TraitItem(&'ast syn::TraitItem),
    Block(&'ast syn::Block),
    Stmt(&'ast syn::Stmt),
    Expr(&'ast syn::Expr),
    ExprPath(&'ast syn::ExprPath),
    ExprMacro(&'ast syn::ExprMacro),
    FieldValue(&'ast syn::FieldValue),
    Arm(&'ast syn::Arm),
    Pat(&'ast syn::Pat),
    Type(&'ast syn::Type),
    TraitBound(&'ast syn::TraitBound),
    Path(&'ast syn::Path),
    Lifetime(&'ast syn::Lifetime),
    Macro(&'ast syn::Macro),
    Attribute(&'ast syn::Attribute),
}

/// Something that looks for something in a tree.
pub trait Reader<'ast> {
    /// Looks at `node`, and goes on with what stands in it by calling [`walk`], before,
    /// between or after what it does, or not at all.
    fn read(&mut self, node: Node<'ast>);
}

/// Shows `reader` the nodes right below `node`, in source order.
pub fn walk<'ast>(reader: &mut dyn Reader<'ast>, node: Node<'ast>) {
    let below = &mut Below(reader);
    match node {
        Node::File(node) => visit::visit_file(below, node),
        Node::Item(node) => visit::visit_item(below, node),
        Node::ImplItem(node) => visit::visit_impl_item(below, node),
        Node::TraitItem(node) => visit::visit_trait_item(below, node),
        Node::Block(node) => visit::visit_block(below, node),
        Node::Stmt(node) => visit::visit_stmt(below, node),
        Node::Expr(node) => visit::visit_expr(below, node),
        Node::ExprPath(node) => visit::visit_expr_path(below, node),
        Node::ExprMacro(node) => visit::visit_expr_macro(below, node),
        Node::FieldValue(node) => visit::visit_field_value(below, node),
        Node::Arm(node) => visit::visit_arm(below, node),
        Node::Pat(node) => visit::visit_pat(below, node),
        Node::Type(node) => visit::visit_type(below, node),
        Node::TraitBound(node) => visit::visit_trait_bound(below, node),
        Node::Path(node) => visit::visit_path(below, node),
        Node::Lifetime(node) => visit::visit_lifetime(below, node),
        Node::Macro(node) => visit::visit_macro(below, node),
        Node::Attribute(node) => visit::visit_attribute(below, node),
    }
}

/// What `syn` calls for the nodes below the one [`walk`] was given.
struct Below<'a, 'ast>(&'a mut dyn Reader<'ast>);

impl<'ast> Visit<'ast> for Below<'_, 'ast> {
    fn visit_item(&mut self, node: &'ast syn::Item) {
        self.0.read(Node::Item(node));
    }
    fn visit_impl_item(&mut self, node: &'ast syn::ImplItem) {
        self.0.read(Node::ImplItem(node));
    }
    fn visit_trait_item(&mut self, node: &'ast syn::TraitItem) {
        self.0.read(Node::TraitItem(node));
    }
    fn visit_block(&mut self, node: &'ast syn::Block) {
        self.0.read(Node::Block(node));
    }
    fn visit_stmt(&mut self, node: &'ast syn::Stmt) {
        self.0.read(Node::Stmt(node));
    }
    fn visit_expr(&mut self, node: &'ast syn::Expr) {
        self.0.read(Node::Expr(node));
    }
    fn visit_expr_path(&mut self, node: &'ast syn::ExprPath) {
        self.0.read(Node::ExprPath(node));
    }
    fn visit_expr_macro(&mut self, node: &'ast syn::ExprMacro) {
        self.0.read(Node::ExprMacro(node));
    }
    fn visit_field_value(&mut self, node: &'ast syn::FieldValue) {
        self.0.read(Node::FieldValue(node));
    }
    fn visit_arm(&mut self, node: &'ast syn::Arm) {
        self.0.read(Node::Arm(node));
    }
    fn visit_pat(&mut self, node: &'ast syn::Pat) {
        self.0.read(Node::Pat(node));
    }
    fn visit_type(&mut self, node: &'ast syn::Type) {
        self.0.read(Node::Type(node));
    }
    fn visit_trait_bound(&mut self, node: &'ast syn::TraitBound) {
        self.0.read(Node::TraitBound(node));
    }
    fn visit_path(&mut self, node: &'ast syn::Path) {
        self.0.read(Node::Path(node));
    }
    fn visit_lifetime(&mut self, node: &'ast syn::Lifetime) {
        self.0.read(Node::Lifetime(node));
    }
    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        self.0.read(Node::Macro(node));
    }
    fn visit_attribute(&mut self, node: &'ast syn::Attribute) {
        self.0.read(Node::Attribute(node));
    }
}

/// A place of a tree a [`Rewriter`] is given (see [`Node`]).
pub enum NodeMut<'a> {
    /// Where a walk starts: no derive input stands in another node.
    DeriveInput(&'a mut syn::DeriveInput),
    Item(&'a mut syn::Item),
    ImplItem(&'a mut syn::ImplItem),
    TraitItem(&'a mut syn::TraitItem),
    Signature(&'a mut syn::Signature),
    Visibility(&'a mut syn::Visibility),
    Block(&'a mut syn::Block),
    /// Where a walk starts: a rewriter is given the block a statement is in.
    Stmt(&'a mut syn::Stmt),
    Expr(&'a mut syn::Expr),
    ExprPath(&'a mut syn::ExprPath),
    Arm(&'a mut syn::Arm),
    Pat(&'a mut syn::Pat),
    FieldPat(&'a mut syn::FieldPat),
    /// Where a walk starts: a rewriter is given the type in it.
    ReturnType(&'a mut syn::ReturnType),
    Type(&'a mut syn::Type),
    GenericArgument(&'a mut syn::GenericArgument),
    TraitBound(&'a mut syn::TraitBound),
    Path(&'a mut syn::Path),
    /// Where a walk starts: a rewriter is given the path they are part of.
    PathArguments(&'a mut syn::PathArguments),
    Lifetime(&'a mut syn::Lifetime),
    Macro(&'a mut syn::Macro),
    Attribute(&'a mut syn::Attribute),
}

/// Something that changes a tree in place.
pub trait Rewriter {
    /// Changes `node`, and goes on with what stands in it by calling [`walk_mut`], before,
    /// between or after what it does, or not at all.
    fn rewrite(&mut self, node: NodeMut<'_>);
}

/// Gives `rewriter` the nodes right below `node`, in source order.
pub fn walk_mut(rewriter: &mut dyn Rewriter, node: NodeMut<'_>) {
    let below = &mut BelowMut(rewriter);
    match node {
        NodeMut::DeriveInput(node) => visit_mut::visit_derive_input_mut(below, node),
        NodeMut::Item(node) => visit_mut::visit_item_mut(below, node),
        NodeMut::ImplItem(node) => visit_mut::visit_impl_item_mut(below, node),
        NodeMut::TraitItem(node) => visit_mut::visit_trait_item_mut(below, node),
        NodeMut::Signature(node) => visit_mut::visit_signature_mut(below, node),
        NodeMut::Visibility(node) => visit_mut::visit_visibility_mut(below, node),
        NodeMut::Block(node) => visit_mut::visit_block_mut(below, node),
        NodeMut::Stmt(node) => visit_mut::visit_stmt_mut(below, node),
        NodeMut::Expr(node) => visit_mut::visit_expr_mut(below, node),
        NodeMut::ExprPath(node) => visit_mut::visit_expr_path_mut(below, node),
        NodeMut::Arm(node) => visit_mut::visit_arm_mut(below, node),
        NodeMut::Pat(node) => visit_mut::visit_pat_mut(below, node),
        NodeMut::FieldPat(node) => visit_mut::visit_field_pat_mut(below, node),
        NodeMut::ReturnType(node) => visit_mut::visit_return_type_mut(below, node),
        NodeMut::Type(node) => visit_mut::visit_type_mut(below, node),
        NodeMut::GenericArgument(node) => visit_mut::visit_generic_argument_mut(below, node),
        NodeMut::TraitBound(node) => visit_mut::visit_trait_bound_mut(below, node),
        NodeMut::Path(node) => visit_mut::visit_path_mut(below, node),
        NodeMut::PathArguments(node) => visit_mut::visit_path_arguments_mut(below, node),
        NodeMut::Lifetime(node) => visit_mut::visit_lifetime_mut(below, node),
        NodeMut::Macro(node) => visit_mut::visit_macro_mut(below, node),
        NodeMut::Attribute(node) => visit_mut::visit_attribute_mut(below, node),
    }
}

/// What `syn` calls for the nodes below the one [`walk_mut`] was given.
struct BelowMut<'a>(&'a mut dyn Rewriter);

impl VisitMut for BelowMut<'_> {
    fn visit_item_mut(&mut self, node: &mut syn::Item) {
        self.0.rewrite(NodeMut::Item(node));
    }
    fn visit_impl_item_mut(&mut self, node: &mut syn::ImplItem) {
        self.0.rewrite(NodeMut::ImplItem(node));
    }
    fn visit_trait_item_mut(&mut self, node: &mut syn::TraitItem) {
        self.0.rewrite(NodeMut::TraitItem(node));
    }
    fn visit_signature_mut(&mut self, node: &mut syn::Signature) {
        self.0.rewrite(NodeMut::Signature(node));
    }
    fn visit_visibility_mut(&mut self, node: &mut syn::Visibility) {
        self.0.rewrite(NodeMut::Visibility(node));
    }
    fn visit_block_mut(&mut self, node: &mut syn::Block) {
        self.0.rewrite(NodeMut::Block(node));
    }
    fn visit_expr_mut(&mut self, node: &mut syn::Expr) {
        self.0.rewrite(NodeMut::Expr(node));
    }
    fn visit_expr_path_mut(&mut self, node: &mut syn::ExprPath) {
        self.0.rewrite(NodeMut::ExprPath(node));
    }
    fn visit_arm_mut(&mut self, node: &mut syn::Arm) {
        self.0.rewrite(NodeMut::Arm(node));
    }
    fn visit_pat_mut(&mut self, node: &mut syn::Pat) {
        self.0.rewrite(NodeMut::Pat(node));
    }
    fn visit_field_pat_mut(&mut self, node: &mut syn::FieldPat) {
        self.0.rewrite(NodeMut::FieldPat(node));
    }
    fn visit_type_mut(&mut self, node: &mut syn::Type) {
        self.0.rewrite(NodeMut::Type(node));
    }
    fn visit_generic_argument_mut(&mut self, node: &mut syn::GenericArgument) {
        self.0.rewrite(NodeMut::GenericArgument(node));
    }
    fn visit_trait_bound_mut(&mut self, node: &mut syn::TraitBound) {
        self.0.rewrite(NodeMut::TraitBound(node));
    }
    fn visit_path_mut(&mut self, node: &mut syn::Path) {
        self.0.rewrite(NodeMut::Path(node));
    }
    fn visit_lifetime_mut(&mut self, node: &mut syn::Lifetime) {
        self.0.rewrite(NodeMut::Lifetime(node));
    }
    fn visit_macro_mut(&mut self, node: &mut syn::Macro) {
        self.0.rewrite(NodeMut::Macro(node));
    }
    fn visit_attribute_mut(&mut self, node: &mut syn::Attribute) {
        self.0.rewrite(NodeMut::Attribute(node));
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::mem::discriminant;
    use std::path::Path;

    use super::*;

    /// One of everything a reader or a rewriter can be shown.
    const SOURCE: &str = "
#[inline]
pub(crate) fn free<'a, T: Copy>(left: &'a T, right: [u8; LEN]) -> Vec<T> {
    let made = Made { field: left.0, short };
    match made { Pair { a, b: Kind::Low } if a > b => call!(a), _ => made }
}
impl Own { fn method(&self) {} }
trait Can { fn can(&self); }
";

    /// The kinds of the nodes shown.
    #[derive(Default)]
    struct Kinds(HashSet<String>);

    impl Reader<'_> for Kinds {
        fn read(&mut self, node: Node<'_>) {
            self.0.insert(format!("{:?}", discriminant(&node)));
            walk(self, node);
        }
    }

    impl Rewriter for Kinds {
        fn rewrite(&mut self, node: NodeMut<'_>) {
            self.0.insert(format!("{:?}", discriminant(&node)));
            walk_mut(self, node);
        }
    }

    #[test]
    fn a_reader_is_shown_every_kind_of_node() {
        let file = syn::parse_file(SOURCE).unwrap();
        let mut kinds = Kinds::default();
        kinds.read(Node::File(&file));
        assert_eq!(kinds.0.len(), 18);
    }

    #[test]
    fn a_rewriter_is_given_every_kind_of_node() {
        let mut file = syn::parse_file(SOURCE).unwrap();
        let mut kinds = Kinds::default();
        for item in &mut file.items {
            kinds.rewrite(NodeMut::Item(item));
        }
        assert_eq!(kinds.0.len(), 18);
        // The others are where a walk starts.
        let mut input: syn::DeriveInput = syn::parse_quote!(
            struct A(B);
        );
        kinds.rewrite(NodeMut::DeriveInput(&mut input));
        kinds.rewrite(NodeMut::Stmt(&mut syn::parse_quote!(a();)));
        kinds.rewrite(NodeMut::ReturnType(&mut syn::parse_quote!(-> A)));
        kinds.rewrite(NodeMut::PathArguments(&mut syn::PathArguments::None));
        assert_eq!(kinds.0.len(), 22);
    }

    /// Each implementation of a `syn` walk is compiled whole for every application.
    #[test]
    fn no_other_file_implements_a_syn_walk() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for file in crate::file_utils::collect_files(&src).unwrap() {
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            let walks = text.contains("syn::visit") || text.contains("visit_mut");
            assert_eq!(walks, file.ends_with("tree_walk.rs"), "{}", file.display());
        }
    }
}
