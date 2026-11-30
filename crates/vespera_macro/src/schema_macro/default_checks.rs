//! Spanned `Default` checks for the fields a serde `Deserialize` derive fills
//! with `Default::default()` (`skip` / `skip_deserializing`, a bare `default`),
//! unless a plain item of the field also names `default = "path"`: serde then
//! calls that path and never `Default::default()` (R59-SM5-H1).
//!
//! A `schema_type!` proxy or inline type derives `Deserialize` next to a source
//! that may only be `Serialize`, so such a field of a non-`Default` type needs
//! `Default` there. Without a check the error lands in serde's derive; the check
//! is spanned on the field's own type instead (R58-SM3-L1).

use proc_macro2::TokenStream;
use quote::{format_ident, quote_spanned};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;

use super::field_attrs::field_cfgs;

/// Whether serde's derive fills the field with `Default::default()`: some plain
/// `serde(..)` item of `attrs` is a bare `default`, or `skip` /
/// `skip_deserializing` when the owner has no container default; no plain item
/// is `default = "path"` (serde calls that path instead, whatever else the field
/// says; R59-SM5-H1). A `cfg_attr`-wrapped item is not read here.
///
/// With a container `default` (`container_default`) serde fills a skipped field
/// from `__default.<field>` instead, so only a field-level bare `default` (which
/// wins over the container) still calls `Default::default()` (R60-SM5-L1).
fn serde_defaults(attrs: &[syn::Attribute], container_default: bool) -> bool {
    let items: Vec<syn::Meta> = attrs
        .iter()
        .filter(|attr| attr.path().is_ident("serde"))
        .filter_map(|attr| {
            attr.parse_args_with(Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
                .ok()
        })
        .flatten()
        .collect();
    let names_path = items
        .iter()
        .any(|meta| matches!(meta, syn::Meta::NameValue(item) if item.path.is_ident("default")));
    !names_path
        && items.iter().any(|meta| {
            matches!(meta, syn::Meta::Path(path)
                if path.is_ident("default")
                    || (!container_default
                        && (path.is_ident("skip_deserializing") || path.is_ident("skip"))))
        })
}

/// The check of one field of `owner` (`name`, `attrs`, `ty`): `None` unless
/// serde fills it with `Default::default()`. The check is one function, named
/// after the owner and the field, carrying the field's `cfg`s, and spanned on
/// `ty` so rustc points at the user's type when it is not `Default`.
/// `container_default` is whether the owner's `Deserialize` has a container
/// `default` (see [`serde_defaults`]).
pub(super) fn default_check(
    owner: &syn::Ident,
    name: &syn::Ident,
    attrs: &[syn::Attribute],
    ty: &TokenStream,
    container_default: bool,
) -> Option<TokenStream> {
    if !serde_defaults(attrs, container_default) {
        return None;
    }
    let cfgs = field_cfgs(attrs);
    let check = format_ident!("__vespera_default_{}_{}", owner, name);
    Some(quote_spanned! { ty.span() =>
        #(#cfgs)*
        #[allow(dead_code)]
        fn #check() {
            fn assert_default<T: ::core::default::Default>() {}
            assert_default::<#ty>();
        }
    })
}

#[cfg(test)]
mod tests {
    use quote::quote;

    use super::*;

    fn field_check(source: &str) -> Option<String> {
        let item: syn::ItemStruct =
            syn::parse_str(&format!("struct Owner {{ {source} }}")).unwrap();
        let field = item.fields.iter().next().unwrap();
        let ty = &field.ty;
        default_check(
            &syn::Ident::new("Proxy", proc_macro2::Span::call_site()),
            field.ident.as_ref().unwrap(),
            &field.attrs,
            &quote!(#ty),
            false,
        )
        .map(|tokens| tokens.to_string())
    }

    /// The same field under a container `default` (R60-SM5-L1).
    fn field_check_with_container_default(source: &str) -> Option<String> {
        let item: syn::ItemStruct =
            syn::parse_str(&format!("struct Owner {{ {source} }}")).unwrap();
        let field = item.fields.iter().next().unwrap();
        let ty = &field.ty;
        default_check(
            &syn::Ident::new("Proxy", proc_macro2::Span::call_site()),
            field.ident.as_ref().unwrap(),
            &field.attrs,
            &quote!(#ty),
            true,
        )
        .map(|tokens| tokens.to_string())
    }

    /// R58-SM3-L1: `skip`, `skip_deserializing` and a bare `default` fill the
    /// field with `Default::default()`, so its type gets the check.
    #[test]
    fn defaulted_fields_get_a_check_on_their_own_type() {
        for source in [
            "#[serde(skip)] pub secret: Secret",
            "#[serde(skip_deserializing)] pub secret: Secret",
            "#[serde(default)] pub secret: Secret",
            "#[serde(rename = \"x\", default)] pub secret: Secret",
        ] {
            let check = field_check(source).unwrap_or_else(|| panic!("{source}"));
            assert!(
                check.contains("assert_default :: < Secret >"),
                "{source}: {check}"
            );
            assert!(check.contains("__vespera_default_Proxy_secret"), "{check}");
        }
    }

    /// Fields serde fills from elsewhere (a `default = "path"`, a plain rename)
    /// need no `Default`. R59-SM5-H1: a `default = "path"` next to `skip` /
    /// `skip_deserializing` / a bare `default`, in the same or another
    /// `serde(..)` attribute, wins too, so the field gets no check either.
    #[test]
    fn other_fields_get_no_check() {
        for source in [
            "pub id: i32",
            "#[serde(default = \"make\")] pub secret: Secret",
            "#[serde(rename = \"x\")] pub secret: Secret",
            "#[serde(skip, default = \"make\")] pub secret: Secret",
            "#[serde(skip_deserializing, default = \"make\")] pub secret: Secret",
            "#[serde(default = \"make\", skip)] pub secret: Secret",
            "#[serde(skip)] #[serde(default = \"make\")] pub secret: Secret",
        ] {
            assert!(field_check(source).is_none(), "{source}");
        }
    }

    /// R60-SM5-L1: under a container `default` a `skip` / `skip_deserializing`
    /// field is filled from the container's value, so it needs no `Default`;
    /// a field-level bare `default` still wins over the container and gets one.
    #[test]
    fn container_default_drops_the_check_of_skipped_fields_only() {
        for source in [
            "#[serde(skip)] pub secret: Secret",
            "#[serde(skip_deserializing)] pub secret: Secret",
        ] {
            assert!(
                field_check_with_container_default(source).is_none(),
                "{source}"
            );
        }
        let check =
            field_check_with_container_default("#[serde(default)] pub secret: Secret").unwrap();
        assert!(check.contains("assert_default :: < Secret >"), "{check}");
    }

    /// The check keeps the field's `cfg`, so a compiled-out field has none.
    #[test]
    fn a_cfg_gated_defaulted_field_keeps_its_cfg() {
        let check =
            field_check("#[cfg(feature = \"x\")] #[serde(skip)] pub secret: Secret").unwrap();
        assert!(check.contains("cfg"), "{check}");
        assert!(check.contains("feature = \"x\""), "{check}");
    }
}
