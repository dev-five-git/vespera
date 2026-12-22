//! Spanned `Default` checks for the fields a serde `Deserialize` derive fills
//! with `Default::default()` (`skip` / `skip_deserializing`, a bare `default`),
//! unless an item of the field also names `default = "path"`: serde then
//! calls that path and never `Default::default()` (R59-SM5-H1).
//!
//! A `schema_type!` proxy or inline type derives `Deserialize` next to a source
//! that may only be `Serialize`, so such a field of a non-`Default` type needs
//! `Default` there. Without a check the error lands in serde's derive; the check
//! is spanned on the field's own type instead (R58-SM3-L1).

use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;

use super::cfg_eval::{Predicate, cfg_attr_metas};
use super::field_attrs::field_cfgs;

/// The serde items of `attrs` with the predicate each applies under (`None`
/// for a plain `#[serde(..)]` item): R66-SM5-L1, a `cfg_attr(p, serde(..))`
/// item is read under `p`, as serde reads it.
fn serde_items(attrs: &[syn::Attribute]) -> Vec<(Option<Predicate>, syn::Meta)> {
    let plain = attrs
        .iter()
        .filter(|attr| attr.path().is_ident("serde"))
        .filter_map(|attr| {
            attr.parse_args_with(Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
                .ok()
        })
        .flatten()
        .map(|meta| (None, meta));
    let gated = cfg_attr_metas(attrs)
        .into_iter()
        .filter(|(_, meta)| meta.path().is_ident("serde"))
        .filter_map(|(predicate, meta)| {
            let items = meta
                .require_list()
                .ok()?
                .parse_args_with(Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
                .ok()?;
            Some(
                items
                    .into_iter()
                    .map(|item| (Some(predicate.clone()), item))
                    .collect::<Vec<_>>(),
            )
        })
        .flatten();
    plain.chain(gated).collect()
}

/// Whether one serde item fills the field with `Default::default()` (the
/// first flag) and whether it names `default = "path"` (the second). A
/// container `default` makes `skip` / `skip_deserializing` fill it from
/// `__default.<field>` instead, so only a bare `default` counts then
/// (R60-SM5-L1).
fn item_effect(meta: &syn::Meta, container_default: bool) -> (bool, bool) {
    let names_path = matches!(meta, syn::Meta::NameValue(item) if item.path.is_ident("default"));
    let defaults = matches!(meta, syn::Meta::Path(path)
        if path.is_ident("default")
            || (!container_default
                && (path.is_ident("skip_deserializing") || path.is_ident("skip"))));
    (defaults, names_path)
}

/// The condition under which serde fills the field with `Default::default()`,
/// as the `cfg` predicates that must all hold: an empty list means always
/// (a plain item), `None` means never. A `default = "path"` item wins over
/// every other one (R59-SM5-H1), so one that is unconditional gives `None`,
/// and one under `cfg_attr(p, ..)` adds `not(p)` to the condition.
///
/// Serde calls `Default::default()` under `p` when a `skip` / bare `default`
/// item is live under `p` (or a plain one exists), and no `default = "path"`
/// item is live under the same configuration.
fn default_call_cfg(attrs: &[syn::Attribute], container_default: bool) -> Option<Vec<TokenStream>> {
    let (mut defaults, mut names_path) = (false, false);
    let (mut defaults_under, mut names_under) = (Vec::new(), Vec::new());
    for (predicate, meta) in serde_items(attrs) {
        let (fills, names) = item_effect(&meta, container_default);
        match predicate {
            None => {
                defaults |= fills;
                names_path |= names;
            }
            Some(predicate) => {
                if fills {
                    defaults_under.push(predicate.clone());
                }
                if names {
                    names_under.push(predicate);
                }
            }
        }
    }
    if names_path {
        return None;
    }
    let mut parts = Vec::new();
    if !defaults {
        if defaults_under.is_empty() {
            return None;
        }
        parts.push(quote! { any(#(#defaults_under),*) });
    }
    if !names_under.is_empty() {
        parts.push(quote! { not(any(#(#names_under),*)) });
    }
    Some(parts)
}

/// The check of one field of `owner` (`name`, `attrs`, `ty`): `None` unless
/// serde fills it with `Default::default()`. The check is one function, named
/// after the owner and the field, carrying the field's `cfg`s and the `cfg` of
/// the configurations serde fills it in (R66-SM5-L1), and spanned on `ty` so
/// rustc points at the user's type when it is not `Default`.
/// `container_default` is whether the owner's `Deserialize` has a container
/// `default` (see [`item_effect`]).
pub(super) fn default_check(
    owner: &syn::Ident,
    name: &syn::Ident,
    attrs: &[syn::Attribute],
    ty: &TokenStream,
    container_default: bool,
) -> Option<TokenStream> {
    let parts = default_call_cfg(attrs, container_default)?;
    let cfgs = field_cfgs(attrs);
    let gate = (!parts.is_empty()).then(|| quote! { #[cfg(all(#(#parts),*))] });
    // The owner's length leads the name (as `defaults::default_fn_name` does),
    // so `Order_item` + `id` and `Order` + `item_id` are two names.
    // The length of the unraw text: a raw owner (`r#ab`) is written `ab`.
    let owner_text = syn::ext::IdentExt::unraw(owner).to_string();
    let check = format_ident!(
        "__vespera_default_{}_{}_{}",
        owner_text.len(),
        owner_text,
        name
    );
    Some(quote_spanned! { ty.span() =>
        #(#cfgs)*
        #gate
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

    /// Two DTOs of one module whose owner and field names join to the same
    /// text (`Order_item` + `id`, `Order` + `item_id`) must not declare one
    /// check function (a duplicate definition, E0428).
    #[test]
    fn check_names_do_not_collide_across_owner_and_field() {
        let item: syn::ItemStruct = syn::parse_quote!(
            #[serde(skip)]
            struct S;
        );
        let ty = quote!(u8);
        let check_name = |owner: &proc_macro2::Ident, name: &str| {
            let tokens = default_check(
                owner,
                &format_ident!("{name}"),
                &item.attrs,
                &ty,
                false,
            )
            .expect("a skipped field has a check");
            let text = tokens.to_string();
            text.split("fn ")
                .nth(1)
                .and_then(|rest| rest.split(' ').next())
                .unwrap_or_default()
                .to_string()
        };
        let owner = |text: &str| format_ident!("{text}");
        assert_ne!(
            check_name(&owner("Order_item"), "id"),
            check_name(&owner("Order"), "item_id")
        );
        // A raw owner (`struct r#ab`) is named by its unraw text `ab`, so its
        // length prefix must count that text: `r#ab` + `n_ame` and `ab_n` +
        // `ame` both spell `ab_n_ame` (round 2, R2-CHECK-1).
        let raw = proc_macro2::Ident::new_raw("ab", proc_macro2::Span::call_site());
        assert_ne!(
            check_name(&raw, "n_ame"),
            check_name(&owner("ab_n"), "ame")
        );
    }

    fn field_check(source: &str) -> Option<String> {
        field_check_with(source, false)
    }

    /// The same field under a container `default` (R60-SM5-L1).
    fn field_check_with_container_default(source: &str) -> Option<String> {
        field_check_with(source, true)
    }

    fn field_check_with(source: &str, container_default: bool) -> Option<String> {
        let item: syn::ItemStruct =
            syn::parse_str(&format!("struct Owner {{ {source} }}")).unwrap();
        let field = item.fields.iter().next().unwrap();
        let ty = &field.ty;
        default_check(
            &syn::Ident::new("Proxy", proc_macro2::Span::call_site()),
            field.ident.as_ref().unwrap(),
            &field.attrs,
            &quote!(#ty),
            container_default,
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
            assert!(
                check.contains("__vespera_default_5_Proxy_secret"),
                "{check}"
            );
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

    /// R66-SM5-L1: a `default = "path"` under `cfg_attr(p, ..)` replaces
    /// `Default::default()` only while `p` holds, so the check is gated by
    /// `not(p)` and is not an unconditional rejection.
    #[test]
    fn a_cfg_attr_default_path_gates_the_check_off() {
        let check = field_check(
            "#[serde(skip)] #[cfg_attr(feature = \"f\", serde(default = \"make\"))] pub secret: Secret",
        )
        .unwrap();
        assert!(
            check.contains("cfg (all (not (any (feature = \"f\"))))"),
            "{check}"
        );
    }

    /// A `skip` under `cfg_attr(p, ..)` fills the field with `Default::default()`
    /// only while `p` holds: the check is gated by `p`.
    #[test]
    fn a_cfg_attr_skip_gates_the_check_on() {
        let check =
            field_check("#[cfg_attr(feature = \"f\", serde(skip))] pub secret: Secret").unwrap();
        assert!(
            check.contains("cfg (all (any (feature = \"f\")))"),
            "{check}"
        );
    }

    /// Several `cfg_attr` items combine: the check holds where some skip item
    /// is live and no `default = "path"` item is.
    #[test]
    fn cfg_attr_items_combine_per_configuration() {
        let check = field_check(
            "#[cfg_attr(a, serde(skip))] #[cfg_attr(b, serde(skip))] \
             #[cfg_attr(c, serde(default = \"make\"))] pub secret: Secret",
        )
        .unwrap();
        assert!(
            check.contains("cfg (all (any (a , b) , not (any (c))))"),
            "{check}"
        );
        assert!(
            field_check("#[cfg_attr(a, serde(default = \"make\"))] pub secret: Secret").is_none()
        );
    }

    /// A `cfg_attr` skip under a container `default` is filled from the
    /// container, and an unparseable serde list contributes nothing.
    #[test]
    fn cfg_attr_items_follow_the_container_default_and_parse_rules() {
        assert!(
            field_check_with_container_default(
                "#[cfg_attr(feature = \"f\", serde(skip))] pub secret: Secret"
            )
            .is_none()
        );
        assert!(
            field_check("#[cfg_attr(feature = \"f\", serde(= 1))] pub secret: Secret").is_none()
        );
        assert!(field_check("#[cfg_attr(feature = \"f\", serde)] pub secret: Secret").is_none());
    }
}
