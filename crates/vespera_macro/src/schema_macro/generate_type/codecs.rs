//! The serde codecs a `partial` field keeps through adapters over `Option`.

use proc_macro2::TokenStream;
use quote::quote;

use super::assignments::gate_items;
use crate::schema_macro::cfg_eval::Predicate;
use crate::schema_macro::transformation::{OptionWrap, field_serde_attrs};

/// A `cfg_attr` codec of a `partial` field: the same `Option` adapters as an
/// unconditional codec, gated by its predicate, so the DTO serializes like its
/// source whenever the codec is on. Returns the field's `cfg_attr`s and appends
/// the adapters to `adapters`; `wrap` names the unconditional adapters.
pub(super) fn conditional_codecs(
    codecs: &[(Predicate, Vec<syn::Meta>)],
    wrap: &OptionWrap<'_>,
    renamed: bool,
    adapters: &mut Vec<TokenStream>,
) -> Vec<TokenStream> {
    let mut codec_attrs: Vec<TokenStream> = Vec::new();
    for (index, (predicate, metas)) in codecs.iter().enumerate() {
        let attr: syn::Attribute = syn::parse_quote!(#[serde(#(#metas),*)]);
        let codec_prefix = format!("{}_c{index}", wrap.adapter_prefix);
        let codec_wrap = OptionWrap {
            adapter_prefix: &codec_prefix,
            inner_ty: wrap.inner_ty,
        };
        let (codec_serde, codec_adapter) =
            field_serde_attrs(&[attr], None, Some(&codec_wrap), renamed);
        let gate = quote! { #[cfg(#predicate)] };
        adapters.push(gate_items(&gate, codec_adapter));
        codec_attrs.extend(codec_serde.into_iter().filter_map(|serde_attr| {
            let attr = syn::parse::Parser::parse2(syn::Attribute::parse_outer, serde_attr)
                .ok()?
                .pop()?;
            let tokens = attr.meta.require_list().ok()?.tokens.clone();
            Some(quote! { #[cfg_attr(#predicate, serde(#tokens))] })
        }));
    }
    codec_attrs
}
