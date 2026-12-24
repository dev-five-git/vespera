//! The parameter checks that need the emitted fields: a `rename` /
//! `partial` / `pick` / `relation_adapters` entry naming a field the type
//! does not emit (or cannot apply to) is an error, not a silent no-op.

use std::collections::{HashMap, HashSet};

use syn::punctuated::Punctuated;

use crate::parser::strip_raw_prefix_owned;

use super::super::field_selection::resolve_name;
use super::super::from_model::FieldMapping;
use super::super::garde_paths::{RuleScope, unreadable_garde_path};
use super::super::garde_peers::PeerContext;
use super::super::input::SchemaTypeInput;
use super::super::transformation::{
    unreadable_container_serde_path, unreadable_serde_path, unreadable_wrapped_serde_path,
};
use super::super::validation::{
    ErrorAt, SpannedSource, validate_emitted, validate_unique_field_names,
};

/// What the field loop recorded for the checks.
pub(super) struct Emitted<'a> {
    /// The source names of the emitted fields ([`emitted_source_names`]).
    pub names: &'a HashSet<String>,
    /// Source fields `omit` / `pick` keep that the type still does not
    /// emit, with the reason.
    pub dropped: &'a HashMap<String, &'static str>,
    /// The included SeaORM relation fields.
    pub relation_names: &'a HashSet<String>,
    /// The `relation_adapters` entries a HasOne / BelongsTo field used.
    pub used_adapters: &'a HashSet<String>,
    pub field_mappings: &'a [FieldMapping],
}

/// The source names of the emitted fields (`#[cfg]` twins share one). A
/// `#[cfg]`-removed field is not emitted, so its name is none (R68-SM2-L1).
pub(super) fn emitted_source_names(field_mappings: &[FieldMapping]) -> HashSet<String> {
    field_mappings
        .iter()
        .filter(|mapping| !mapping.removed)
        .map(|mapping| strip_raw_prefix_owned(mapping.source_ident.to_string()))
        .collect()
}

