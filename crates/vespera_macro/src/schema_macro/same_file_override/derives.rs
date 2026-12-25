//! Whether a call-site struct derives `Schema`: a plain `derive(..)`, or one
//! behind a `cfg_attr(p, ..)` unless `p` is known false (R32-SM3-L2). A
//! `cfg_attr`-gated derive is taken as active, the conservative side for the
//! refusal of an adapter that does not derive `Schema`.

use crate::gather::Gather as _;
use syn::punctuated::Punctuated;

use crate::schema_macro::cfg_eval::{cfg_attr_metas, statically_false};

type DerivePaths = Punctuated<syn::Path, syn::Token![,]>;

/// Whether a struct with `attrs` has `Schema` in one of its `derive`s.
pub(super) fn derives_schema(attrs: &[syn::Attribute]) -> bool {
    derive_paths(attrs)
        .iter()
        .any(|path| path.segments.last().is_some_and(|s| s.ident == "Schema"))
}

/// The paths of every `derive(..)` among `attrs`, plain or under a `cfg_attr`
/// whose predicate (a nested one combined with its outer one, R48-SM3-L1) is
/// not known false.
fn derive_paths(attrs: &[syn::Attribute]) -> Vec<syn::Path> {
    let plain = attrs
        .iter()
        .filter(|attr| attr.path().is_ident("derive"))
        .flat_map(|attr| paths(attr.parse_args_with(DerivePaths::parse_terminated)));
    let under_cfg_attr = cfg_attr_metas(attrs)
        .into_iter()
        .filter(|(predicate, meta)| meta.path().is_ident("derive") && !statically_false(predicate))
        .flat_map(|(_, meta)| {
            meta.require_list().map_or_else(
                |_| Vec::new(),
                |list| paths(list.parse_args_with(DerivePaths::parse_terminated)),
            )
        });
    plain.chain(under_cfg_attr).into_list()
}

/// The paths of a parsed derive list (an unparseable one derives nothing).
fn paths(parsed: syn::Result<DerivePaths>) -> Vec<syn::Path> {
    parsed
        .map(|list| list.into_iter().into_list())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::super::choose_same_file;
    use super::*;
    use crate::metadata::StructMetadata;

    #[rstest]
    #[case::plain("#[derive(Debug, vespera::Schema)] struct S { id: i32 }", true)]
    #[case::cfg_attr_true(
        "#[cfg_attr(all(), derive(vespera::Schema))] struct S { id: i32 }",
        true
    )]
    #[case::cfg_attr_unknown(
        "#[cfg_attr(feature = \"openapi\", derive(vespera::Schema))] struct S { id: i32 }",
        true
    )]
    #[case::cfg_attr_false("#[cfg_attr(any(), derive(vespera::Schema))] struct S {}", false)]
    #[case::cfg_attr_without_schema("#[cfg_attr(all(), derive(Debug))] struct S {}", false)]
    #[case::cfg_attr_without_derive("#[cfg_attr(all(), serde(default))] struct S {}", false)]
    #[case::cfg_attr_unparseable("#[cfg_attr(feature = \"openapi\")] struct S {}", false)]
    #[case::cfg_attr_bare_derive("#[cfg_attr(all(), derive)] struct S {}", false)]
    #[case::unparseable_derive("#[derive(1)] struct S {}", false)]
    #[case::other_attr("#[serde(rename_all = \"camelCase\")] struct S {}", false)]
    fn derives_schema_sees_plain_and_cfg_attr_derives(
        #[case] definition: &str,
        #[case] expected: bool,
    ) {
        let item: syn::ItemStruct = syn::parse_str(definition).unwrap();
        assert_eq!(derives_schema(&item.attrs), expected);
    }

    /// A call-site struct whose `Schema` derive sits behind `cfg_attr` is the
    /// listed adapter, not the storage's copy (its fields come from the file).
    #[test]
    fn cfg_attr_derived_file_struct_wins_over_storage() {
        let stored = StructMetadata::new(
            "UserInArticle".to_string(),
            "struct UserInArticle { pub name: String }".to_string(),
        );
        let file = "#[cfg_attr(feature = \"openapi\", derive(vespera::Schema))] \
                    struct UserInArticle { pub id: i32 }";
        let (item, from) = choose_same_file(Some(file), Some(&stored)).unwrap();
        assert!(from.is_none());
        assert_eq!(
            item.fields.iter().next().unwrap().ident.as_ref().unwrap(),
            "id"
        );
    }
}
