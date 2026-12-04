//! Round 46 (CJ2-M1): the `paths` / `callbacks` maps stream their entries,
//! so a repeated key is refused at every depth the way the derived reads
//! refuse one (`duplicate field`), instead of loading the last duplicate
//! silently through a buffered `serde_json::Value`. Accepted input with no
//! repeated key is unchanged.

use super::*;
use crate::schema::Components;
use rstest::rstest;

const OPERATION_REPEATED_SUMMARY: &str =
    r#"{"summary":"a","summary":"b","responses":{"200":{"description":"ok"}}}"#;
const PATH_ITEM_REPEATED_GET: &str = r#"{"get":{"responses":{"200":{"description":"a"}}},"get":{"responses":{"200":{"description":"b"}}}}"#;

fn document_with_paths(paths: &str) -> String {
    format!(r#"{{"openapi":"3.1.0","info":{{"title":"t","version":"1"}},"paths":{paths}}}"#)
}

fn load_document(json: &str) -> Result<OpenApi, String> {
    serde_json::from_str::<OpenApi>(json).map_err(|error| error.to_string())
}

fn load_components(json: &str) -> Result<Components, String> {
    serde_json::from_str::<Components>(json).map_err(|error| error.to_string())
}

#[rstest]
#[case::operation_summary(format!(r#"{{"/x":{{"get":{OPERATION_REPEATED_SUMMARY}}}}}"#), "summary")]
#[case::path_item_method(format!(r#"{{"/x":{PATH_ITEM_REPEATED_GET}}}"#), "get")]
#[case::path_key(
    r#"{"/x":{"get":{"responses":{"200":{"description":"a"}}}},"/x":{}}"#.to_owned(),
    "/x"
)]
#[case::extension_key(
    r#"{"/x":{},"x-a":1,"x-a":2}"#.to_owned(),
    "x-a"
)]
fn paths_refuse_a_repeated_key(#[case] paths: String, #[case] key: &str) {
    let error =
        load_document(&document_with_paths(&paths)).expect_err("a repeated key must be refused");
    assert!(
        error.contains(&format!("duplicate field `{key}`")),
        "{error}"
    );
}

/// A repeated key inside a callback's Path Item is refused by its derive.
#[test]
fn callback_path_item_refuses_a_repeated_method() {
    let json = format!(
        r#"{{"/users":{{"post":{{"responses":{{"200":{{"description":"ok"}}}},"callbacks":{{"cb":{{"{{$url}}":{PATH_ITEM_REPEATED_GET}}}}}}}}}}}"#
    );
    let error =
        load_document(&document_with_paths(&json)).expect_err("a repeated key must be refused");
    assert!(error.contains("duplicate field `get`"), "{error}");
}

