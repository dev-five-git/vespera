//! `Self` in a `#[derive(Schema)]` definition, as its component names it.
//!
//! The definition is parsed as its own source item, so a field naming `Self`
//! (`children: Vec<Self>`) would otherwise reach the type conversion as an
//! unknown `Self` and be documented as `{}`. Each `Self` path is replaced by
//! the item's own path (`Tree`, or `Tree<T>` for a generic definition, which
//! refers back to its own instance, see `generic_instances::with_definition`),
//! so it is the same `$ref` the item's other references are. The types the
//! attributes name (`#[schema(value_type = ..)]`, serde `into` / `from` /
//! `try_from`) are rewritten the same way: they are documented from those.

use std::borrow::Cow;

use super::type_schema::{attribute_types, rewrite_attribute_types};
use crate::tree_walk::{Node, NodeMut, Reader, Rewriter, walk, walk_mut};

/// `item` with every `Self` path in its field types and in the types its
/// attributes name (`value_type`, serde `into` / `from` / `try_from`, on the
/// container or a field), replaced by its own path; borrowed unchanged when none
/// of them names `Self`.
pub(super) fn struct_with_self_named(item: &syn::ItemStruct) -> Cow<'_, syn::ItemStruct> {
    let named = attributes_name_self(&item.attrs)
        || item
            .fields
            .iter()
            .any(|field| type_names_self(&field.ty) || attributes_name_self(&field.attrs));
    if !named {
        return Cow::Borrowed(item);
    }
    let own = own_path(&item.ident, &item.generics);
    let rewrite = self_namer(&own);
    let mut named = item.clone();
    rewrite_attribute_types(&mut named.attrs, &rewrite);
    for field in &mut named.fields {
        field.ty = rewrite(&field.ty);
        rewrite_attribute_types(&mut field.attrs, &rewrite);
    }
    Cow::Owned(named)
}

/// [`struct_with_self_named`] for an enum: the container's, every variant's and
/// every variant field's types.
pub(super) fn enum_with_self_named(item: &syn::ItemEnum) -> Cow<'_, syn::ItemEnum> {
    let named = attributes_name_self(&item.attrs)
        || item.variants.iter().any(|variant| {
            attributes_name_self(&variant.attrs)
                || variant
                    .fields
                    .iter()
                    .any(|field| type_names_self(&field.ty) || attributes_name_self(&field.attrs))
        });
    if !named {
        return Cow::Borrowed(item);
    }
    let own = own_path(&item.ident, &item.generics);
    let rewrite = self_namer(&own);
    let mut named = item.clone();
    rewrite_attribute_types(&mut named.attrs, &rewrite);
    for variant in &mut named.variants {
        rewrite_attribute_types(&mut variant.attrs, &rewrite);
        for field in &mut variant.fields {
            field.ty = rewrite(&field.ty);
            rewrite_attribute_types(&mut field.attrs, &rewrite);
        }
    }
    Cow::Owned(named)
}

/// The rewrite that replaces every `Self` path of a type by `own`.
fn self_namer(own: &syn::PathSegment) -> impl Fn(&syn::Type) -> syn::Type + '_ {
    move |ty| {
        let mut ty = ty.clone();
        SelfNamer(own).rewrite(NodeMut::Type(&mut ty));
        ty
    }
}

/// The item's own path segment: `Tree` for a plain item, `Tree<T, N>` for a
/// generic one (the generic parameters spelled as arguments).
fn own_path(ident: &syn::Ident, generics: &syn::Generics) -> syn::PathSegment {
    let (_, ty_generics, _) = generics.split_for_impl();
    syn::parse_quote!(#ident #ty_generics)
}

/// Whether a type path in `ty` starts with `Self` (`Self`, `Option<Self>`,
/// `Box<Self>`: every position is visited).
fn type_names_self(ty: &syn::Type) -> bool {
    let mut finder = SelfFinder(false);
    finder.read(Node::Type(ty));
    finder.0
}

/// Whether a type `attrs` name (see [`attribute_types`]) mentions `Self`.
/// Such a type is spelled by a `Self` ident of the attribute's tokens
/// (`value_type = Self`) or inside one of its string literals (`into =
/// "Self"`), so an attribute whose text holds neither is never parsed.
fn attributes_name_self(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        let syn::Meta::List(list) = &attr.meta else {
            return false;
        };
        (list.path.is_ident("schema") || list.path.is_ident("serde"))
            && may_spell_self(&list.tokens)
            && attribute_types(std::slice::from_ref(attr))
                .iter()
                .any(type_names_self)
    })
}

