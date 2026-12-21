//! `#[route]` on an item that is not a plain function: the error names the
//! kind of item (a `fn` pointer type is not a function declaration), while a
//! function with a bad signature keeps syn's own message.

use proc_macro2::TokenStream;
use quote::quote;
use rstest::rstest;

use super::*;

#[rstest]
#[case::fn_pointer_alias(quote!(type Handler = fn(u8) -> u8;), false)]
#[case::static_fn_pointer(quote!(static CALLBACK: fn() = cb;), false)]
#[case::leading_group(quote!((a) fn broken() {}), false)]
#[case::leading_punct(quote!(- fn broken() {}), false)]
#[case::only_qualifiers(quote!(pub async), false)]
#[case::pub_crate_async_fn(quote!(pub(crate) async fn broken(a: u8 b: u8) {}), true)]
#[case::attributed_extern_fn(quote!(#[inline] extern "C" fn broken(a: u8 b: u8) {}), true)]
fn route_item_error_names_the_kind_of_item(#[case] item: TokenStream, #[case] is_fn: bool) {
    let err = process_route_attribute(quote!(get), item)
        .unwrap_err()
        .to_string();
    assert!(err.starts_with("#[route] attribute: "), "{err}");
    assert_eq!(
        err.contains("can only be applied to functions"),
        !is_fn,
        "{err}"
    );
}

/// The name-value form `#[route = "post"]` is no route at expansion either
/// (R56-MR3-L1): its `= "post"` argument is not a `RouteArgs` list, so
/// discovery (which ignores it) and expansion agree.
#[test]
fn name_value_route_argument_is_rejected_at_expansion() {
    let item = quote!(
        pub async fn create() {}
    );
    let error = process_route_attribute(quote!(= "post"), item)
        .unwrap_err()
        .to_string();
    // `RouteArgs` expects a method or option identifier where `=` stands.
    assert!(error.contains("expected identifier"), "{error}");
}

/// The split head parse (`item_error::parse_route_fn`) agrees with the full
/// parse of the whole item: the same head when both succeed, the same error
/// (message and span) for a bodyless fn, tokens after the body, a broken head
/// or a body that is not a `{ .. }` group.
#[rstest]
#[case::plain(quote!(#[doc = "x"] pub async fn list(a: u8) -> Json<Vec<u8>> where u8: Copy { body(); }))]
#[case::braced_generic_argument(quote!(pub async fn f() -> Foo<{ 1 + 1 }> { Foo }))]
#[case::bodyless(quote!(pub async fn list();))]
#[case::trailing_token(quote!(pub async fn list() {} extra))]
#[case::broken_head(quote!(pub async fn broken(a: u8 b: u8) {}))]
#[case::paren_body(quote!(pub async fn list() (body)))]
#[case::empty(quote!())]
fn split_head_parse_matches_full_parse(#[case] item: TokenStream) {
    let split = item_error::parse_route_fn(&item);
    let full = syn::parse2::<RouteFnHead>(item);
    assert_eq!(split.is_ok(), full.is_ok());
    match (split, full) {
        (Ok(split), Ok(full)) => {
            let (split_attrs, full_attrs) = (&split.attrs, &full.attrs);
            assert_eq!(
                quote!(#(#split_attrs)*).to_string(),
                quote!(#(#full_attrs)*).to_string()
            );
            let (split_vis, full_vis) = (&split.vis, &full.vis);
            assert_eq!(
                quote!(#split_vis).to_string(),
                quote!(#full_vis).to_string()
            );
            let (split_sig, full_sig) = (&split.sig, &full.sig);
            assert_eq!(
                quote!(#split_sig).to_string(),
                quote!(#full_sig).to_string()
            );
        }
        (split, full) => {
            let (split, full) = (split.err().unwrap(), full.err().unwrap());
            assert_eq!(split.to_string(), full.to_string());
            assert_eq!(
                format!("{:?}", split.span().start()),
                format!("{:?}", full.span().start())
            );
        }
    }
}
