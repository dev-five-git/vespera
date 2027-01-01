//! The endpoint with events, and what it sends: over real sockets to a receiver here.

use std::{
    collections::VecDeque,
    sync::{Mutex, PoisonError},
};

use axum::{
    Extension, Router,
    body::{Body, Bytes, to_bytes},
    extract::Request,
    http::{HeaderMap, StatusCode, header},
    middleware::{Next, from_fn},
    response::{IntoResponse as _, Response},
    routing::post,
};
use insta::assert_snapshot;
use rstest::rstest;
use serde::Deserialize;
use serde_json::json;
use tokio::{net::TcpListener, sync::mpsc, time::timeout};
use tower::ServiceExt as _;

use super::{
    sign::{Secret, signature},
    *,
};
use crate::{__router::routes, McpConfig, mcp};

const SECRET: &str = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";
const NEW_SECRET: &str = "whsec_AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

#[derive(Serialize)]
struct Assigned {
    key: String,
    project: u32,
}

#[derive(Deserialize)]
struct Filter {
    project: Option<u32>,
}

impl crate::Schema for Assigned {}
impl crate::Schema for Filter {}

impl Event for Assigned {
    const NAME: &'static str = "task.assigned";
    type Arguments = Filter;

    fn matches(&self, filter: &Filter) -> bool {
        filter.project.is_none_or(|project| project == self.project)
    }
}

/// An event without arguments, whose data may be anything.
#[derive(Serialize)]
struct Anything(Value);

impl crate::Schema for Anything {}

impl Event for Anything {
    const NAME: &'static str = "anything";
    type Arguments = ();

    fn matches(&self, (): &()) -> bool {
        true
    }
}

/// What `mcp_events!` writes.
fn types() -> EventTypes {
    let assigned = json!({
        "description": "A task was assigned to you.",
        "inputSchema": {
            "type": "object",
            "properties": { "project": { "type": ["integer", "null"] } },
            "additionalProperties": false,
        },
        "payloadSchema": { "type": "object", "required": ["key", "project"] },
    });
    let anything = json!({
        "description": null,
        "inputSchema": { "type": "object", "additionalProperties": false },
        "payloadSchema": { "type": "object" },
    });
    EventTypes::new()
        .with::<Assigned, Filter>(&assigned.to_string())
        .plain::<Anything>(&anything.to_string())
}

#[derive(Clone)]
struct User(String);

/// Lets in whoever says a name, as an app that knows its clients by a key.
async fn sign_in(mut request: Request, next: Next) -> Response {
    let user = request.headers().get(header::AUTHORIZATION);
    let user = user.and_then(|user| user.to_str().ok()?.strip_prefix("Bearer "));
    let Some(user) = user.map(|user| User(user.to_owned())) else {
        let bearer = [(header::WWW_AUTHENTICATE, "Bearer")];
        return (StatusCode::UNAUTHORIZED, bearer).into_response();
    };
    request.extensions_mut().insert(user);
    next.run(request).await
}

/// Some names stand for what an app may say of a client it let in.
async fn who(
    Extension(User(user)): Extension<User>,
    subscribing: Subscribing,
) -> Result<Principal, StatusCode> {
    match &*user {
        "expired" => Err(StatusCode::UNAUTHORIZED),
        "guest" if !subscribing.ends => Err(StatusCode::FORBIDDEN),
        "broken" => Err(StatusCode::BAD_GATEWAY),
        "blank" => Ok(Principal::new("")),
        _ => Ok(Principal::new(user)),
    }
}

struct Shop {
    app: Router,
    events: Events,
    store: MemoryStore,
}

/// An app whose webhooks are tried again at once.
fn shop() -> Shop {
    shop_of(|events| events)
}

fn shop_of(set: impl FnOnce(Events) -> Events) -> Shop {
    let store = MemoryStore::default();
    let mut events = set(Events::new(types(), store.clone()).allow_loopback());
    events.waits = [Duration::from_millis(20); 4];
    Shop {
        app: mcp(
            tools().merge(subscriber(who)).layer(from_fn(sign_in)),
            McpConfig::new("/mcp").events(events.clone()),
        ),
        events,
        store,
    }
}

/// The router of an app with one tool.
fn tools() -> Router {
    let table = json!({
        "name": "Shop", "version": "2.1.0", "instructions": null,
        "tools": [{
            "method": "GET", "path": "/", "query": [], "body": null,
            "tool": { "name": "home", "inputSchema": { "type": "object" } },
        }],
    });
    routes().mcp(&[&table.to_string()]).into_router()
}

