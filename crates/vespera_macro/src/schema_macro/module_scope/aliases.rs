//! The `type` aliases a module declares, kept with its [`super::ModuleScope`]
//! as plain data: following an alias (`type_utils::type_default`) used to
//! re-parse the module's file (and, for a module the crate does not have, walk
//! the crate root) on every lookup.

use std::collections::HashMap;

/// What a type default reads off the last segment of a path: whether it has
/// generic (or parenthesized) arguments, and the last segment's ident of its
/// first generic type argument (`Utc` of `DateTime<chrono::Utc>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentArgs {
    pub has_arguments: bool,
    pub zone: Option<String>,
}

impl SegmentArgs {
    /// The arguments of `segment`. The zone is the first `GenericArgument::Type`
    /// of angle-bracketed arguments, when it is a path: its last segment's
    /// ident as written (raw prefix kept).
    pub fn of(segment: &syn::PathSegment) -> Self {
        let zone = match &segment.arguments {
            syn::PathArguments::AngleBracketed(args) => args
                .args
                .iter()
                .find_map(|arg| match arg {
                    syn::GenericArgument::Type(inner) => Some(inner),
                    _ => None,
                })
                .and_then(|inner| match inner {
                    syn::Type::Path(path) => path.path.segments.last(),
                    _ => None,
                })
                .map(|zone| zone.ident.to_string()),
            _ => None,
        };
        Self {
            has_arguments: !segment.arguments.is_none(),
            zone,
        }
    }
}

/// The target of a module-local `type Alias = a::b::Target<..>;`: its path
/// segments (unraw) and the arguments of its last segment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AliasTarget {
    pub segments: Vec<String>,
    pub last: SegmentArgs,
}

/// The alias targets of `items` (the module's items the compiler keeps), by the
/// alias ident as written (a raw `r#Alias` keeps its prefix, as an ident
/// compared with a plain name does): the first alias of a name whose target is
/// a path with at least one segment. An alias of another type (`type F = fn();`)
/// names no target, so a later alias of the same name may.
pub(super) fn alias_targets(items: &[&syn::Item]) -> HashMap<String, AliasTarget> {
    let mut targets = HashMap::new();
    for item in items {
        let syn::Item::Type(alias) = item else {
            continue;
        };
        let syn::Type::Path(target) = alias.ty.as_ref() else {
            continue;
        };
        let Some(last) = target.path.segments.last() else {
            continue;
        };
        targets
            .entry(alias.ident.to_string())
            .or_insert_with(|| AliasTarget {
                segments: target
                    .path
                    .segments
                    .iter()
                    .map(|segment| crate::parser::strip_raw_prefix_owned(segment.ident.to_string()))
                    .collect(),
                last: SegmentArgs::of(last),
            });
    }
    targets
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::bare("DateTime", false, None)]
    #[case::utc("DateTime<Utc>", true, Some("Utc"))]
    #[case::qualified("DateTime<chrono::FixedOffset>", true, Some("FixedOffset"))]
    #[case::lifetime_first("Cow<'a, Utc>", true, Some("Utc"))]
    #[case::non_path("Vec<[u8; 4]>", true, None)]
    #[case::raw("Wrap<r#Utc>", true, Some("r#Utc"))]
    fn segment_args_read_the_first_type_argument(
        #[case] segment: &str,
        #[case] has_arguments: bool,
        #[case] zone: Option<&str>,
    ) {
        let path: syn::TypePath = syn::parse_str(segment).unwrap();
        assert_eq!(
            SegmentArgs::of(path.path.segments.last().unwrap()),
            SegmentArgs {
                has_arguments,
                zone: zone.map(str::to_owned),
            }
        );
    }

    /// The first alias of a name with a path target is kept; non-path targets
    /// leave the name to a later alias; a raw alias keeps its prefix.
    #[test]
    fn alias_targets_keep_the_first_path_alias_of_each_name() {
        let file: syn::File = syn::parse_str(
            "type F = fn(); type F = r#chrono::DateTime<Utc>; type F = u8;\n\
             type r#Raw = u16; struct S; type T = (u8, u8);",
        )
        .unwrap();
        let items: Vec<&syn::Item> = file.items.iter().collect();
        let targets = alias_targets(&items);
        assert_eq!(
            targets["F"],
            AliasTarget {
                segments: vec!["chrono".into(), "DateTime".into()],
                last: SegmentArgs {
                    has_arguments: true,
                    zone: Some("Utc".into()),
                },
            }
        );
        assert_eq!(targets["r#Raw"].segments, ["u16"]);
        assert!(!targets.contains_key("Raw"));
        assert!(!targets.contains_key("T"));
        assert_eq!(targets.len(), 2);
    }

    /// A path target without segments (only built by hand) names no target.
    #[test]
    fn a_target_without_segments_is_skipped() {
        let mut alias: syn::ItemType = syn::parse_quote!(
            type E = u8;
        );
        if let syn::Type::Path(target) = alias.ty.as_mut() {
            target.path.segments.clear();
        }
        let item = syn::Item::Type(alias);
        assert!(alias_targets(&[&item]).is_empty());
    }
}