/// The dropped names that no emitted field carries. A `#[cfg]` twin dropped by
/// `omit_default` leaves its sibling twin emitted, so the name is not dropped
/// (R28-SM2-L1: `rename` / `pick` / `partial` used to reject it).
fn names_not_emitted(emitted: &Emitted<'_>) -> HashMap<String, &'static str> {
    emitted
        .dropped
        .iter()
        .filter(|(name, _)| !emitted.names.contains(name.as_str()))
        .map(|(name, reason)| (name.clone(), *reason))
        .collect()
}

pub(super) fn check_emitted(
    input: &SchemaTypeInput,
    partial_fields: Option<&Vec<String>>,
    emitted: &Emitted<'_>,
    source: &syn::ItemStruct,
    at: &SpannedSource<'_>,
    source_type_name: &str,
) -> syn::Result<()> {
    let dropped = names_not_emitted(emitted);
    // Each `pick` name as written (its span and message) with the Rust
    // identifier it resolves to (the `dropped` key), R43-SM5-V1. Without a
    // dropped field no name can be one.
    let mut picked: Vec<(&str, String)> = input
        .pick
        .iter()
        .flatten()
        .filter(|_| !dropped.is_empty())
        .filter_map(|written| {
            resolve_name(source, written)
                .ok()
                .map(|rust| (written.as_str(), rust))
        })
        .collect();
    picked.sort_unstable_by(|a, b| a.1.cmp(&b.1));
    let picked: Vec<(&str, &str)> = picked
        .iter()
        .map(|(written, rust)| (*written, rust.as_str()))
        .collect();
    for (param, names) in [
        (
            "rename",
            input
                .rename
                .iter()
                .flatten()
                .map(|(from, _)| (from.as_str(), from.as_str()))
                .collect::<Vec<_>>(),
        ),
        (
            "partial",
            partial_fields
                .into_iter()
                .flatten()
                .map(|field| (field.as_str(), field.as_str()))
                .collect(),
        ),
        ("pick", picked),
    ] {
        validate_emitted(param, names, &dropped, at)?;
    }
    // `partial` never wraps an (included) relation, whose shape comes from the
    // relation conversion; naming one used to be silently ignored.
    if let Some(field) = partial_fields
        .into_iter()
        .flatten()
        .find(|field| emitted.relation_names.contains(*field))
    {
        return Err(at.error_at("partial", field, format!("`partial` names the SeaORM relation `{field}`, which `partial` never makes optional: omit it (`omit = [\"{field}\"]`) or declare the patch field with `add`")));
    }
    // An adapter only replaces an included HasOne / BelongsTo relation: one
    // for a plain field, a HasMany, or in `multipart` mode used to be
    // silently ignored.
    if let Some((field, _)) = input
        .relation_adapters
        .iter()
        .find(|(field, _)| !emitted.used_adapters.contains(field))
    {
        return Err(at.error_at(
            "relation_adapters",
            field,
            format!(
                "`relation_adapters`: field `{field}` of `{source_type_name}` is not a HasOne / BelongsTo SeaORM relation this type includes{}",
                if input.multipart { " (`multipart` types carry no relations)" } else { "" }
            ),
        ));
    }
    // Only a `rename` target or an `add` field can reuse another field's name.
    if input.rename.is_none() && input.add.is_none() {
        return Ok(());
    }
    validate_unique_field_names(
        emitted
            .field_mappings
            .iter()
            .filter(|mapping| !mapping.removed)
            .map(|mapping| {
                (
                    mapping.new_ident.to_string(),
                    mapping.source_ident.to_string(),
                    mapping.cfg_undecided,
                )
            }),
        input.rename.as_ref(),
        input.add.as_ref(),
        at,
    )
}

/// The source container's serde function path (`#[serde(default = "f")]`)
/// must name an item the call site can read when the DTO carries it: the
/// default helper calls `f` from the DTO's module (R41-B2-01). `carried` is
/// whether the DTO is built from the source (the helper is emitted only then).
pub(super) fn check_container_default_path(
    attrs: &[syn::Attribute],
    carried: bool,
    source_module: &[String],
    call_site: Option<&[String]>,
) -> syn::Result<()> {
    if !carried {
        return Ok(());
    }
    unreadable_container_serde_path(attrs, source_module, call_site).map_or(Ok(()), Err)
}

/// The serde function paths of the emitted fields must name items the call
/// site can read (a private `default_name` of the source module is `E0603` in
/// the DTO emitted elsewhere). A field `peer.wrapped` (`partial` makes it an
/// `Option`) keeps no `default` / `skip_serializing_if` fn path in the DTO.
pub(super) fn check_serde_paths(
    fields: &syn::Fields,
    peer: &PeerContext<'_>,
    source_module: &[String],
    call_site: Option<&[String]>,
) -> syn::Result<()> {
    for field in fields {
        let name = field
            .ident
            .as_ref()
            .map(|ident| strip_raw_prefix_owned(ident.to_string()));
        let check = if name
            .as_ref()
            .is_some_and(|name| peer.wrapped.contains(name))
        {
            unreadable_wrapped_serde_path
        } else {
            unreadable_serde_path
        };
        if emitted_field(field, name.as_ref(), peer)
            && let Some(error) = check(&field.attrs, source_module, call_site)
        {
            return Err(error);
        }
    }
    Ok(())
}

/// Whether the source `field` (named `name`) is emitted in the DTO. A
/// `#[cfg]`-removed twin is never read, so its paths are not checked.
fn emitted_field(field: &syn::Field, name: Option<&String>, peer: &PeerContext<'_>) -> bool {
    !crate::schema_macro::cfg_eval::compiled_out(&field.attrs)
        && name.is_some_and(|name| peer.emitted.contains(name))
}

/// The garde rule paths of the emitted fields must name items the call site can
/// read: a private `check_name` of the source module is E0603 in the DTO
/// emitted elsewhere (SM2-2-M1). `source` is the source module and the names
/// garde binds around the rules (`GardeSource`).
pub(super) fn check_field_garde_paths(
    fields: &syn::Fields,
    peer: &PeerContext<'_>,
    source: RuleScope<'_>,
    call_site: Option<&[String]>,
) -> syn::Result<()> {
    let refused = fields.iter().find_map(|field| {
        let name = field
            .ident
            .as_ref()
            .map(|ident| strip_raw_prefix_owned(ident.to_string()));
        emitted_field(field, name.as_ref(), peer)
            .then(|| unreadable_garde_path(&field.attrs, source, call_site, true))?
    });
    refused.map_or(Ok(()), Err)
}

/// The container's own `#[garde(..)]` is emitted only when the DTO derives
/// `Validate` (`any_garde`), so only then must its paths be readable there.
pub(super) fn check_container_garde_path(
    attrs: &[syn::Attribute],
    any_garde: bool,
    source: RuleScope<'_>,
    call_site: Option<&[String]>,
) -> syn::Result<()> {
    let container: &[syn::Attribute] = if any_garde { attrs } else { &[] };
    unreadable_garde_path(container, source, call_site, false).map_or(Ok(()), Err)
}

/// `#[serde(transparent)]` (copied from the source) is serde's newtype form:
/// it needs exactly one field in the DTO, which `add` / `omit` can change
/// (SM4-02, round 40). `emitted` counts the source fields the DTO keeps in the
/// build (a `#[cfg]`-removed twin is not one).
pub(super) fn check_transparent(
    attrs: &[syn::Attribute],
    input: &SchemaTypeInput,
    emitted: usize,
) -> syn::Result<()> {
    let transparent = attrs
        .iter()
        .filter(|attr| attr.path().is_ident("serde"))
        .any(|attr| {
            attr.parse_args_with(Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
                .is_ok_and(|items| items.iter().any(|meta| meta.path().is_ident("transparent")))
        });
    // A multipart DTO carries no `serde(transparent)` (R41-B2-04): nothing to keep.
    let field_count = emitted + input.add.as_ref().map_or(0, Vec::len);
    if transparent && !input.multipart && field_count != 1 {
        return Err(syn::Error::new(
            input.new_type.span(),
            format!(
                "schema_type!: `{}` would keep the source's `#[serde(transparent)]`, which needs exactly one field, but emits {field_count}: drop `transparent` from the source or keep one field",
                input.new_type
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::one_field_keeps_it(r"#[serde(transparent)]", "Dto from Src", 1, true)]
    #[case::two_fields_refused(r"#[serde(transparent)]", "Dto from Src", 2, false)]
    #[case::no_field_refused(r"#[serde(transparent)]", "Dto from Src", 0, false)]
    #[case::added_field_counts(
        r"#[serde(transparent)]",
        "Dto from Src, add = [(\"extra\": i32)]",
        1,
        false
    )]
    #[case::beside_other_keys(
        r"#[serde(deny_unknown_fields, transparent)]",
        "Dto from Src",
        3,
        false
    )]
    #[case::not_transparent(r"#[serde(deny_unknown_fields)]", "Dto from Src", 3, true)]
    #[case::not_serde(r"#[transparent]", "Dto from Src", 3, true)]
    // R41-B2-04: a multipart DTO never keeps the attribute, whatever its count.
    #[case::multipart_carries_no_transparent(
        r"#[serde(transparent)]",
        "Dto from Src, multipart",
        2,
        true
    )]
    fn transparent_needs_exactly_one_field(
        #[case] attr: &str,
        #[case] dsl: &str,
        #[case] emitted: usize,
        #[case] accepted: bool,
    ) {
        let source: syn::DeriveInput = syn::parse_str(&format!("{attr} struct S;")).unwrap();
        let input: SchemaTypeInput = syn::parse_str(dsl).unwrap();
        assert_eq!(
            check_transparent(&source.attrs, &input, emitted).is_ok(),
            accepted
        );
    }

    /// `dsl` from `src/models/user.rs` (`source`), for a call site in
    /// `crate::routes`: the generated DTO, or its error.
    fn generate(source: &str, dsl: &str) -> syn::Result<String> {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("src").join("models").join("user.rs");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, source).unwrap();
        let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        crate::schema_macro::file_cache::bump_epoch();
        let _call_site = crate::schema_macro::set_test_call_site_module("crate::routes");
        let input: crate::schema_macro::SchemaTypeInput = syn::parse_str(dsl)?;
        crate::schema_macro::generate_schema_type_code(&input, &HashMap::new())
            .map(|(tokens, _)| tokens.to_string())
    }

    /// R65-SM2-M1: `partial` wraps the field, and its `default` / `skip_serializing_if`
    /// fns are dropped from the DTO, so a private fn of the source module is no
    /// unreadable path there (it used to be refused as `E0603`).
    #[test]
    fn partial_drops_the_private_default_and_skip_fns_from_the_check() {
        let source = "pub struct Model {\n    pub id: i32,\n    #[serde(default = \"default_role\", skip_serializing_if = \"is_blank\")]\n    pub role: String,\n}\nfn default_role() -> String {\n    String::from(\"user\")\n}\nfn is_blank(value: &String) -> bool {\n    value.is_empty()\n}\n";
        let generated = generate(
            source,
            "UserPatch from crate::models::user::Model, partial = [\"role\"]",
        );
        assert!(generated.is_ok(), "{generated:?}");
    }

    /// The codec paths (`with`) of a wrapped field are still read by the DTO's
    /// adapters, so a private module of the source one is still refused.
    #[test]
    fn partial_keeps_the_private_codec_path_checked() {
        let source = "pub struct Model {\n    pub id: i32,\n    #[serde(with = \"private\")]\n    pub role: String,\n}\nmod private {\n    pub fn serialize<S: serde::Serializer>(value: &String, serializer: S) -> Result<S::Ok, S::Error> {\n        serializer.serialize_str(value)\n    }\n    pub fn deserialize<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {\n        <String as serde::Deserialize>::deserialize(deserializer)\n    }\n}\n";
        let error = generate(
            source,
            "UserPatch from crate::models::user::Model, partial = [\"role\"]",
        );
        let message = error.err().map(|err| err.to_string()).unwrap_or_default();
        assert!(
            message.contains("serde path `private` names an item private to its module"),
            "{message}"
        );
    }

    /// SM2-2-M1: a `custom(check_name)` garde rule names the private
    /// `check_name` of the source module. The DTO's `impl Validate` is emitted at
    /// the call site, where it would be `E0603`: a spanned refusal instead. A
    /// `pub(crate)` fn is readable there and passes.
    #[test]
    fn private_garde_custom_fn_is_refused_at_the_call_site() {
        let source = "pub struct Model {\n    pub id: i32,\n    #[garde(custom(check_name))]\n    pub role: String,\n}\nfn check_name(value: &String, _: &()) -> Result<(), garde::Error> {\n    Ok(())\n}\n";
        let error = generate(source, "UserDto from crate::models::user::Model");
        let message = error.err().map(|err| err.to_string()).unwrap_or_default();
        assert!(
            message.contains(
                "garde path `check_name` names an item private to its module: make it `pub(crate)`"
            ),
            "{message}"
        );
    }

    #[test]
    fn pub_crate_garde_custom_fn_passes_at_the_call_site() {
        let source = "pub struct Model {\n    pub id: i32,\n    #[garde(custom(check_name))]\n    pub role: String,\n}\npub(crate) fn check_name(value: &String, _: &()) -> Result<(), garde::Error> {\n    Ok(())\n}\n";
        let generated = generate(source, "UserDto from crate::models::user::Model");
        assert!(generated.is_ok(), "{generated:?}");
    }
}
