//! Round-59 same-file adapter fixes: a `default = "path"` next to `skip` /
//! `skip_deserializing` / a bare `default` makes serde call the path, so such a
//! field of a non-`Default` type gets no `Default` check (R59-SM5-H1).

use super::*;

/// R59-SM5-H1: the proxy's `Deserialize` of a `skip` / `skip_deserializing`
/// field that also names `default = "path"` (same attribute, split attributes,
/// or the other order) never calls `Default::default()`, so a non-`Default`
/// type gets no check and the adapter compiles. The plain `skip` control field
/// in the same struct still gets its check, so the walk did run.
#[test]
fn proxy_skips_the_default_check_when_a_path_default_is_named() {
    let dto: syn::ItemStruct = syn::parse_str(
        "pub struct UserInArticle { pub id: i32, \
         #[serde(skip_deserializing, default = \"fresh_token\")] pub token: Token, \
         #[serde(skip, default = \"fresh_code\")] pub code: Code, \
         #[serde(default = \"fresh_note\", skip)] pub note: Note, \
         #[serde(skip)] #[serde(default = \"fresh_title\")] pub title: Title, \
         #[serde(skip)] pub secret: Secret }",
    )
    .unwrap();
    let fields: Vec<&syn::Field> = dto.fields.iter().collect();
    let proxy_ident = syn::Ident::new("__VesperaProxy", proc_macro2::Span::call_site());
    let (_body, items) = deserialize_items(&dto.ident, &proxy_ident, &fields, &dto_serde(&dto));
    let items = items.to_string();
    assert!(
        items.contains("assert_default :: < Secret >"),
        "control field lost its check: {items}"
    );
    for ty in ["Token", "Code", "Note", "Title"] {
        assert!(
            !items.contains(&format!("assert_default :: < {ty} >")),
            "{ty} must need no Default: {items}"
        );
    }
}