/// Whether the text of `tokens` contains `Self`, or an escape that could
/// produce it. The text is searched as it is written, never collected: every
/// attribute of every conversion is asked, and walking the tokens copies them.
fn may_spell_self(tokens: &proc_macro2::TokenStream) -> bool {
    struct Search(bool);
    impl std::fmt::Write for Search {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            self.0 |= text.contains("Self") || text.contains('\\');
            Ok(())
        }
    }
    let mut search = Search(false);
    // (Writing into `Search` cannot fail.)
    let _ = std::fmt::Write::write_fmt(&mut search, format_args!("{tokens}"));
    search.0
}

/// Records whether any visited type path is a `Self` path.
struct SelfFinder(bool);

impl Reader<'_> for SelfFinder {
    fn read(&mut self, node: Node<'_>) {
        self.0 |= matches!(node, Node::Type(syn::Type::Path(ty)) if is_self_path(ty));
        walk(self, node);
    }
}

/// Whether `ty` is a plain `Self` path (no qualified self, no leading `::`).
fn is_self_path(ty: &syn::TypePath) -> bool {
    ty.qself.is_none()
        && ty.path.leading_colon.is_none()
        && ty
            .path
            .segments
            .first()
            .is_some_and(|first| first.ident == "Self")
}

/// Replaces the first segment of every `Self` path with the item's own path.
struct SelfNamer<'a>(&'a syn::PathSegment);

impl Rewriter for SelfNamer<'_> {
    fn rewrite(&mut self, mut node: NodeMut<'_>) {
        if let NodeMut::Type(syn::Type::Path(ty)) = &mut node
            && is_self_path(ty)
            && let Some(first) = ty.path.segments.first_mut()
        {
            *first = self.0.clone();
        }
        walk_mut(self, node);
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// Only a `Self` the attribute's typed keys name counts; an attribute
    /// whose tokens cannot spell `Self` is never parsed for types.
    #[rstest]
    #[case::value_type("#[schema(value_type = Vec<Self>)]", true)]
    #[case::into_string("#[serde(into = \"Box<Self>\")]", true)]
    #[case::escaped_string("#[serde(from = \"\\u{53}elf\")]", true)]
    #[case::nested_group("#[serde(x(value_type = Self))]", true)]
    #[case::other_key("#[serde(rename = \"Self\", bound = \"Self: Clone\")]", false)]
    #[case::escape_without_self("#[serde(rename = \"a\\tb\", default)]", false)]
    #[case::no_self("#[schema(value_type = String, min_length = 1)]", false)]
    #[case::not_a_list("#[doc = \"Self\"]", false)]
    #[case::other_attribute("#[garde(value_type = Self)]", false)]
    fn attributes_naming_self(#[case] attrs: &str, #[case] expected: bool) {
        let item: syn::ItemStruct = syn::parse_str(&format!("{attrs} struct S;")).unwrap();
        assert_eq!(attributes_name_self(&item.attrs), expected, "{attrs}");
    }

    /// An unchanged item is borrowed; one naming `Self` anywhere is rewritten.
    #[rstest]
    #[case::plain_struct("struct S { a: u8, #[serde(default)] b: String }", false)]
    #[case::container_into("#[serde(into = \"Self\")] struct S { a: u8 }", true)]
    #[case::field_type("struct S { a: Vec<Self> }", true)]
    fn structs_naming_self(#[case] src: &str, #[case] rewritten: bool) {
        let item: syn::ItemStruct = syn::parse_str(src).unwrap();
        assert_eq!(
            matches!(struct_with_self_named(&item), Cow::Owned(_)),
            rewritten,
            "{src}"
        );
    }

    #[rstest]
    #[case::plain_enum("enum E { A(u8), B { b: String } }", false)]
    #[case::container_from("#[serde(from = \"Self\")] enum E { A }", true)]
    #[case::variant_attribute("enum E { #[serde(into = \"Self\")] A(u8) }", true)]
    #[case::variant_field("enum E { A(Box<Self>) }", true)]
    #[case::variant_field_attribute("enum E { A(#[schema(value_type = Self)] u8) }", true)]
    fn enums_naming_self(#[case] src: &str, #[case] rewritten: bool) {
        let item: syn::ItemEnum = syn::parse_str(src).unwrap();
        assert_eq!(
            matches!(enum_with_self_named(&item), Cow::Owned(_)),
            rewritten,
            "{src}"
        );
    }
}