/// A repeated callback name is refused, and so is a repeated key inside a
/// Callback Object of the document's `components`.
#[rstest]
#[case::callback_name(r#"{"cb":{"{$url}":{}},"cb":{"{$url}":{}}}"#, "duplicate field `cb`")]
#[case::callback_path_item_method(
    r#"{"cb":{"{$url}":{"post":{"responses":{"200":{"description":"a"}}},"post":{"responses":{"200":{"description":"b"}}}}}}"#,
    "duplicate field `post`"
)]
#[case::callback_expression(r#"{"cb":{"{$url}":{},"{$url}":{}}}"#, "duplicate field `{$url}`")]
fn components_callbacks_refuse_a_repeated_key(#[case] callbacks: &str, #[case] message: &str) {
    let error = load_components(&format!(r#"{{"callbacks":{callbacks}}}"#))
        .expect_err("a repeated key must be refused");
    assert!(error.contains(message), "{error}");
}

/// The same refusal reaches a `paths` document through its Operation's own
/// `callbacks` (the nested read is the callback map, not a buffered one).
#[test]
fn operation_callbacks_refuse_a_repeated_callback_name() {
    let json = document_with_paths(
        r#"{"/x":{"post":{"responses":{"200":{"description":"ok"}},"callbacks":{"cb":{},"cb":{}}}}}"#,
    );
    let error = load_document(&json).expect_err("a repeated callback name must be refused");
    assert!(error.contains("duplicate field `cb`"), "{error}");
}

/// Accepted input is unchanged: `x-*` keys are dropped from `paths` and from
/// a Callback Object, a `null` callbacks object loads as absent, and an
/// empty `paths` object stays empty.
#[test]
fn accepted_input_loads_as_before() {
    let json = document_with_paths(
        r#"{"x-paths":{"not":"a path"},"/x":{"x-item":[1],"get":{"responses":{"200":{"description":"ok"}},"callbacks":{"x-cb":{},"cb":{"{$url}":{"x-y":true,"post":{"responses":{"200":{"description":"cb"}}}}}}}}}"#,
    );
    let document = load_document(&json).expect("a document without repeated keys loads");
    assert_eq!(document.paths.keys().collect::<Vec<_>>(), ["/x"]);
    let get = document.paths["/x"].get.as_ref().expect("get");
    let callbacks = get.callbacks.as_ref().expect("callbacks");
    // Callback names are arbitrary strings: `x-cb` is a name, not an extension.
    assert_eq!(callbacks.keys().collect::<Vec<_>>(), ["cb", "x-cb"]);
    let cb = &callbacks["cb"];
    assert_eq!(cb.keys().collect::<Vec<_>>(), ["{$url}"]);
    assert!(cb["{$url}"].post.is_some());

    let empty = load_document(&document_with_paths("{}")).expect("empty paths load");
    assert!(empty.paths.is_empty());

    let components = load_components(r#"{"callbacks":null}"#).expect("null callbacks load");
    assert!(components.callbacks.is_none());
}

/// Round 47 (R47-CJ1-L2): a flattened `x-*` map refuses a repeated key at
/// the top level and in every object that carries one (Info, Operation,
/// Path Item), instead of loading the last duplicate silently.
#[rstest]
#[case::top_level(
    r#"{"openapi":"3.1.0","info":{"title":"t","version":"1"},"x-a":1,"x-a":2}"#.to_owned()
)]
#[case::info(r#"{"openapi":"3.1.0","info":{"title":"t","version":"1","x-a":1,"x-a":2}}"#.to_owned())]
#[case::operation(document_with_paths(
    r#"{"/x":{"get":{"responses":{"200":{"description":"ok"}},"x-a":1,"x-a":2}}}"#
))]
#[case::path_item(document_with_paths(r#"{"/x":{"x-a":1,"x-a":2}}"#))]
fn flattened_extensions_refuse_a_repeated_key(#[case] json: String) {
    let error = load_document(&json).expect_err("a repeated x-* key must be refused");
    assert!(error.contains("duplicate field `x-a`"), "{error}");
}

/// A repeated key inside an `x-*` value is refused on every flattened
/// extension map (its value is read as a `StrictValue`), as an Operation's
/// extension already refused it: the last duplicate is never kept silently.
#[rstest]
#[case::top_level(
    r#"{"openapi":"3.1.0","info":{"title":"t","version":"1"},"x-a":{"k":1,"k":2}}"#.to_owned()
)]
#[case::path_item(document_with_paths(r#"{"/x":{"x-a":{"k":1,"k":2}}}"#))]
#[case::operation(document_with_paths(
    r#"{"/x":{"get":{"responses":{"200":{"description":"ok"}},"x-a":{"k":1,"k":2}}}}"#
))]
fn flattened_extension_values_refuse_a_repeated_nested_key(#[case] json: String) {
    let error =
        load_document(&json).expect_err("a repeated key inside an x-* value must be refused");
    assert!(error.contains("duplicate field `k`"), "{error}");
}

