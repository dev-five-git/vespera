//! Round 59 (R59-CJ2-L1): a repeated key in a plain map (the `components`
//! maps, `properties`, `$defs`, `discriminator.mapping`) or in a schema value
//! payload (`default`, `example`, `examples`, `enum`) is refused
//! (`duplicate field`), as the duplicate-refusing readers refuse one under
//! `paths` / `webhooks` and in operation schemas, instead of keeping the last
//! value silently. Input with no repeated key is unchanged.

use super::*;
use rstest::rstest;
use serde_json::json;

fn load_components(json: &str) -> Result<Components, String> {
    serde_json::from_str::<Components>(json).map_err(|error| error.to_string())
}

#[rstest]
#[case::schemas(r#"{"schemas":{"A":{"type":"string"},"A":{"type":"integer"}}}"#, "A")]
#[case::responses(
    r#"{"responses":{"R":{"description":"a"},"R":{"description":"b"}}}"#,
    "R"
)]
#[case::parameters(
    r#"{"parameters":{"p":{"name":"p","in":"query"},"p":{"name":"p","in":"path"}}}"#,
    "p"
)]
#[case::examples(r#"{"examples":{"e":{"value":1},"e":{"value":2}}}"#, "e")]
#[case::request_bodies(r#"{"requestBodies":{"b":{"content":{}},"b":{"content":{}}}}"#, "b")]
#[case::headers(r#"{"headers":{"h":{},"h":{}}}"#, "h")]
#[case::links(r#"{"links":{"l":{"operationId":"a"},"l":{"operationId":"b"}}}"#, "l")]
#[case::link_nested_key(
    r#"{"links":{"l":{"operationId":"a","operationId":"b"}}}"#,
    "operationId"
)]
#[case::link_nested_parameters(r#"{"links":{"l":{"parameters":{"p":1,"p":2}}}}"#, "p")]
#[case::security_schemes(
    r#"{"securitySchemes":{"s":{"type":"http","scheme":"bearer"},"s":{"type":"http","scheme":"basic"}}}"#,
    "s"
)]
#[case::path_items(r#"{"pathItems":{"p":{},"p":{}}}"#, "p")]
#[case::extension_name_in_schemas(r#"{"schemas":{"x-a":{},"x-a":{}}}"#, "x-a")]
fn components_map_refuses_a_repeated_key(#[case] json: &str, #[case] key: &str) {
    let error = load_components(json).expect_err("a repeated key must be refused");
    assert!(
        error.contains(&format!("duplicate field `{key}`")),
        "{error}"
    );
}

#[rstest]
#[case::properties(
    r#"{"type":"object","properties":{"a":{"type":"string"},"a":{"type":"integer"}}}"#,
    "a"
)]
#[case::defs(r#"{"$defs":{"D":{"type":"string"},"D":{"type":"integer"}}}"#, "D")]
#[case::default_payload(r#"{"default":{"a":1,"a":2}}"#, "a")]
#[case::example_payload(r#"{"example":{"a":1,"a":2}}"#, "a")]
#[case::examples_payload(r#"{"examples":[{"a":1,"a":2}]}"#, "a")]
#[case::enum_payload(r#"{"enum":[{"a":1,"a":2}]}"#, "a")]
#[case::discriminator_mapping(
    r#"{"discriminator":{"propertyName":"t","mapping":{"a":"x","a":"y"}}}"#,
    "a"
)]
fn schema_map_refuses_a_repeated_key(#[case] json: &str, #[case] key: &str) {
    let expected = format!("duplicate field `{key}`");
    let schema_error = serde_json::from_str::<Schema>(json)
        .expect_err("a repeated key must be refused")
        .to_string();
    assert!(schema_error.contains(&expected), "{schema_error}");

    let ref_error = serde_json::from_str::<SchemaRef>(json)
        .expect_err("a repeated key must be refused")
        .to_string();
    assert!(ref_error.contains(&expected), "{ref_error}");
}

/// A repeated key inside a schema is refused at the component level too, so
/// `components.schemas` no longer loads the last of two same-named schemas.
#[test]
fn duplicate_component_schema_name_is_refused() {
    let json = r#"{"schemas":{"A":{"type":"string"},"A":{"type":"integer"}}}"#;
    let error = load_components(json).expect_err("a repeated schema name must be refused");
    assert!(error.contains("duplicate field `A`"), "{error}");
}

/// A repeated `$ref` inside a Link Object is the one exemption (kept as the last
/// value, as `StrictValue` reads every object), and a link without repeats loads.
#[test]
fn link_repeated_ref_is_kept_and_plain_link_loads() {
    let components = load_components(
        r##"{"links":{"l":{"$ref":"#/components/links/a","$ref":"#/components/links/b"},"m":{"operationId":"a"}}}"##,
    )
    .expect("a repeated $ref inside a link loads");
    let links = components.links.expect("links");
    assert_eq!(links["l"], json!({"$ref": "#/components/links/b"}));
    assert_eq!(links["m"], json!({"operationId": "a"}));
}

/// Keys that do not repeat load exactly as before, `x-*` names included, and
/// the payload values keep their JSON shape.
#[test]
fn unique_map_keys_and_payloads_still_load_and_round_trip() {
    let input = json!({
        "schemas": {
            "x-named": {"type": "object"},
            "Holder": {
                "type": "object",
                "properties": {"a": {"type": "string"}, "b": {"$ref": "#/components/schemas/x-named"}},
                "$defs": {"D": {"type": "string"}},
                "default": {"a": 1, "b": [1, 2]},
                "examples": [{"a": 1}, "text"],
                "enum": [{"a": 1}, null],
                "discriminator": {"propertyName": "t", "mapping": {"a": "x", "b": "y"}}
            }
        }
    });
    let components: Components = serde_json::from_str(&input.to_string()).unwrap();
    assert_eq!(serde_json::to_value(&components).unwrap(), input);
}
