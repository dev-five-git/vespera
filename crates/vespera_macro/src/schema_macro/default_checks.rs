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
/// `serde(..)` item of `attrs` is `skip` / `skip_deserializing` / a bare
/// `default`, and no plain item is `default = "path"` (serde calls that path
/// instead, whatever else the field says; R59-SM5-H1). A `cfg_attr`-wrapped item
/// is not read here.
fn serde_defaults(attrs: &[syn::Attribute]) -> bool {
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
                if path.is_ident("skip_deserializing") || path.is_ident("default")
                    || path.is_ident("skip"))
        })
}

/// The check of one field of `owner` (`name`, `attrs`, `ty`): `None` unless
/// serde fills it with `Default::default()`. The check is one function, named
/// after the owner and the field, carrying the field's `cfg`s, and spanned on
/// `ty` so rustc points at the user's type when it is not `Default`.
pub(super) fn default_check(
    owner: &syn::Ident,
    name: &syn::Ident,
    attrs: &[syn::Attribute],
    ty: &TokenStream,
) -> Option<TokenStream> {
    if !serde_defaults(attrs) {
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

    /// The check keeps the field's `cfg`, so a compiled-out field has none.
    #[test]
    fn a_cfg_gated_defaulted_field_keeps_its_cfg() {
        let check =
            field_check("#[cfg(feature = \"x\")] #[serde(skip)] pub secret: Secret").unwrap();
        assert!(check.contains("cfg"), "{check}");
        assert!(check.contains("feature = \"x\""), "{check}");
    }
}