/// The same holds for the `x-*` keys of a Paths map, a Responses map and a
/// Callback Object (their values are read as a `StrictValue` too).
#[rstest]
#[case::paths(document_with_paths(r#"{"/x":{},"x-a":{"k":1,"k":2}}"#))]
#[case::responses(document_with_paths(
    r#"{"/x":{"get":{"responses":{"200":{"description":"ok"},"x-a":{"k":1,"k":2}}}}}"#
))]
#[case::callback_object(document_with_paths(
    r#"{"/x":{"post":{"responses":{"200":{"description":"ok"}},"callbacks":{"cb":{"{$url}":{"get":{"responses":{"200":{"description":"ok"}}}},"x-a":{"k":1,"k":2}}}}}}"#
))]
fn map_extension_values_refuse_a_repeated_nested_key(#[case] json: String) {
    let error =
        load_document(&json).expect_err("a repeated key inside an x-* value must be refused");
    assert!(error.contains("duplicate field `k`"), "{error}");
}

/// Accepted input is unchanged for the flattened map: `x-*` values are kept
/// as JSON, and unknown non-`x-*` keys are still ignored.
#[test]
fn flattened_extensions_keep_x_keys_and_ignore_the_rest() {
    let json = r#"{"openapi":"3.1.0","info":{"title":"t","version":"1","x-logo":{"url":"u"},"unknown":1},"x-a":1,"x-b":[true],"other":2}"#;
    let document = load_document(json).expect("a document without repeated keys loads");
    assert_eq!(
        document.extensions.keys().collect::<Vec<_>>(),
        ["x-a", "x-b"]
    );
    assert_eq!(document.extensions["x-a"], serde_json::json!(1));
    assert_eq!(document.extensions["x-b"], serde_json::json!([true]));
    assert_eq!(
        document.info.extensions.keys().collect::<Vec<_>>(),
        ["x-logo"]
    );
}

/// The flattened map reads only a map: any other input is refused by the
/// visitor's `expecting` message, never read as an empty extension set.
#[test]
fn flattened_extensions_refuse_a_non_map() {
    let mut de = serde_json::Deserializer::from_str("1");
    let error = crate::extensions::deserialize(&mut de)
        .expect_err("a non-map must be refused")
        .to_string();
    assert!(error.contains("expected a map"), "{error}");
}

/// Round 52 (R52-CJ1-L1): the Webhooks map refuses a repeated webhook name
/// as `paths` and the callbacks do, instead of keeping the last duplicate.
#[rstest]
#[case::webhook_name(
    r#"{"ev":{"post":{"responses":{"200":{"description":"a"}}}},"ev":{"post":{"responses":{"200":{"description":"b"}}}}}"#,
    "duplicate field `ev`"
)]
#[case::webhook_extension_name(r#"{"x-a":{},"x-a":{}}"#, "duplicate field `x-a`")]
fn webhooks_refuse_a_repeated_name(#[case] webhooks: &str, #[case] message: &str) {
    let json = format!(
        r#"{{"openapi":"3.1.0","info":{{"title":"t","version":"1"}},"webhooks":{webhooks}}}"#
    );
    let error = load_document(&json).expect_err("a repeated webhook name must be refused");
    assert!(error.contains(message), "{error}");
}

/// A webhook's own repeated method is refused by its Path Item derive, and
/// the error names the webhook it came from.
#[test]
fn webhook_path_item_error_names_the_webhook() {
    let json = format!(
        r#"{{"openapi":"3.1.0","info":{{"title":"t","version":"1"}},"webhooks":{{"ev":{PATH_ITEM_REPEATED_GET}}}}}"#
    );
    let error = load_document(&json).expect_err("a repeated method must be refused");
    assert!(error.contains("ev: "), "{error}");
    assert!(error.contains("duplicate field `get`"), "{error}");
}

