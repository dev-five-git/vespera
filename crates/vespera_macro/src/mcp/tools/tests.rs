use insta::assert_snapshot;
use quote::quote;
use rstest::rstest;
use vespera_core::record::from_text;

use super::*;
use crate::args::RouteArgs;

fn document(paths: &Value) -> OpenApi {
    let document = json!({
        "openapi": "3.1.0",
        "info": { "title": "Shop", "version": "2.1.0", "description": "Orders of a shop." },
        "paths": paths,
        "components": { "schemas": {
            "NewOrder": {
                "type": "object",
                "description": "What is ordered.",
                "properties": {
                    "items": { "type": "array", "items": { "$ref": "#/components/schemas/Item" } },
                    "discriminator": { "type": "string" },
                },
                "required": ["items"],
            },
            "Item": {
                "oneOf": [
                    { "$ref": "#/components/schemas/Bundle" },
                    { "type": "object", "properties": { "sku": { "type": "string" } } },
                ],
                "discriminator": {
                    "propertyName": "kind",
                    "mapping": { "bundle": "#/components/schemas/Bundle" },
                },
            },
            "Bundle": {
                "type": "object",
                "properties": {
                    "first": { "$ref": "#/components/schemas/NewOrder/properties/items" },
                    "gone": { "$ref": "#/components/schemas/Gone" },
                },
                "example": { "$ref": "#/components/schemas/Unused" },
            },
            "Unused": { "type": "string" },
        } },
    });
    from_text(&document.to_string()).unwrap()
}

/// The metadata of one flagged route per `(method, path, flag)`, named `route0`...
fn routes(routes: &[(&str, &str, &str)]) -> CollectedMetadata {
    let mut metadata = CollectedMetadata::new();
    for (index, (method, path, flag)) in routes.iter().enumerate() {
        let route = json!({
            "method": method,
            "path": path,
            "function_name": format!("route{index}"),
            "module_path": if index == 0 { "" } else { "routes::orders" },
            "file_path": "src/routes/orders.rs",
            "mcp": flag,
        });
        metadata.routes.push(serde_json::from_value(route).unwrap());
    }
    metadata
}

fn pretty(table: &str) -> String {
    let table: Value = table.parse().unwrap();
    format!("{table:#}")
}

fn string() -> Value {
    json!({ "schema": { "type": "string" } })
}

#[test]
fn a_tool_is_made_of_its_operation() {
    let document = document(&json!({
        "/orders/{shop}/{file}": { "get": {
            "operationId": "get_order",
            "summary": "Get an order",
            "description": "With its items.",
            "parameters": [
                { "name": "shop", "in": "path", "required": true, "schema": { "type": "integer" } },
                { "name": "file", "in": "path", "required": true, "schema": { "type": "string" } },
                { "name": "fields", "in": "query", "description": "What to show",
                  "style": "form", "explode": true,
                  "schema": { "type": "array", "items": { "type": "string" } } },
                { "name": "any", "in": "query", "required": true },
                { "name": "X-Tenant", "in": "header", "required": true, "schema": { "type": "string" } },
                { "name": "session", "in": "cookie", "schema": { "type": "string" } },
            ],
            "responses": { "200": { "description": "Ok" } },
        } },
        "/orders": { "post": {
            "operationId": "create_order",
            "requestBody": {
                "description": "The order",
                "required": true,
                "content": { "application/json": {
                    "schema": { "$ref": "#/components/schemas/NewOrder" },
                } },
            },
            "responses": { "200": { "description": "Ok", "content": { "application/json": {} } } },
        } },
    }));
    let metadata = routes(&[
        ("get", "/orders/{shop}/{*file}", ""),
        ("post", "/orders", "order.create"),
    ]);
    let table = table(&document, &metadata, false).unwrap();
    assert_snapshot!("a_tool_is_made_of_its_operation", pretty(&table));
}

/// The method says what a call does, and which body it can send.
#[rstest]
#[case::head("head", None)]
#[case::put("put", Some("application/x-www-form-urlencoded"))]
#[case::patch("patch", Some("text/plain"))]
#[case::delete("delete", None)]
fn the_method_and_the_body_decide_the_rest(#[case] method: &str, #[case] media: Option<&str>) {
    let mut operation = json!({
        "operationId": "change",
        "responses": { "200": { "description": "Ok" } },
    });
    if let Some(media) = media {
        operation["requestBody"] = json!({ "content": { media: string() } });
    }
    let document = document(&json!({ "/orders": { method: operation } }));
    let table = table(&document, &routes(&[(method, "/orders", "")]), false).unwrap();
    assert_snapshot!(format!("the_method_{method}"), pretty(&table));
}

