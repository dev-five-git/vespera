//! Round 71 (R71-SM4-L2): a qualified-self expression path names its trait
//! path the call site must resolve, as a qualified-self type path does.

use super::*;

/// R71-SM4-L2: `[u8; <u8 as keys::Sized>::LEN]` names `keys` (the trait's
/// module), which the call site cannot resolve, so the adapter is refused.
#[test]
fn explicit_adapter_refuses_a_qualified_self_expression_trait_it_cannot_see() {
    let _call_site = crate::schema_macro::set_test_call_site_module("crate");
    let storage = std::collections::HashMap::from([(
        "__VesperaQselfOwner".to_string(),
        crate::metadata::StructMetadata::new(
            "__VesperaQselfOwner".to_string(),
            "struct __VesperaQselfOwner { pub digest: [u8; <u8 as keys::Sized>::LEN] }".to_string(),
        ),
    )]);
    let ident = syn::Ident::new("__VesperaQselfOwner", proc_macro2::Span::call_site());
    let Err(error) = explicit_adapter_struct("author", &ident, &storage) else {
        panic!("the adapter should be refused");
    };
    assert!(error.to_string().contains("keys"), "{error}");
}
