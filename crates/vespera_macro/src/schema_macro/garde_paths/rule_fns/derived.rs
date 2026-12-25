//! Whether the text of a struct shows what its `#[derive(Schema)]` will
//! write: `schema_type!` names the functions of a struct read from its file
//! before that derive has run.

use crate::gather::Gather as _;
use syn::ext::IdentExt;
use syn::punctuated::Punctuated;

use super::super::super::module_scope::{Resolved, inert, resolve_name, under_attribute_macro};

/// The helper attributes of the derives a model carries beside `Schema`,
/// each with the derives that declare it. rustc refuses an attribute macro
/// used under a name a derive of the item declares (E0659), so on a struct
/// that lists one of these derives the name is a helper. On any other,
/// `use tools::rewrite as sea_orm;` runs the macro (built, cycle 2 round 12).
const HELPERS: [(&str, &[&str]); 3] = [
    (
        "sea_orm",
        &[
            "DeriveEntityModel",
            "DeriveModel",
            "DeriveActiveModel",
            "DeriveIntoActiveModel",
            "DerivePartialModel",
            "FromQueryResult",
        ],
    ),
    (
        "diesel",
        &[
            "Queryable",
            "QueryableByName",
            "Selectable",
            "Insertable",
            "AsChangeset",
            "Identifiable",
            "Associations",
        ],
    ),
    ("sqlx", &["FromRow", "Type", "Encode", "Decode"]),
];

/// The attribute macros that stand above the derives of a model and hand it
/// on with its fields and its `#[garde(..)]` rules as written: they read
/// attributes of their own and write serde's.
const KEEPING: [[&str; 2]; 3] = [
    ["serde_with", "serde_as"],
    ["serde_with", "skip_serializing_none"],
    ["typeshare", "typeshare"],
];

/// Whether `attrs` hold an unconditional `#[derive(..)]` of vespera's
/// `Schema` that receives the struct as the text shows it:
/// `vespera::Schema`, `::vespera::Schema`, or a name the module at
/// `module_path` imports from there (`use vespera::Schema as S;`). A name
/// that reaches it another way (a glob, a re-export) is not followed, and a
/// `cfg_attr(.., derive(Schema))` is not read: the rule is then copied.
///
/// So is the rule of a struct with an attribute above that derive that may
/// be an attribute macro which rewrites it (`#[sea_orm::model]`, anything
/// neither [`inert`], nor a helper of a derive of the struct ([`HELPERS`]),
/// nor one of [`KEEPING`]): the macro runs first, and the derive writes its
/// functions for what the macro returned (cycle 2 round 10: one that rewrote
/// a rule left the DTO naming a function the derive never wrote, E0599, where
/// the rule used to be copied). An attribute below the derive is expanded
/// after it: the derive has run by then, on the struct as written (built with
/// a real macro in both positions, cycle 2 round 11).
///
/// A macro on a `mod` around the struct receives the struct too
/// ([`under_attribute_macro`]; round 11: the same E0599 for
/// `#[rewrite] mod models { .. }`, at any depth).
pub(super) fn derives_schema(attrs: &[syn::Attribute], module_path: &[String]) -> bool {
    let names = |path: &syn::Path, item: [&str; 2]| {
        item_path(path, module_path).is_some_and(|path| path == item)
    };
    let is_schema = |path: &syn::Path| names(path, ["vespera", "Schema"]);
    let derives = |attr: &syn::Attribute| derived_paths(attr).iter().any(is_schema);
    let keeps = |attr: &syn::Attribute| {
        inert(&attr.meta)
            || declared_by_a_derive(attr, attrs)
            || KEEPING.into_iter().any(|item| names(attr.path(), item))
    };
    let mut above = attrs.iter().take_while(|attr| !derives(attr));
    attrs.iter().any(derives) && above.all(keeps) && !under_attribute_macro(module_path)
}

