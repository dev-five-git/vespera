//! Cycle-2 round-1 audit hypotheses, each settled by a test: a confirmed one
//! fails on the base commit and passes after its fix; a ruled-out one asserts
//! the behaviour that rules it out.
use std::collections::HashMap;

use crate::metadata::StructMetadata;

use super::{SchemaInput, SchemaTypeInput, generate_schema_code, generate_schema_type_code};

fn storage(definition: &str) -> HashMap<String, StructMetadata> {
    HashMap::from([(
        "S".to_string(),
        StructMetadata::new("S".to_string(), definition.to_string()),
    )])
}

fn schema_out(definition: &str, dsl: &str) -> Result<String, String> {
    let input: SchemaInput = syn::parse_str(dsl).map_err(|err| err.to_string())?;
    generate_schema_code(&input, &storage(definition))
        .map(|tokens| tokens.to_string())
        .map_err(|err| err.to_string())
}

fn dto_out(definition: &str, dsl: &str) -> Result<String, String> {
    let input: SchemaTypeInput = syn::parse_str(dsl).map_err(|err| err.to_string())?;
    generate_schema_type_code(&input, &storage(definition))
        .map(|(tokens, _)| tokens.to_string())
        .map_err(|err| err.to_string())
}

/// `schema!` and `schema_type!` both drop a field named by its raw JSON
/// spelling (`r#type`); `schema!` used to refuse it as missing.
#[test]
fn raw_json_name_omit_agrees_in_schema_and_schema_type() {
    let def = "pub struct S { #[serde(rename = \"r#type\")] pub kind: i32, pub id: i32 }";
    let schema = schema_out(def, "S, omit = [\"r#type\"]").expect("schema! omits the field");
    let dto = dto_out(def, "D from S, omit = [\"r#type\"]").expect("schema_type! omits the field");
    assert!(!schema.contains("kind"), "{schema}");
    assert!(!dto.contains("kind"), "{dto}");
}

/// A user type named `Option` is not the std `Option`: `partial` wraps it.
#[test]
fn user_option_type_is_wrapped_by_partial_like_any_type() {
    let def = "pub struct S { pub x: crate::types::Option<i32>, pub id: i32 }";
    let dto = dto_out(def, "D from S, partial").expect("generated");
    assert!(
        dto.contains("Option < crate :: types :: Option < i32 > >"),
        "{dto}"
    );
}

/// `std::primitive::f64` compares as the float it names: `5.0` and `5` are one
/// default; `6.0` differs.
#[test]
fn qualified_f64_default_compares_as_a_float() {
    let equal = "pub struct S { #[sea_orm(default_value = 5)] #[schema(default = 5.0)] pub x: std::primitive::f64, pub id: i32 }";
    let differs = "pub struct S { #[sea_orm(default_value = 5)] #[schema(default = 6.0)] pub x: std::primitive::f64, pub id: i32 }";
    let ok = dto_out(equal, "D from S").expect("equal values are one default");
    assert!(!ok.contains("compile_error"), "{ok}");
    let refused = dto_out(differs, "D from S").expect("generated with an error");
    assert!(refused.contains("compile_error"), "{refused}");
}

/// `self.len()` in a garde expression is a method call, not a read of the
/// sibling field `len`, so omitting `len` is fine.
#[test]
fn self_method_call_is_not_a_garde_peer() {
    let def = "pub struct S { pub len: usize, #[garde(custom(f(&self.len())))] pub name: String }";
    let dto = dto_out(def, "D from S, omit = [\"len\"]");
    assert!(dto.is_ok(), "{dto:?}");
}

/// A feature-gated codec on a `partial` field keeps its predicate: its
/// `Option` adapters are gated by the same `cfg`, and the field carries the
/// codec under `cfg_attr`. (Before the fix the codec was dropped, so the DTO
/// wire format differed from the source under the feature.)
#[test]
fn cfg_codec_on_a_partial_field_keeps_its_predicate() {
    let def = "pub struct S { #[schema(value_type = i32)] #[cfg_attr(feature = \"x\", serde(with = \"wire\"))] pub f: i32, pub id: i32 }";
    let dto = dto_out(def, "D from S, partial").expect("generated");
    assert!(
        dto.contains("# [cfg (feature = \"x\")] # [doc (hidden)]"),
        "{dto}"
    );
    assert!(
        dto.contains("serialize_with = \"__vespera_1_D_f_c0_ser\""),
        "{dto}"
    );
}
