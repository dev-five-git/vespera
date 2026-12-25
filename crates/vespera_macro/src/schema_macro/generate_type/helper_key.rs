//! The names of the helper functions a `schema_type!` writes beside its DTO:
//! the key a `#[cfg]` twin's helpers get (R44-SM2-L1), and the path another
//! module names a DTO's helper by.

use crate::gather::Gather as _;
use std::collections::HashSet;

use crate::parser::strip_raw_prefix_owned;

/// The key the helpers of field `index` (named `name`, one of several `#[cfg]`
/// twins) are generated under: `{name}_{index}`, bumped with `_` while a field
/// of the source struct already has that name. Without the bump a real field
/// `owner_1` collided with the twin `owner` at index 1 (`default_Dto_owner_1`
/// and `__vespera_Dto_owner_1_ser` declared twice, E0428).
pub fn twin_helper_key(fields: &syn::Fields, name: &str, index: usize) -> String {
    let taken: HashSet<String> = fields
        .iter()
        .filter_map(|field| field.ident.as_ref())
        .map(|ident| strip_raw_prefix_owned(ident.to_string()))
        .collect();
    let mut key = format!("{name}_{index}");
    while taken.contains(&key) {
        key.push('_');
    }
    key
}

/// The path of the helper function `segments` names in a serde attribute of a
/// DTO declared in `module_path`: a container default
/// (`__vespera_<DTO>_default`), a codec adapter of a `partial` field
/// (`__vespera_<n>_<DTO>_<field>_ser` / `_de`) or a column default
/// (`default_<n>_<DTO>_<field>`, `n` the length of the DTO's name). The macro
/// wrote it beside the DTO, so no file shows it: a DTO derived from that DTO
/// used to name it bare, or through the module's external glob import (E0425).
/// `None` for any other name, and outside the crate's module tree.
pub(in crate::schema_macro) fn generated_beside(
    segments: &[String],
    module_path: &[String],
) -> Option<Vec<String>> {
    let [name] = segments else {
        return None;
    };
    let column_default = || {
        let (len, rest) = name.strip_prefix("default_")?.split_once('_')?;
        rest.get(len.parse().ok()?..)
    };
    let generated = name.starts_with("__vespera_")
        || column_default().is_some_and(|rest| rest.starts_with('_'));
    let in_crate = module_path.first().is_some_and(|root| root == "crate");
    (generated && in_crate).then(|| module_path.iter().chain([name]).cloned().into_list())
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::container_default(&["__vespera_Dto_default"], true)]
    #[case::codec(&["__vespera_3_Dto_at_ser"], true)]
    #[case::column_default(&["default_3_Dto_count"], true)]
    // The DTO's name holds a `_`; the length tells where it ends.
    #[case::underscored_dto(&["default_5_A_Dto_id"], true)]
    #[case::non_ascii_dto(&["default_6_메모_id"], true)]
    #[case::user_fn(&["default_count"], false)]
    #[case::length_of_another_name(&["default_4_Dto_count"], false)]
    #[case::length_past_the_name(&["default_30_Dto_count"], false)]
    #[case::length_inside_a_character(&["default_2_메모_id"], false)]
    #[case::length_alone(&["default_3_Dto"], false)]
    #[case::path(&["codecs", "__vespera_Dto_default"], false)]
    fn generated_helpers_are_named_beside_their_dto(
        #[case] segments: &[&str],
        #[case] generated: bool,
    ) {
        let owned =
            |names: &[&str]| -> Vec<String> { names.iter().map(ToString::to_string).collect() };
        let module = owned(&["crate", "models"]);
        let beside = [module.clone(), owned(segments)].concat();
        assert_eq!(
            generated_beside(&owned(segments), &module),
            generated.then_some(beside)
        );
        // A module that is not located in the crate: the name stays as written.
        assert_eq!(generated_beside(&owned(segments), &[]), None);
    }

    #[rstest]
    #[case::unused_name("struct S { owner: i32, owner_2: i32 }", "owner_1")]
    #[case::real_field_takes_the_key("struct S { owner: i32, owner_1: i32 }", "owner_1_")]
    #[case::bumped_key_is_taken_too("struct S { owner_1: i32, owner_1_: i32 }", "owner_1__")]
    #[case::raw_identifier_counts("struct S { r#owner_1: i32 }", "owner_1_")]
    fn twin_key_matches_no_source_field(#[case] source: &str, #[case] expected: &str) {
        let item: syn::ItemStruct = syn::parse_str(source).unwrap();
        assert_eq!(twin_helper_key(&item.fields, "owner", 1), expected);
    }
}