/// The path of the item the module at `module_path` names by `path`, from
/// the name of its crate on. `None` for a single name the module does not
/// name.
fn item_path(path: &syn::Path, module_path: &[String]) -> Option<Vec<String>> {
    let mut segments: Vec<String> = path
        .segments
        .iter()
        .map(|segment| segment.ident.unraw().to_string())
        .into_list();
    if path.leading_colon.is_none() {
        match resolve_name(&segments, module_path) {
            Resolved::Path(resolved) => segments = resolved,
            // `vespera::Schema` where the module names no `vespera`.
            Resolved::Unknown if segments.len() > 1 => {}
            Resolved::Unknown => return None,
        }
    }
    segments.retain(|segment| !segment.is_empty());
    Some(segments)
}

/// The paths a `#[derive(..)]` lists (none for any other attribute).
fn derived_paths(attr: &syn::Attribute) -> Punctuated<syn::Path, syn::Token![,]> {
    if attr.path().is_ident("derive") {
        attr.parse_args_with(Punctuated::parse_terminated)
            .unwrap_or_default()
    } else {
        Punctuated::new()
    }
}

/// Whether `attr` is the helper of a derive among `attrs` ([`HELPERS`]).
fn declared_by_a_derive(attr: &syn::Attribute, attrs: &[syn::Attribute]) -> bool {
    let helper = HELPERS
        .iter()
        .find(|(name, _)| attr.path().is_ident(name))
        .map(|(_, derives)| derives);
    helper.is_some_and(|derives| {
        let mut listed = attrs.iter().flat_map(derived_paths);
        listed.any(|path| {
            let name = path.segments.last().map(|last| last.ident.to_string());
            name.is_some_and(|name| derives.contains(&name.as_str()))
        })
    })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::super::tests::{crate_with, item};
    use super::*;

    /// An attribute above the derive leaves the text of the struct the one the
    /// derive sees when it is no macro, or one known to keep the rules: the
    /// helper of another derive of the struct, wherever that one stands, and
    /// `serde_with`'s attributes, which have to stand above the derives.
    #[rstest]
    #[case::sea_orm("#[sea_orm(x)] #[derive(DeriveEntityModel, vespera::Schema)]", true)]
    #[case::declared_below(
        "#[sea_orm(x)] #[derive(vespera::Schema)] #[derive(sea_orm::FromQueryResult)]",
        true
    )]
    #[case::diesel("#[diesel(x)] #[derive(diesel::Queryable, vespera::Schema)]", true)]
    #[case::sqlx("#[sqlx(x)] #[derive(vespera::Schema, sqlx::FromRow)]", true)]
    #[case::another_derive("#[diesel(x)] #[derive(sqlx::FromRow, vespera::Schema)]", false)]
    #[case::no_derive("#[sqlx(x)] #[derive(vespera::Schema)]", false)]
    #[case::a_macro_of_the_crate(
        "#[sea_orm::model] #[derive(DeriveEntityModel, vespera::Schema)]",
        false
    )]
    #[case::serde_as("#[serde_with::serde_as] #[derive(vespera::Schema)]", true)]
    #[case::rooted(
        "#[::serde_with::skip_serializing_none] #[derive(vespera::Schema)]",
        true
    )]
    #[case::imported("#[serde_as] #[typeshare] #[derive(vespera::Schema)]", true)]
    #[case::imported_from_another_crate(
        "#[skip_serializing_none] #[derive(vespera::Schema)]",
        false
    )]
    #[case::not_imported("#[apply(x)] #[derive(vespera::Schema)]", false)]
    #[case::one_that_adds_attributes("#[serde_with::apply(x)] #[derive(vespera::Schema)]", false)]
    fn attributes_above_the_derive(#[case] attrs: &str, #[case] expected: bool) {
        let (_dir, _guard) = crate_with(
            "use serde_with::serde_as; use typeshare::typeshare; \
             use tools::rewrite as skip_serializing_none;",
        );
        let module = ["crate", "models"].map(String::from);
        let item = item(&format!("{attrs} struct S;"));
        assert_eq!(derives_schema(&item.attrs, &module), expected, "{attrs}");
    }
}
