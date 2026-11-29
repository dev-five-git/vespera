//! Round-57 (R57-SM3-L1): the serde function paths of a `cfg_attr(p, serde(..))`
//! item are judged like a plain `serde(..)` one (the DTO keeps that attribute),
//! unless `p` is statically false (the compiler drops the item).

use rstest::rstest;

use super::tests::serde_path_crate;
use super::*;

#[rstest]
#[case::all_true(r#"#[cfg_attr(all(), serde(default = "default_name"))]"#, true)]
#[case::unknown_predicate(r#"#[cfg_attr(unix, serde(default = "default_name"))]"#, true)]
#[case::statically_false(r#"#[cfg_attr(any(), serde(default = "default_name"))]"#, false)]
#[case::nested_true(
    r#"#[cfg_attr(all(), cfg_attr(all(), serde(default = "default_name")))]"#,
    true
)]
#[case::nested_false(
    r#"#[cfg_attr(all(), cfg_attr(any(), serde(default = "default_name")))]"#,
    false
)]
#[case::public_import(r#"#[cfg_attr(all(), serde(serialize_with = "ser"))]"#, false)]
#[case::bare_serde(r"#[cfg_attr(all(), serde)]", false)]
fn unreadable_serde_path_reads_cfg_attr_items(#[case] attr: &str, #[case] refused: bool) {
    let (_dir, _guard) = serde_path_crate();
    let attrs = syn::parse_str::<syn::DeriveInput>(&format!("{attr} struct S;"))
        .unwrap()
        .attrs;
    let module = ["crate", "models", "user"].map(String::from);
    let call_site = ["crate", "routes"].map(String::from);
    let error = unreadable_serde_path(&attrs, &module, Some(&call_site));
    assert_eq!(error.is_some(), refused, "{error:?}");
}

/// A container's DTO keeps no `cfg_attr` serde item, so its default path is
/// judged only when it is a plain `serde(..)` one.
#[rstest]
#[case::plain_private(r#"#[serde(default = "default_name")]"#, true)]
#[case::cfg_attr_active(r#"#[cfg_attr(all(), serde(default = "default_name"))]"#, false)]
fn container_check_judges_only_plain_serde_items(#[case] attr: &str, #[case] refused: bool) {
    let (_dir, _guard) = serde_path_crate();
    let attrs = syn::parse_str::<syn::DeriveInput>(&format!("{attr} struct S;"))
        .unwrap()
        .attrs;
    let module = ["crate", "models", "user"].map(String::from);
    let call_site = ["crate", "routes"].map(String::from);
    let error = unreadable_container_serde_path(&attrs, &module, Some(&call_site));
    assert_eq!(error.is_some(), refused, "{error:?}");
}
