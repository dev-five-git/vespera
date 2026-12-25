//! Names serde's `camelCase` cannot take.

use crate::gather::Gather as _;
use proc_macro2::TokenStream;
use quote::{ToTokens, quote};

use super::RenameAll;
use crate::parser::schema::{SerdeSide, extract_field_rename_for, rename_field};
use crate::schema_macro::cfg_eval::cfg_attr_metas;

/// `#[serde(rename(..))]` for the sides of a field called `name` on which serde's own
/// `camelCase` panics: it cuts one byte off the name, and that is no character of `이름`.
/// The key is the one the document shows. `None` for any other name, and for a side
/// `attrs` rename.
pub fn camel_case_pin(
    name: &str,
    attrs: &[syn::Attribute],
    rename_all: &RenameAll,
) -> Option<TokenStream> {
    let first = name.trim_start_matches('_').chars().next()?;
    if first.is_ascii() {
        return None;
    }
    let is_serde = |path: &syn::Path| path.is_ident("serde");
    let serde = attrs.iter().filter(|attr| is_serde(attr.path()));
    let serde: Vec<syn::Attribute> = serde.cloned().into_list();
    // The DTO repeats a conditional name: one more would be a duplicate.
    let conditional = cfg_attr_metas(attrs).iter().any(|(_, meta)| {
        is_serde(meta.path()) && meta.to_token_stream().to_string().contains("rename")
    });
    let key = |rule: Option<&str>, side: SerdeSide| {
        let panics = rule == Some("camelCase") && !conditional;
        (panics && extract_field_rename_for(&serde, side).is_none())
            .then(|| rename_field(name, rule))
    };
    let written = key(rename_all.serialize.as_deref(), SerdeSide::Serialize);
    let read = key(rename_all.deserialize.as_deref(), SerdeSide::Deserialize);
    let written = written.map(|key| quote!(serialize = #key));
    let sides = written
        .into_iter()
        .chain(read.map(|key| quote!(deserialize = #key)));
    let sides: Vec<TokenStream> = sides.into_list();
    (!sides.is_empty()).then(|| quote! { #[serde(rename(#(#sides),*))] })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    const BOTH: [Option<&str>; 2] = [Some("camelCase"); 2];

    #[rstest]
    #[case::hangul("이름", "", BOTH, "serialize = \"이름\" , deserialize = \"이름\"")]
    #[case::words(
        "이름_전체",
        "",
        BOTH,
        "serialize = \"이름전체\" , deserialize = \"이름전체\""
    )]
    #[case::behind_an_underscore(
        "_이름",
        "",
        BOTH,
        "serialize = \"이름\" , deserialize = \"이름\""
    )]
    #[case::one_side_in_camel_case(
        "이름",
        "",
        [Some("PascalCase"), Some("camelCase")],
        "deserialize = \"이름\""
    )]
    #[case::one_side_renamed(
        "이름",
        "#[serde(rename(serialize = \"name\"))]",
        BOTH,
        "deserialize = \"이름\""
    )]
    #[case::a_form_name(
        "이름",
        "#[form_data(field_name = \"name\")]",
        BOTH,
        "serialize = \"이름\" , deserialize = \"이름\""
    )]
    #[case::renamed("이름", "#[serde(rename = \"name\")]", BOTH, "")]
    #[case::renamed_under_a_condition(
        "이름",
        "#[cfg_attr(unix, serde(rename = \"name\"))]",
        BOTH,
        ""
    )]
    #[case::another_condition(
        "이름",
        "#[cfg_attr(unix, serde(default))]",
        BOTH,
        "serialize = \"이름\" , deserialize = \"이름\""
    )]
    #[case::another_rule("이름", "", [Some("snake_case"), None], "")]
    #[case::latin("name이", "", BOTH, "")]
    #[case::nothing("_", "", BOTH, "")]
    fn a_side_serde_panics_on_is_pinned(
        #[case] name: &str,
        #[case] attrs: &str,
        #[case] rules: [Option<&str>; 2],
        #[case] expected: &str,
    ) {
        let field = syn::parse_str::<syn::ItemStruct>(&format!("struct S {{ {attrs} a: u8 }}"));
        let field = field.unwrap().fields.into_iter().next().unwrap();
        let [serialize, deserialize] = rules.map(|rule| rule.map(str::to_owned));
        let rules = RenameAll {
            serialize,
            deserialize,
        };
        let pin = camel_case_pin(name, &field.attrs, &rules).map(|pin| pin.to_string());
        let wanted = (!expected.is_empty()).then(|| format!("# [serde (rename ({expected}))]"));
        assert_eq!(pin, wanted);
    }
}