/// A request of `user` by the current revision, as OpenClaw sends it: without `Mcp-Name`.
fn modern(user: &str, method: &str, mut params: Value) -> Request {
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    let mut request = legacy(user, method, &params);
    let headers = request.headers_mut();
    headers.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
    headers.insert("mcp-method", method.parse().unwrap());
    request
}

/// The same by a revision that begins with `initialize`.
fn legacy(user: &str, method: &str, params: &Value) -> Request {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    Request::post("/mcp")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {user}"))
        .body(Body::from(body.to_string()))
        .unwrap()
}

impl Shop {
    async fn answer(&self, request: Request) -> (StatusCode, Value) {
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    /// The result or the error of `method`.
    async fn ask(&self, user: &str, method: &str, params: Value) -> Value {
        let (_, mut answer) = self.answer(modern(user, method, params)).await;
        let key = if answer["error"].is_null() {
            "result"
        } else {
            "error"
        };
        answer[key].take()
    }

    async fn subscribe(&self, user: &str, params: Value) -> Value {
        self.ask(user, "events/subscribe", params).await
    }

    /// Emits that the task `key` of `project` was assigned to kim.
    fn assign(&self, key: &str, project: u32) {
        let event = Assigned {
            key: key.to_owned(),
            project,
        };
        self.emit("kim", event);
    }

    fn emit(&self, user: &str, event: impl Event) {
        let occurrence = Occurrence {
            id: "change-1".to_owned(),
            at: DateTime::from_timestamp(1_798_848_000, 0).unwrap(),
            event,
        };
        self.events.emit([user], occurrence);
    }

    fn stored(&self, user: &str) -> Vec<Subscription> {
        futures_util::FutureExt::now_or_never(Store::of(&self.store, user))
            .unwrap()
            .unwrap()
    }

    /// Changes what is stored of the one subscription of kim.
    fn change(&self, change: impl FnOnce(&mut Subscription)) {
        let mut subscription = self.stored("kim").remove(0);
        change(&mut subscription);
        futures_util::FutureExt::now_or_never(Store::put(&self.store, subscription))
            .unwrap()
            .unwrap();
    }
}

fn wish(url: &str) -> Value {
    json!({
        "name": "task.assigned",
        "arguments": { "project": 7 },
        "delivery": { "mode": "webhook", "url": url, "secret": SECRET },
        "cursor": null,
        "ttlMs": 3_600_000,
    })
}

/// A webhook as it came.
struct Got {
    headers: HeaderMap,
    raw: Bytes,
    body: Value,
}

impl Got {
    fn header(&self, name: &str) -> &str {
        self.headers[name].to_str().unwrap()
    }

    /// Whether the signature is the one the secrets make, in their order.
    fn is_signed_with(&self, secrets: &[&str]) -> bool {
        let secrets: Vec<_> = secrets
            .iter()
            .map(|secret| Secret::read((*secret).to_owned()).unwrap())
            .collect();
        let time: i64 = self.header("webhook-timestamp").parse().unwrap();
        assert!((Utc::now().timestamp() - time).abs() <= 5);
        let expected = signature(&secrets, self.header("webhook-id"), time, &self.raw);
        self.header("webhook-signature") == expected
    }
}

/// How a receiver answers.
#[derive(Default)]
struct Manner {
    /// Its statuses, one for each webhook but the questions; `200` after the last.
    statuses: VecDeque<StatusCode>,
    /// What it says to the question whether it wants the webhooks, and not the right thing.
    to_questions: Option<(StatusCode, &'static str)>,
}

struct Receiver {
    url: String,
    got: mpsc::UnboundedReceiver<Got>,
    manner: Arc<Mutex<Manner>>,
}

impl Receiver {
    async fn start() -> Self {
        Self::with(Manner::default()).await
    }

    async fn with(manner: Manner) -> Self {
        let manner = Arc::new(Mutex::new(manner));
        let (tell, got) = mpsc::unbounded_channel();
        let own = Arc::clone(&manner);
        let receive = async move |headers: HeaderMap, raw: Bytes| {
            let body: Value = serde_json::from_slice(&raw).unwrap();
            let mut manner = own.lock().unwrap_or_else(PoisonError::into_inner);
            let answer = if body["type"] == "verification" {
                let echo = json!({ "challenge": body["challenge"] }).to_string();
                let wrong = manner.to_questions;
                wrong.map_or((StatusCode::OK, echo), |(status, text)| {
                    (status, text.into())
                })
            } else {
                let status = manner.statuses.pop_front();
                (status.unwrap_or(StatusCode::OK), String::new())
            };
            drop(manner);
            tell.send(Got { headers, raw, body }).unwrap();
            answer
        };
        let app = Router::new()
            .route("/hook", post(receive.clone()))
            .route("/other", post(receive));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/hook", listener.local_addr().unwrap());
        tokio::spawn(async { axum::serve(listener, app).await });
        Self { url, got, manner }
    }