#[test]
fn only_a_flagged_route_the_document_describes_is_a_tool() {
    let described = document(&json!({ "/orders": { "get": {
        "operationId": "list",
        "responses": { "200": { "description": "Ok" } },
    } } }));
    let mut metadata = routes(&[
        ("get", "/gone", ""),
        ("put", "/orders", ""),
        ("get", "/orders", ""),
    ]);
    metadata.routes[2].mcp = None;
    assert_eq!(table(&described, &metadata, false).unwrap(), "");
    // An app that merges others has a name to serve their tools under.
    assert_snapshot!(
        table(&described, &metadata, true).unwrap(),
        @r#"{"instructions":"Orders of a shop.","name":"Shop","tools":[],"version":"2.1.0"}"#
    );
}

/// What no call could do is refused where the flag is, with the way out.
#[rstest]
#[case(
    "operation_id",
    "",
    json!({ "operationId": "list orders", "responses": {} }),
)]
#[case(
    "multipart",
    "",
    json!({ "operationId": "upload", "responses": {}, "requestBody": { "content": {
        "multipart/form-data": {},
        "application/octet-stream": {},
    } } }),
)]
#[case(
    "event_stream",
    "events",
    json!({ "responses": { "200": { "description": "Ok", "content": { "text/event-stream": {} } } } }),
)]
#[case(
    "websocket",
    "chat",
    json!({ "responses": { "101": { "description": "Switching Protocols" } } }),
)]
#[case(
    "two_parameters",
    "find",
    json!({ "responses": {}, "parameters": [
        { "name": "id", "in": "path", "required": true },
        { "name": "id", "in": "query" },
    ] }),
)]
#[case(
    "parameter_and_body",
    "send",
    json!({ "responses": {}, "parameters": [{ "name": "body", "in": "query" }],
        "requestBody": { "content": { "text/plain": string() } } }),
)]
fn a_route_no_tool_can_be_is_refused(
    #[case] name: &str,
    #[case] flag: &str,
    #[case] operation: Value,
) {
    let document = document(&json!({ "/orders": { "post": operation } }));
    let error = table(&document, &routes(&[("post", "/orders", flag)]), false).unwrap_err();
    assert_snapshot!(format!("refused_{name}"), error.to_string());
}

#[test]
fn two_tools_of_one_name_are_refused() {
    let operation = |id: &str| json!({ "operationId": id, "responses": {} });
    let document = document(&json!({
        "/orders": { "get": operation("list"), "post": operation("create") },
    }));
    let metadata = routes(&[("get", "/orders", ""), ("post", "/orders", "list")]);
    let error = table(&document, &metadata, false).unwrap_err();
    assert_snapshot!(
        error.to_string(),
        @"#[route(.., mcp)] on `routes::orders::route1` (`POST /orders`): `route0` is an MCP tool named `list` too; name one of them with `mcp = \"...\"`"
    );
}

#[rstest]
#[case::no_name("get, mcp", "")]
#[case::before_another("mcp, get, path = \"/x\"", "")]
#[case::name("get, mcp = \"orders.get-1_A\"", "orders.get-1_A")]
fn the_flag_is_read(#[case] arguments: &str, #[case] name: &str) {
    let arguments: RouteArgs = syn::parse_str(arguments).unwrap();
    assert_eq!(arguments.mcp.as_deref(), Some(name));
}

#[rstest]
#[case::twice("mcp, mcp", "#[route] `mcp` specified more than once")]
#[case::no_literal("mcp = 1", "expected string literal")]
#[case::empty(
    "mcp = \"\"",
    "#[route] `mcp`: `` is not a tool name (1 to 128 ASCII letters, digits, `_`, `-` and `.`)"
)]
#[case::space(
    "mcp = \"get user\"",
    "#[route] `mcp`: `get user` is not a tool name (1 to 128 ASCII letters, digits, `_`, `-` and `.`)"
)]
fn a_malformed_flag_is_refused(#[case] arguments: &str, #[case] message: &str) {
    let error = syn::parse_str::<RouteArgs>(arguments).err().unwrap();
    assert_eq!(error.to_string(), message);
}

#[test]
fn a_tool_name_has_at_most_128_characters() {
    assert!(is_tool_name(&"a".repeat(128)));
    assert!(!is_tool_name(&"a".repeat(129)));
}

/// The router names the tools of its own routes and of each merged app; without a
/// table of its own it is as it was.
#[test]
fn the_router_has_the_tools_at_hand() {
    let merged: Vec<syn::Path> = vec![syn::parse_quote!(third::App), syn::parse_quote!(Other)];
    let call = |tools: &str, merged: &[syn::Path]| {
        crate::mcp::mount(tools, merged).map(|call| call.to_string())
    };
    assert_eq!(call("", &merged), None);
    assert_eq!(call("{}", &[]).unwrap(), quote!(.mcp(&["{}"])).to_string());
    let both = quote!(.mcp(&["{}", third::App::__VESPERA_MCP, Other::__VESPERA_MCP]));
    assert_eq!(call("{}", &merged).unwrap(), both.to_string());
}
