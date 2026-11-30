//! Round-57 type-resolution fixes: a raw-identifier path segment is unrawed
//! before the scope lookup (R57-SM4-L2), and the type forms the resolver
//! copied verbatim (fn pointers, pointers, trait objects, associated-type
//! arguments) are re-rooted like the rest of the type (R57-SM4-L3).

use rstest::rstest;

use super::*;
use crate::schema_macro::set_test_call_site_module;

fn module(segments: &[&str]) -> Vec<String> {
    segments.iter().map(|s| (*s).to_string()).collect()
}

/// A crate with a crate-local `r#type::Decimal` (the DTO's module imports it).
fn raw_decimal_crate() -> (tempfile::TempDir, crate::env_access::test_env::EnvGuard) {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        src.join("lib.rs"),
        "pub mod r#type { pub struct Decimal(pub i64); }\npub mod models;\n",
    )
    .unwrap();
    std::fs::write(src.join("models.rs"), "use crate::r#type;\n").unwrap();
    let guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    (dir, guard)
}

/// R57-SM4-L2: `r#type::Decimal` is the crate's own type, not rust_decimal's,
/// so it advertises no `"0"` default.
#[test]
fn raw_identifier_ecosystem_name_is_resolved_unraw() {
    let (_dir, _guard) = raw_decimal_crate();
    let decimal: syn::Type = syn::parse_quote!(r#type::Decimal);
    assert_eq!(
        get_type_default(&decimal, &module(&["crate", "models"])),
        None
    );
}

/// A crate with `Status` and `Lookup` defined in `crate::models`.
fn local_items_crate() -> (tempfile::TempDir, crate::env_access::test_env::EnvGuard) {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod models;\npub mod routes;\n").unwrap();
    std::fs::write(
        src.join("models.rs"),
        "pub enum Status { A }\npub trait Lookup {}\n",
    )
    .unwrap();
    std::fs::write(src.join("routes.rs"), "").unwrap();
    let guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    (dir, guard)
}

/// R57-SM4-L3: a type written in `crate::models` and emitted at `crate::routes`
/// names its module-local items by their absolute path, wherever the resolver
/// reaches them (fn pointer, pointer, trait object, associated-type argument).
#[rstest]
#[case::fn_output(syn::parse_quote!(PhantomData<fn() -> Status>), "-> crate :: models :: Status")]
#[case::fn_input(syn::parse_quote!(PhantomData<fn(Status) -> u8>), "crate :: models :: Status ,")]
#[case::fn_named_no_output(syn::parse_quote!(PhantomData<fn(id: Status)>), "id : crate :: models :: Status")]
#[case::constraint(syn::parse_quote!(PhantomData<dyn Iterator<Item: Lookup>>), "Item : crate :: models :: Lookup")]
#[case::lifetime_bound(syn::parse_quote!(PhantomData<dyn Lookup + 'static>), "crate :: models :: Lookup +")]
#[case::paren_bound(syn::parse_quote!(PhantomData<dyn (Lookup) + Send>), "(crate :: models :: Lookup)")]
#[case::raw_pointer(syn::parse_quote!(PhantomData<*const Status>), "* const crate :: models :: Status")]
#[case::trait_object(syn::parse_quote!(PhantomData<dyn Lookup>), "dyn crate :: models :: Lookup")]
#[case::assoc_type(
    syn::parse_quote!(PhantomData<dyn Iterator<Item = Status>>),
    "Item = crate :: models :: Status"
)]
fn verbatim_type_forms_are_re_rooted(#[case] ty: syn::Type, #[case] expected: &str) {
    let (_dir, _guard) = local_items_crate();
    let _call_site = set_test_call_site_module("crate::routes");
    let tokens = resolve_type_to_absolute_path(&ty, &module(&["crate", "models"])).to_string();
    assert!(tokens.contains(expected), "{tokens}");
}

/// An invisible group (a type a `macro_rules!` fragment passed on) is kept as
/// a group and its element is re-rooted too.
#[test]
fn invisible_group_type_is_re_rooted_inside() {
    let (_dir, _guard) = local_items_crate();
    let _call_site = set_test_call_site_module("crate::routes");
    let group = proc_macro2::Group::new(proc_macro2::Delimiter::None, quote::quote!(Status));
    let ty: syn::Type = syn::parse2(proc_macro2::TokenStream::from(
        proc_macro2::TokenTree::Group(group),
    ))
    .unwrap();
    assert!(matches!(ty, syn::Type::Group(_)));
    let tokens = resolve_type_to_absolute_path(&ty, &module(&["crate", "models"])).to_string();
    assert!(tokens.contains("crate :: models :: Status"), "{tokens}");
}

/// R58-SM4-M1: a std-prelude trait in a bound is the std trait in every module,
/// so the copied type keeps it bare (`crate::models::Send` names nothing). The
/// module's own items still re-root (the cases above).
#[rstest]
#[case::send(syn::parse_quote!(Box<dyn Send>), "dyn Send")]
#[case::fn_trait(syn::parse_quote!(Box<dyn Fn(u8)>), "dyn Fn")]
#[case::iterator_item_bound(syn::parse_quote!(Box<dyn Iterator<Item: Send>>), "Item : Send")]
#[case::iterator_item_type(syn::parse_quote!(Box<dyn Iterator<Item = u8>>), "Item = u8")]
fn std_prelude_traits_in_bounds_stay_bare(#[case] ty: syn::Type, #[case] expected: &str) {
    let (_dir, _guard) = local_items_crate();
    let _call_site = set_test_call_site_module("crate::routes");
    let tokens = resolve_type_to_absolute_path(&ty, &module(&["crate", "models"])).to_string();
    assert!(tokens.contains(expected), "{tokens}");
    assert!(!tokens.contains("models"), "{tokens}");
}