/// Accepted webhooks load unchanged: every key is kept (`x-*` included),
/// and an absent or `null` webhooks object loads as `None`.
#[test]
fn webhooks_keep_every_key_and_accept_absent_or_null() {
    let json = r#"{"openapi":"3.1.0","info":{"title":"t","version":"1"},"webhooks":{"x-hook":{"post":{"responses":{"200":{"description":"ok"}}}},"ev":{}}}"#;
    let document = load_document(json).expect("webhooks without repeated keys load");
    let webhooks = document.webhooks.expect("webhooks");
    assert_eq!(webhooks.keys().collect::<Vec<_>>(), ["ev", "x-hook"]);
    assert!(webhooks["x-hook"].post.is_some());

    let absent = load_document(&document_with_paths("{}")).expect("absent webhooks load");
    assert!(absent.webhooks.is_none());
    let null =
        load_document(r#"{"openapi":"3.1.0","info":{"title":"t","version":"1"},"webhooks":null}"#)
            .expect("null webhooks load");
    assert!(null.webhooks.is_none());
}

/// A webhooks value that is neither a map nor `null` is refused by the
/// Webhooks visitor's `expecting` message, never read as an empty map.
#[rstest]
#[case::number("1", "invalid type: integer `1`, expected a map")]
#[case::string(r#""ev""#, "invalid type: string \"ev\", expected a map")]
#[case::sequence("[]", "invalid type: sequence, expected a map")]
fn webhooks_refuse_a_non_map(#[case] webhooks: &str, #[case] message: &str) {
    let json = format!(
        r#"{{"openapi":"3.1.0","info":{{"title":"t","version":"1"}},"webhooks":{webhooks}}}"#
    );
    let error = load_document(&json).expect_err("a non-map webhooks value must be refused");
    assert!(error.contains(message), "{error}");
}

/// Round 64 (R64-CC1-L1): a Server's `variables` map and the document's
/// `security` list refuse a repeated name (`duplicate field`) as the other
/// keyed maps do, instead of the last duplicate winning.
#[rstest]
#[case::server_variable(
    r#"{"openapi":"3.1.0","info":{"title":"t","version":"1"},"servers":[{"url":"u","variables":{"a":{"default":"x"},"a":{"default":"y"}}}]}"#
)]
#[case::security_requirement_scheme(
    r#"{"openapi":"3.1.0","info":{"title":"t","version":"1"},"security":[{"a":[],"a":["read"]}]}"#
)]
fn server_variables_and_security_refuse_a_repeated_name(#[case] json: &str) {
    let error = load_document(json).expect_err("a repeated name must be refused");
    assert!(error.contains("duplicate field `a`"), "{error}");
}

/// Accepted input is unchanged for both: unique names load, an empty
/// requirement stays `{}`, and an absent or `null` value loads as `None`.
#[test]
fn server_variables_and_security_keep_accepted_input() {
    let json = r#"{"openapi":"3.1.0","info":{"title":"t","version":"1"},"servers":[{"url":"https://{host}","variables":{"host":{"default":"a"}}}],"security":[{"oauth":["read"],"key":[]},{}]}"#;
    let document = load_document(json).expect("unique names load");
    let server = &document.servers.as_ref().expect("servers")[0];
    let variables = server.variables.as_ref().expect("variables");
    assert_eq!(variables["host"].default, "a");
    let security = document.security.expect("security");
    assert_eq!(security.len(), 2);
    assert_eq!(security[0]["oauth"], ["read"]);
    assert_eq!(security[0]["key"], Vec::<String>::new());
    assert!(security[1].is_empty());

    let absent = load_document(&document_with_paths("{}")).expect("absent value loads");
    assert!(absent.security.is_none());
    let null = load_document(
        r#"{"openapi":"3.1.0","info":{"title":"t","version":"1"},"security":null,"servers":[{"url":"u","variables":null}]}"#,
    )
    .expect("null values load");
    assert!(null.security.is_none());
    assert!(null.servers.expect("servers")[0].variables.is_none());
}
