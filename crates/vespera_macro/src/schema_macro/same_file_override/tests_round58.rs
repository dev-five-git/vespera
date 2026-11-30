//! Round-58 same-file adapter fixes: the proxy's `Default` checks for the
//! fields serde fills with `Default::default()` (R58-SM3-L1), and a trait named
//! only in a bound, judged like a field type (R58-SM4-L1).

use std::collections::HashMap;

use super::*;
use crate::metadata::StructMetadata;
use crate::schema_macro::set_test_call_site_module;

fn storage_of(name: &str, definition: &str) -> HashMap<String, StructMetadata> {
    let item = StructMetadata::new(name.to_string(), definition.to_string());
    HashMap::from([(item.name.clone(), item)])
}

/// R58-SM3-L1: a `skip` / `skip_deserializing` / bare `default` field gets the
/// `Default` check on its own type; a `default = "path"` or a plain field does
/// not.
#[test]
fn proxy_checks_default_on_skipped_and_defaulted_fields_only() {
    let dto: syn::ItemStruct = syn::parse_str(
        "pub struct UserInArticle { pub id: i32, #[serde(skip)] pub secret: Secret, \
         #[serde(skip_deserializing)] pub hidden: Hidden, #[serde(default)] pub note: Note, \
         #[serde(default = \"make_other\")] pub other: Other }",
    )
    .unwrap();
    let fields: Vec<&syn::Field> = dto.fields.iter().collect();
    let proxy_ident = syn::Ident::new("__VesperaProxy", proc_macro2::Span::call_site());
    let (_body, items) = deserialize_items(&dto.ident, &proxy_ident, &fields, &dto_serde(&dto));
    let items = items.to_string();
    for ty in ["Secret", "Hidden", "Note"] {
        assert!(
            items.contains(&format!("assert_default :: < {ty} >")),
            "{items}"
        );
    }
    for ty in ["Other", "i32"] {
        assert!(
            !items.contains(&format!("assert_default :: < {ty} >")),
            "{items}"
        );
    }
}

/// R58-SM4-L1: a trait named only in a bound (`Box<dyn Lookup>`) that the call
/// site does not resolve is refused like a field type, naming the trait.
#[test]
fn explicit_adapter_refuses_a_trait_bound_only_its_module_resolves() {
    let _call_site = set_test_call_site_module("crate");
    let storage = storage_of(
        "__VesperaLookupOwner",
        "struct __VesperaLookupOwner { pub marker: Box<dyn Lookup> }",
    );
    let ident = syn::Ident::new("__VesperaLookupOwner", proc_macro2::Span::call_site());
    let Err(error) = explicit_adapter_struct("author", &ident, &storage) else {
        panic!("the adapter should be refused");
    };
    assert!(error.to_string().contains("names `Lookup`"), "{error}");
}

/// A std-prelude trait in a bound (`Box<dyn Send>`) resolves everywhere, so the
/// adapter is accepted.
#[test]
fn explicit_adapter_accepts_a_std_trait_in_a_bound() {
    let _call_site = set_test_call_site_module("crate");
    let storage = storage_of(
        "__VesperaSendOwner",
        "struct __VesperaSendOwner { pub marker: Box<dyn Send> }",
    );
    let ident = syn::Ident::new("__VesperaSendOwner", proc_macro2::Span::call_site());
    if let Err(error) = explicit_adapter_struct("author", &ident, &storage) {
        panic!("{error}");
    }
}