    async fn next(&mut self) -> Got {
        let got = timeout(Duration::from_secs(5), self.got.recv()).await;
        got.expect("a webhook should have come").unwrap()
    }

    /// That nothing more comes, for longer than all attempts take.
    async fn is_left_alone(&mut self) {
        let got = timeout(Duration::from_millis(400), self.got.recv()).await;
        assert!(got.is_err(), "{}", got.unwrap().unwrap().body);
    }

    fn answers(&self, statuses: &[u16]) {
        let statuses = statuses
            .iter()
            .map(|status| StatusCode::from_u16(*status).unwrap());
        self.manner.lock().unwrap().statuses = statuses.collect();
    }
}

/// From the first request to the last, as one client sees it.
#[tokio::test]
async fn a_client_is_told_from_subscribe_to_unsubscribe() {
    let shop = shop();
    let mut receiver = Receiver::start().await;

    // The receiver is asked before the client has its answer.
    let granted = shop.subscribe("kim", wish(&receiver.url)).await;
    let id = granted["id"].as_str().unwrap();
    assert!(id.starts_with("sub_"), "{granted}");
    let members: Vec<_> = granted.as_object().unwrap().keys().collect();
    assert_eq!(
        members,
        [
            "_meta",
            "cursor",
            "id",
            "refreshBefore",
            "resultType",
            "truncated"
        ]
    );
    assert_eq!(
        (&granted["cursor"], &granted["truncated"]),
        (&Value::Null, &json!(false))
    );
    let until = DateTime::parse_from_rfc3339(granted["refreshBefore"].as_str().unwrap()).unwrap();
    let left = until.to_utc() - Utc::now();
    assert!((3590..=3600).contains(&left.num_seconds()), "{left}");
    let question = receiver.next().await;
    assert!(
        question
            .header("webhook-id")
            .starts_with("msg_verification_")
    );
    assert_eq!(question.header("x-mcp-subscription-id"), id);
    assert!(question.is_signed_with(&[SECRET]));

    // An event comes once, as the specification wants it.
    shop.assign("LAN-1", 7);
    let first = receiver.next().await;
    assert!(first.is_signed_with(&[SECRET]));
    assert_eq!(first.header("content-type"), "application/json");
    assert_eq!(first.header("x-mcp-subscription-id"), id);
    let message = first.header("webhook-id");
    assert!(message.starts_with("msg_") && !message.contains("change-1"));
    assert_eq!(
        String::from_utf8_lossy(&first.raw),
        r#"{"eventId":"change-1","name":"task.assigned","timestamp":"2027-01-02T00:00:00.000Z","data":{"key":"LAN-1","project":7},"cursor":null}"#
    );

    // One of another project, or of somebody else, does not.
    shop.assign("LAN-2", 8);
    shop.emit(
        "lee",
        Assigned {
            key: "LAN-3".to_owned(),
            project: 7,
        },
    );
    receiver.is_left_alone().await;

    // What fails comes again: the same message, signed anew.
    receiver.answers(&[500, 503, 302, 404]);
    shop.assign("LAN-4", 7);
    let mut messages = Vec::new();
    for _ in 0..5 {
        let again = receiver.next().await;
        assert!(again.is_signed_with(&[SECRET]));
        assert_eq!(again.body["data"]["key"], "LAN-4");
        messages.push(again.header("webhook-id").to_owned());
    }
    messages.dedup();
    assert_eq!(messages.len(), 1);
    assert_ne!(messages[0], message, "another event is another message");
    receiver.is_left_alone().await;

    // Five times and no more.
    receiver.answers(&[500; 9]);
    shop.assign("LAN-5", 7);
    for _ in 0..5 {
        receiver.next().await;
    }
    receiver.is_left_alone().await;

    // Not at all when the receiver says that it does not want this one.
    for status in [410, 413] {
        receiver.answers(&[status]);
        shop.assign("LAN-6", 7);
        receiver.next().await;
        receiver.is_left_alone().await;
    }

    // A new secret is good at once, and the old one for a while.
    let mut renewed = wish(&receiver.url);
    renewed["delivery"]["secret"] = NEW_SECRET.into();
    let renewed = shop.subscribe("kim", renewed).await;
    assert_eq!(renewed["id"], id);
    shop.assign("LAN-7", 7);
    assert!(receiver.next().await.is_signed_with(&[NEW_SECRET, SECRET]));

    // Nothing comes after the time is up.
    shop.change(|subscription| subscription.expires_at = Utc::now());
    shop.assign("LAN-8", 7);
    receiver.is_left_alone().await;

    // The client comes back, and is asked again.
    shop.subscribe("kim", wish(&receiver.url)).await;
    assert_eq!(receiver.next().await.body["type"], "verification");
    let over = shop
        .ask("kim", "events/unsubscribe", wish(&receiver.url))
        .await;
    assert_eq!(over["resultType"], "complete", "{over}");
    shop.assign("LAN-9", 7);
    receiver.is_left_alone().await;
    let over = shop
        .ask("kim", "events/unsubscribe", wish(&receiver.url))
        .await;
    assert_eq!(over["code"], -32023, "{over}");
    assert_eq!(over["data"]["kind"], "subscription");
}

/// The time and the signature of a second attempt are its own: a receiver refuses a
/// webhook that is more than five minutes old, and the last attempt may be.
#[tokio::test]
async fn an_attempt_is_signed_when_it_is_made() {
    let mut shop = shop();
    shop.events.waits = [Duration::from_millis(1100); 4];
    let mut receiver = Receiver::start().await;
    shop.subscribe("kim", wish(&receiver.url)).await;
    receiver.next().await;
    receiver.answers(&[500]);
    shop.assign("LAN-1", 7);
    let (first, second) = (receiver.next().await, receiver.next().await);
    assert_eq!(first.header("webhook-id"), second.header("webhook-id"));
    for name in ["webhook-timestamp", "webhook-signature"] {
        assert_ne!(first.header(name), second.header(name));
    }
    assert!(second.is_signed_with(&[SECRET]));
}

/// A subscription that ends while a webhook waits for its next attempt takes it along,
/// and one with a new secret has the attempt signed with it.
#[tokio::test]
async fn a_waiting_webhook_follows_its_subscription() {
    let mut shop = shop();
    shop.events.waits = [Duration::from_millis(200); 4];
    let mut receiver = Receiver::start().await;
    shop.subscribe("kim", wish(&receiver.url)).await;
    receiver.next().await;
    receiver.answers(&[500; 9]);
    shop.assign("LAN-1", 7);
    assert!(receiver.next().await.is_signed_with(&[SECRET]));
    let mut renewed = wish(&receiver.url);
    renewed["delivery"]["secret"] = NEW_SECRET.into();
    shop.subscribe("kim", renewed).await;
    assert!(receiver.next().await.is_signed_with(&[NEW_SECRET, SECRET]));
    shop.ask("kim", "events/unsubscribe", wish(&receiver.url))
        .await;
    receiver.is_left_alone().await;
}

/// A URL that said yes to a principal is not asked again, for other arguments neither. It
/// said nothing about anybody else.
#[tokio::test]
async fn a_url_is_asked_once_for_each_principal() {
    let shop = shop();
    let mut receiver = Receiver::start().await;
    let first = shop.subscribe("kim", wish(&receiver.url)).await;
    assert_eq!(receiver.next().await.body["type"], "verification");
    let again = shop.subscribe("kim", wish(&receiver.url)).await;
    assert_eq!(first["id"], again["id"]);
    let mut everything = wish(&receiver.url);
    everything["arguments"] = json!({});
    let other = shop.subscribe("kim", everything).await;
    assert_ne!(first["id"], other["id"]);
    assert_eq!(shop.stored("kim").len(), 2);
    receiver.is_left_alone().await;

    let lee = shop.subscribe("lee", wish(&receiver.url)).await;
    assert_ne!(first["id"], lee["id"]);
    assert_eq!(receiver.next().await.body["type"], "verification");
    let elsewhere = shop
        .subscribe("kim", wish(&receiver.url.replace("hook", "other")))
        .await;
    assert!(elsewhere["id"].is_string(), "{elsewhere}");
    assert_eq!(receiver.next().await.body["type"], "verification");

    // Nobody ends the subscription of somebody else.
    let refused = shop
        .ask("park", "events/unsubscribe", wish(&receiver.url))
        .await;
    assert_eq!(refused["code"], -32023);
    assert_eq!(shop.stored("kim").len(), 3);
}

/// An event that matches two subscriptions comes to both, and a principal that is named
/// twice is told once.
#[tokio::test]
async fn each_subscription_is_told_once() {
    let shop = shop();
    let mut receiver = Receiver::start().await;
    let mut ids = Vec::new();
    for arguments in [json!({}), json!({ "project": 7 }), json!({ "project": 8 })] {
        let mut wish = wish(&receiver.url);
        wish["arguments"] = arguments;
        ids.push(
            shop.subscribe("kim", wish).await["id"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    receiver.next().await;
    let event = Assigned {
        key: "LAN-1".to_owned(),
        project: 7,
    };
    let occurrence = Occurrence {
        id: "1".to_owned(),
        at: Utc::now(),
        event,
    };
    shop.events.emit(["kim", "kim", "nobody"], occurrence);
    let (one, two) = (receiver.next().await, receiver.next().await);
    let mut told = [&one, &two].map(|got| got.header("x-mcp-subscription-id").to_owned());
    told.sort();
    ids.truncate(2);
    ids.sort();
    assert_eq!(told.as_slice(), ids);
    assert_ne!(one.header("webhook-id"), two.header("webhook-id"));
    receiver.is_left_alone().await;
}

/// A receiver that does not want the webhooks gets none, and the client is told in one word.
#[rstest]
#[case::another_text(200, r#"{"challenge":"no"}"#, "challenge_failed")]
#[case::no_json(200, "ok", "challenge_failed")]
#[case::not_found(404, "secret page", "http_4xx")]
#[case::moved(307, "", "http_4xx")]
#[case::broken(500, "stack trace", "http_5xx")]
#[tokio::test]
async fn a_receiver_has_to_want_it(
    #[case] status: u16,
    #[case] text: &'static str,
    #[case] reason: &str,
) {
    let shop = shop();
    let status = StatusCode::from_u16(status).unwrap();
    let receiver = Receiver::with(Manner {
        to_questions: Some((status, text)),
        ..Manner::default()
    });
    let mut receiver = receiver.await;
    let refused = shop.subscribe("kim", wish(&receiver.url)).await;
    assert_eq!(
        refused,
        json!({ "code": -32027, "message": "CallbackEndpointError", "data": { "reason": reason } })
    );
    assert!(shop.stored("kim").is_empty());
    receiver.next().await;
    shop.assign("LAN-1", 7);
    receiver.is_left_alone().await;
}

#[tokio::test]
async fn nobody_has_to_be_there() {
    let shop = shop();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    drop(listener);
    let refused = shop.subscribe("kim", wish(&url)).await;
    assert_eq!(refused["data"]["reason"], "connection_refused", "{refused}");
}

/// What is wrong with a request is said before anybody is asked anything.
#[rstest]
#[case::no_name("/name", json!(7))]
#[case::unknown_event("/name", json!("task.closed"))]
#[case::no_arguments_object("/arguments", json!([]))]
#[case::unknown_argument("/arguments", json!({ "projekt": 7 }))]
#[case::wrong_argument("/arguments", json!({ "project": "seven" }))]
#[case::long_arguments("/arguments", json!({ "project": "x".repeat(40_000) }))]
#[case::no_delivery("/delivery", Value::Null)]
#[case::push("/delivery/mode", json!("push"))]
#[case::no_mode("/delivery/mode", Value::Null)]
#[case::http("/delivery/url", json!("http://hooks.example.com/"))]
#[case::private("/delivery/url", json!("https://10.0.0.1/"))]
#[case::fragment("/delivery/url", json!("https://hooks.example.com/#a"))]
#[case::no_secret("/delivery/secret", Value::Null)]
#[case::short_secret("/delivery/secret", json!("whsec_c2hvcnQ="))]
#[case::time("/ttlMs", json!("1h"))]
#[tokio::test]
async fn a_wrong_request_is_refused(#[case] at: &str, #[case] value: Value) {
    let shop = shop();
    let receiver = Receiver::start().await;
    let mut params = wish(&receiver.url);
    *params.pointer_mut(at).unwrap() = value;
    let name = std::thread::current().name().unwrap().to_owned();
    let name = name.rsplit("::").next().unwrap().split_once('_').unwrap().1;
    let name = name.trim_start_matches(|letter: char| letter.is_ascii_digit() || letter == '_');
    let request = modern("kim", "events/subscribe", params);
    let (status, answer) = shop.answer(request).await;
    assert_eq!(status, StatusCode::OK);
    assert_snapshot!(format!("wrong_{name}"), format!("{:#}", answer["error"]));
    assert!(shop.stored("kim").is_empty());
}

/// Who may not subscribe is told so, and who has to sign in by the HTTP status.
#[rstest]
#[case("expired", 401, Value::Null)]
#[case("guest", 200, json!(-32024))]
#[case("blank", 200, json!(-32024))]
#[case("broken", 200, json!(-32603))]
#[tokio::test]
async fn the_app_says_who_subscribes(#[case] user: &str, #[case] status: u16, #[case] code: Value) {
    let shop = shop();
    let mut receiver = Receiver::start().await;
    let request = modern(user, "events/subscribe", wish(&receiver.url));
    let (answered, answer) = shop.answer(request).await;
    assert_eq!(
        (answered.as_u16(), &answer["error"]["code"]),
        (status, &code)
    );
    receiver.is_left_alone().await;
}

/// The handler knows whether a subscription begins or ends.
#[tokio::test]
async fn a_guest_may_still_leave() {
    let shop = shop();
    let answer = shop
        .ask("guest", "events/unsubscribe", wish("https://a.example/"))
        .await;
    assert_eq!(
        answer["code"], -32023,
        "there is none, but it may ask: {answer}"
    );
}

/// Only the endpoint asks who somebody is.
#[tokio::test]
async fn the_route_of_the_subscriber_is_closed_to_others() {
    let request = Request::get(subscriber::PATH)
        .header("authorization", "Bearer kim")
        .body(Body::empty())
        .unwrap();
    let response = shop().app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

/// An app that forgot to say who its clients are has no subscriptions, rather than some of
/// nobody.
#[tokio::test]
async fn without_a_subscriber_nobody_subscribes() {
    let mut shop = shop();
    let config = McpConfig::new("/mcp").events(shop.events.clone());
    shop.app = mcp(tools(), config);
    let refused = shop.subscribe("kim", wish("https://a.example/")).await;
    assert_eq!(refused["code"], -32603, "{refused}");
}

#[rstest]
#[case::the_event(Some("task.assigned"), 200, Value::Null)]
#[case::encoded(Some("=?base64?dGFzay5hc3NpZ25lZA==?="), 200, Value::Null)]
#[case::missing(None, 200, Value::Null)]
#[case::another(Some("task.closed"), 400, json!(-32020))]
#[tokio::test]
async fn a_name_in_the_headers_is_the_one_of_the_body(
    #[case] name: Option<&str>,
    #[case] status: u16,
    #[case] code: Value,
) {
    let receiver = Receiver::start().await;
    let mut request = modern("kim", "events/subscribe", wish(&receiver.url));
    if let Some(name) = name {
        request
            .headers_mut()
            .insert("mcp-name", name.parse().unwrap());
    }
    let (answered, answer) = shop().answer(request).await;
    assert_eq!(
        (answered.as_u16(), &answer["error"]["code"]),
        (status, &code),
        "{answer}"
    );
}

#[rstest]
#[case::omitted(None, 3600)]
#[case::for_ever(Some(Value::Null), 86_400)]
#[case::an_hour(Some(json!(3_600_000)), 3600)]
#[case::fraction(Some(json!(120_000.5)), 120)]
#[case::too_short(Some(json!(1)), 60)]
#[case::negative(Some(json!(-5)), 60)]
#[case::a_year(Some(json!(31_536_000_000_u64)), 86_400)]
#[tokio::test]
async fn a_subscription_always_ends(#[case] asked: Option<Value>, #[case] seconds: i64) {
    let shop = shop();
    let receiver = Receiver::start().await;
    let mut params = wish(&receiver.url);
    params.as_object_mut().unwrap().remove("ttlMs");
    if let Some(asked) = asked {
        params["ttlMs"] = asked;
    }
    let granted = shop.subscribe("kim", params).await;
    let until = granted["refreshBefore"].as_str().unwrap();
    let left = DateTime::parse_from_rfc3339(until).unwrap().to_utc() - Utc::now();
    assert!(
        (seconds - 10..=seconds).contains(&left.num_seconds()),
        "{left}"
    );
}

/// The limit is one of live subscriptions, and does not keep a client from renewing.
#[tokio::test]
async fn a_principal_has_so_many_subscriptions() {
    let shop = shop_of(|events| events.limit(1));
    let receiver = Receiver::start().await;
    shop.subscribe("kim", wish(&receiver.url)).await;
    assert!(shop.subscribe("kim", wish(&receiver.url)).await["id"].is_string());
    let mut another = wish(&receiver.url);
    another["arguments"] = json!({});
    let refused = shop.subscribe("kim", another.clone()).await;
    assert_eq!(
        refused,
        json!({
            "code": -32025, "message": "ResourceExhausted",
            "data": { "limit": "subscriptions", "max": 1 },
        })
    );
    assert!(shop.subscribe("lee", another.clone()).await["id"].is_string());
    shop.change(|subscription| subscription.expires_at = Utc::now());
    assert!(shop.subscribe("kim", another).await["id"].is_string());
    assert_eq!(shop.stored("kim").len(), 1, "the expired one is gone");
}

/// Nobody can have a host asked again and again.
#[tokio::test]
async fn a_host_is_not_asked_without_end() {
    let shop = shop();
    let receiver = Receiver::with(Manner {
        to_questions: Some((StatusCode::NOT_FOUND, "")),
        ..Manner::default()
    });
    let mut receiver = receiver.await;
    for index in 0..30 {
        let refused = shop
            .subscribe(&format!("user{index}"), wish(&receiver.url))
            .await;
        assert_eq!(refused["code"], -32027, "{refused}");
        receiver.next().await;
    }
    let refused = shop.subscribe("another", wish(&receiver.url)).await;
    assert_eq!(
        refused["data"],
        json!({ "limit": "verifications", "max": 30 })
    );
    receiver.is_left_alone().await;
}

/// The receiver of a principal without access is told once, whatever it makes of it.
#[tokio::test]
async fn a_revoked_principal_is_told_so() {
    let shop = shop();
    let mut receiver = Receiver::start().await;
    shop.subscribe("kim", wish(&receiver.url)).await;
    shop.subscribe("lee", wish(&receiver.url)).await;
    for _ in 0..2 {
        receiver.next().await;
    }
    receiver.answers(&[500, 400]);
    shop.events.revoke("kim").await.unwrap();
    assert!(shop.stored("kim").is_empty());
    for _ in 0..2 {
        let over = receiver.next().await;
        assert!(over.is_signed_with(&[SECRET]));
        assert!(over.header("webhook-id").starts_with("msg_terminated_"));
        assert_eq!(
            over.body,
            json!({
                "type": "terminated",
                "error": {
                    "code": -32024, "message": "Forbidden", "data": { "reason": "Access revoked" },
                },
            })
        );
    }
    shop.assign("LAN-1", 7);
    receiver.is_left_alone().await;
    assert_eq!(shop.stored("lee").len(), 1);
}

/// What no receiver would take is not sent, and what has the largest size is.
#[rstest]
#[case::object(json!({ "a": 1 }), true)]
#[case::no_object(json!([1]), false)]
#[case::largest(json!({ "a": "x".repeat(256 * 1024 - 109) }), true)]
#[case::too_large(json!({ "a": "x".repeat(256 * 1024 - 108) }), false)]
#[tokio::test]
async fn an_event_is_an_object_of_some_size(#[case] data: Value, #[case] sent: bool) {
    let shop = shop();
    let mut receiver = Receiver::start().await;
    let mut params = wish(&receiver.url);
    params["name"] = "anything".into();
    params["arguments"] = json!({});
    let granted = shop.subscribe("kim", params).await;
    assert!(granted["id"].is_string(), "{granted}");
    receiver.next().await;
    shop.emit("kim", Anything(data.clone()));
    if sent {
        let got = receiver.next().await;
        assert_eq!(got.body["data"], data);
        assert!(got.raw.len() <= 256 * 1024, "{}", got.raw.len());
    }
    receiver.is_left_alone().await;
}

/// A store that fails is no reason to tell a client more, or to send to who may be gone.
#[derive(Clone)]
struct Failing;

#[allow(clippy::unused_async_trait_impl)] // as an app writes it
impl Store for Failing {
    type Error = &'static str;

    async fn put(&self, _: Subscription) -> Result<(), &'static str> {
        Err("password of the database")
    }

    async fn remove(&self, _: &str, _: &str) -> Result<bool, &'static str> {
        Err("password of the database")
    }

    async fn of(&self, _: &str) -> Result<Vec<Subscription>, &'static str> {
        Err("password of the database")
    }
}

#[tokio::test]
async fn a_failing_store_is_an_internal_error() {
    let mut shop = shop();
    shop.events = Events::new(types(), Failing).allow_loopback();
    let config = McpConfig::new("/mcp").events(shop.events.clone());
    let app = tools().merge(subscriber(who)).layer(from_fn(sign_in));
    shop.app = mcp(app, config);
    for method in ["events/subscribe", "events/unsubscribe"] {
        let refused = shop.ask("kim", method, wish("http://127.0.0.1:1/")).await;
        assert_eq!(
            refused,
            json!({ "code": -32603, "message": "Internal error" })
        );
    }
    let failed = shop.events.revoke("kim").await.unwrap_err();
    assert!(failed.to_string().contains("password"), "the app is told");
}

/// What a server with events says of itself, to old and new clients.
#[rstest]
#[case("modern_discover", modern("kim", "server/discover", json!({})))]
#[case("modern_list", modern("kim", "events/list", json!({})))]
#[case("modern_poll", modern("kim", "events/poll", json!({})))]
#[case("legacy_initialize", legacy("kim", "initialize", &json!({ "protocolVersion": "2025-11-25" })))]
#[case("legacy_list", legacy("kim", "events/list", &json!({})))]
#[tokio::test]
async fn a_server_with_events_says_so(#[case] name: &str, #[case] request: Request) {
    let (status, answer) = shop().answer(request).await;
    assert_snapshot!(format!("says_{name}"), format!("{status}\n{answer:#}"));
}

/// Old clients subscribe as new ones do.
#[tokio::test]
async fn a_client_of_an_old_revision_subscribes() {
    let shop = shop();
    let mut receiver = Receiver::start().await;
    let request = legacy("kim", "events/subscribe", &wish(&receiver.url));
    let (_, answer) = shop.answer(request).await;
    let granted = answer["result"].as_object().unwrap();
    let members: Vec<_> = granted.keys().collect();
    assert_eq!(members, ["cursor", "id", "refreshBefore", "truncated"]);
    receiver.next().await;
    shop.assign("LAN-1", 7);
    assert_eq!(receiver.next().await.body["eventId"], "change-1");
}

/// Later versions have to read what this one stores, and a log never has the secret.
#[test]
fn a_subscription_is_stored_as_json() {
    let mut subscription = Subscription {
        id: "sub_1".to_owned(),
        principal: "kim".to_owned(),
        event: "task.assigned".to_owned(),
        arguments: Map::new(),
        url: "https://hooks.example.com/1".to_owned(),
        expires_at: DateTime::from_timestamp(1_798_848_000, 0).unwrap(),
        secret: Secret::read(SECRET.to_owned()).unwrap(),
        previous: None,
    };
    assert_snapshot!(
        "stored",
        serde_json::to_string_pretty(&subscription).unwrap()
    );
    let old = subscription.clone();
    subscription.secret = Secret::read(NEW_SECRET.to_owned()).unwrap();
    subscription.renew(&old, old.expires_at);
    let stored = serde_json::to_string_pretty(&subscription).unwrap();
    assert_snapshot!("stored_with_two_secrets", stored);
    let read: Subscription = serde_json::from_str(&stored).unwrap();
    assert_eq!(serde_json::to_string_pretty(&read).unwrap(), stored);
    let shown = format!("{subscription:?}");
    assert!(
        shown.contains("Secret(..)") && !shown.contains("whsec_"),
        "{shown}"
    );
    for key in [SECRET, NEW_SECRET] {
        assert!(!shown.contains(&key[6..]), "{shown}");
    }
    // The old secret is good for five minutes, and is kept when nothing else changes.
    let at = |seconds| {
        subscription
            .secrets(old.expires_at + Duration::from_secs(seconds))
            .count()
    };
    assert_eq!((at(0), at(299), at(300)), (2, 2, 1));
    let mut again = subscription.clone();
    again.previous = None;
    again.renew(&subscription, old.expires_at);
    assert!(again.previous.is_some());
}

/// It was both before it had events, and an app may count on that.
#[test]
fn a_config_may_still_cross_a_caught_panic() {
    fn may<T: std::panic::UnwindSafe + std::panic::RefUnwindSafe>() {}
    may::<McpConfig>();
    may::<Events>();
}

#[test]
#[should_panic(expected = "two MCP events are named `anything`")]
fn two_events_have_two_names() {
    let _ = types().plain::<Anything>("{}");
}
