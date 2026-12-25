use rstest::rstest;

use super::*;
use crate::parser::{
    OperationRouteConfig, build_operation_from_function, check_declared_success_status,
};

fn signature(text: &str) -> Signature {
    syn::parse_str(text).unwrap()
}

/// The statuses of `sig` with their descriptions and media types, one per line.
fn responses(sig: &str, config: OperationRouteConfig<'_>) -> String {
    let known = HashSet::from(["User"]);
    let definitions = HashMap::from([("User", "pub struct User { pub id: u32 }")]);
    let sig = signature(sig);
    let operation = build_operation_from_function(&sig, "/ws", &known, &definitions, config);
    assert!(operation.request_body.is_none());
    assert!(operation.parameters.is_none());
    let line = |(status, response): (&String, &Response)| {
        let media_types = response.content.iter().flatten().map(|(name, _)| &**name);
        let media_types = media_types.collect::<Vec<_>>().join(", ");
        format!("{status} [{media_types}] {}", response.description)
    };
    let lines: Vec<_> = operation.responses.iter().map(line).collect();
    lines.join("\n")
}

#[rstest]
#[case::bare("fn f(ws: WebSocketUpgrade) -> Response")]
#[case::path("fn f(ws: vespera::axum::extract::ws::WebSocketUpgrade) -> Response")]
#[case::generic("fn f(ws: WebSocketUpgrade<OnFailure>) -> impl IntoResponse")]
#[case::after_others("fn f(State(app): State<App>, ws: ws::WebSocketUpgrade) -> Response")]
#[case::own_rejection("fn f(ws: WithRejection<WebSocketUpgrade, Refused>) -> Response")]
fn a_websocket_handler_answers_101(#[case] sig: &str) {
    assert_eq!(
        responses(sig, OperationRouteConfig::default()),
        "101 [] Switching Protocols: the connection is a WebSocket from now on"
    );
}

/// Behind a `Result` the handler is called for a plain request too, and keeps the
/// response it documents for one.
#[test]
fn a_handler_of_any_request_answers_both() {
    let sig = "fn f(ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>) -> Html<String>";
    assert_eq!(
        responses(sig, OperationRouteConfig::default()),
        "101 [] Switching Protocols: the connection is a WebSocket from now on\n\
         200 [text/html] Successful response"
    );
}

/// The errors of the handler stand beside the `101`, a declared success status of a
/// plain request beside it too.
#[rstest]
#[case::error_type(
    "fn f(ws: WebSocketUpgrade) -> Result<Response, (StatusCode, String)>",
    OperationRouteConfig::default(),
    "101 [] Switching Protocols: the connection is a WebSocket from now on\n\
     400 [text/plain] Error response"
)]
#[case::error_status(
    "fn f(ws: WebSocketUpgrade) -> Response",
    OperationRouteConfig { error_status: Some(&[401, 426]), ..Default::default() },
    "101 [] Switching Protocols: the connection is a WebSocket from now on\n\
     401 [] Error response\n\
     426 [] Error response"
)]
#[case::status_of_a_plain_request(
    "fn f(ws: Result<WebSocketUpgrade, Refused>) -> Response",
    OperationRouteConfig { success_status: Some(202), ..Default::default() },
    "101 [] Switching Protocols: the connection is a WebSocket from now on\n\
     202 [] Successful response"
)]
fn other_responses_stay(
    #[case] sig: &str,
    #[case] config: OperationRouteConfig<'_>,
    #[case] documented: &str,
) {
    assert_eq!(responses(sig, config), documented);
}

/// A type of the crate that has the name is no WebSocket, and neither is another
/// extractor.
#[test]
fn other_handlers_are_left_alone() {
    let known = HashSet::from(["WebSocketUpgrade"]);
    let definitions = HashMap::new();
    let shadows = Shadows {
        known_schemas: &known,
        struct_definitions: &definitions,
    };
    let own = signature("fn f(ws: WebSocketUpgrade) -> Response");
    assert_eq!(Upgrade::of(&own, shadows), None);
    let axum = signature("fn f(ws: axum::extract::WebSocketUpgrade) -> Response");
    assert!(Upgrade::of(&axum, shadows).is_some());
    let plain = signature("fn f(&self, id: Path<u32>, (a, b): (A, B)) -> Response");
    assert_eq!(Upgrade::of(&plain, shadows), None);
}

/// A handshake is a `GET` request: on any other route the handler is never called.
#[rstest]
#[case::get("fn f(ws: WebSocketUpgrade) -> Response", HttpMethod::Get, false)]
#[case::post("fn f(ws: WebSocketUpgrade) -> Response", HttpMethod::Post, true)]
#[case::head("fn f(ws: WebSocketUpgrade) -> Response", HttpMethod::Head, true)]
#[case::any_request(
    "fn f(ws: Result<WebSocketUpgrade, R>) -> Response",
    HttpMethod::Post,
    false
)]
#[case::no_websocket("fn f() -> Response", HttpMethod::Post, false)]
fn only_a_get_route_opens_a_websocket(
    #[case] sig: &str,
    #[case] method: HttpMethod,
    #[case] refused: bool,
) {
    let (known, definitions) = (HashSet::new(), HashMap::new());
    let checked = check_websocket_method(&signature(sig), method, &known, &definitions);
    assert_eq!(
        checked.err().map(|error| error.to_string()),
        refused.then(|| format!(
            "a WebSocket is opened with a `GET` request and `WebSocketUpgrade` refuses every \
             other one, so no client can use this `{method}` route: make it a `#[route(get)]`"
        ))
    );
}

/// `status = N` says nothing of a handshake, whose success is always `101`.
#[test]
fn a_declared_status_is_refused() {
    let (known, definitions) = (HashSet::new(), HashMap::new());
    let sig = signature("fn f(ws: WebSocketUpgrade) -> Response");
    let checked = check_declared_success_status(&sig, Some(200), &known, &definitions);
    assert_eq!(
        checked.unwrap_err().to_string(),
        "`status = 200` cannot be documented for this handler: its success response is always \
         `101` (`NoContent` answers 204, `Redirect` a 3xx, a WebSocket 101). Remove `status`, \
         or return a type whose status it describes."
    );
}
