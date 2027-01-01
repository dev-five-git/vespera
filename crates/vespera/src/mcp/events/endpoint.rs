//! `events/list`, `events/subscribe` and `events/unsubscribe`.

use std::{borrow::Cow, sync::Arc, time::Duration};

use axum::{
    body::Body,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{Response, Result},
};
use chrono::Utc;
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::{
    Events, StoreError, Subscribing, Subscription,
    address::{NO_URL, Target},
    post::Failure,
    send::written,
    sign::{Secret, subscription_id},
    subscriber::{Asked, PATH},
    tell,
};
use crate::mcp::{
    Endpoint, asks_to_sign_in,
    client::Client,
    protocol::{Era, INTERNAL_ERROR, Message, Refusal},
    tools::Tools,
};

const NOT_FOUND: i32 = -32023;
pub const FORBIDDEN: i32 = -32024;
const RESOURCE_EXHAUSTED: i32 = -32025;
const UNSUPPORTED: i32 = -32026;
const CALLBACK_ENDPOINT: i32 = -32027;

/// How long a subscription lasts for a client that asks for no time, and the limits of
/// what one can ask for. `null`, for ever, is the longest: a client that is gone does not
/// come back to end it.
const USUAL: Duration = Duration::from_secs(60 * 60);
const SHORTEST: Duration = Duration::from_secs(60);
const LONGEST: Duration = Duration::from_secs(24 * 60 * 60);

/// The most a subscription may keep as its arguments.
const ARGUMENTS: usize = 32 * 1024;

/// How often a minute one principal may have URLs asked whether they want webhooks, and
/// how often one host is asked.
const QUESTIONS: u32 = 30;

/// The result of `events/list`.
#[derive(Serialize)]
struct EventList<'a> {
    events: Vec<&'a Value>,
}

/// The result of `events/subscribe`. OpenClaw refuses one without a `cursor`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Granted<'a> {
    id: &'a str,
    refresh_before: String,
    cursor: Option<&'static str>,
    truncated: bool,
}

/// Why nobody is subscribed.
enum Denial {
    Callback(Failure),
    /// So many at most of what is named.
    TooMany(&'static str, usize),
    Store(StoreError),
}

impl From<Failure> for Denial {
    fn from(failure: Failure) -> Self {
        Self::Callback(failure)
    }
}

impl From<StoreError> for Denial {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl Denial {
    fn refusal(self, message: &Message) -> Refusal {
        match self {
            Self::Callback(failure) => message.refuse(
                CALLBACK_ENDPOINT,
                "CallbackEndpointError",
                Some(json!({ "reason": failure.as_str() })),
            ),
            Self::TooMany(what, most) => message.refuse(
                RESOURCE_EXHAUSTED,
                "ResourceExhausted",
                Some(json!({ "limit": what, "max": most })),
            ),
            Self::Store(error) => failed(message, &error),
        }
    }
}

/// The client is told that something is wrong here, and the log what.
fn failed(message: &Message, error: &StoreError) -> Refusal {
    tell(&error.to_string());
    message.refuse(INTERNAL_ERROR, "Internal error", None)
}

/// What the capabilities of a server with events say of them.
pub fn announce(capabilities: &mut Value) {
    capabilities["events"] = json!({});
    capabilities["extensions"] = json!({ "io.modelcontextprotocol/events": {} });
}

impl Endpoint {
    /// Answers `message`, one of the methods `events/..`.
    pub(in crate::mcp) async fn answer_events(
        &self,
        events: &Events,
        mut message: Message,
        era: Era,
        headers: &HeaderMap,
        tools: &Tools,
        client: &Client,
    ) -> Result<Response> {
        let ends = match message.method.as_str() {
            "events/list" => {
                let events = events.types.0.iter().map(|event| &event.shown).collect();
                return Ok(message.reply(era, tools, EventList { events }));
            }
            "events/subscribe" => false,
            "events/unsubscribe" => true,
            _ => return Err(message.unknown_method(era).into()),
        };
        let name =
            text(&message.params, "name").map_err(|reason| message.invalid_params(reason))?;
        // The specification wants a request without the header refused, but the MCP
        // TypeScript SDK 2.4, and OpenClaw with it, sends none for the events.
        if headers.contains_key("mcp-name") && era == Era::Modern {
            message.check_header(headers, "Mcp-Name", &name)?;
        }
        let arguments = match message.params.remove("arguments") {
            None => Map::new(),
            Some(Value::Object(arguments)) => arguments,
            Some(_) => {
                return Err(message
                    .invalid_params("`arguments` must be an object")
                    .into());
            }
        };
        let delivery = message.params.get("delivery").and_then(Value::as_object);
        let delivery = delivery.cloned().unwrap_or_default();
        let url = text(&delivery, "url").map_err(|_| message.invalid_params(NO_URL))?;
        let subscribing = Subscribing {
            event: name,
            arguments,
            ends,
        };
        if ends {
            let principal = self.principal(&message, &subscribing, client).await?;
            let removed = events.unsubscribe(&principal, &url, subscribing).await;
            return match removed {
                Ok(true) => Ok(message.reply(era, tools, Map::new())),
                Ok(false) => {
                    let data = json!({ "kind": "subscription" });
                    Err(message.refuse(NOT_FOUND, "NotFound", Some(data)).into())
                }
                Err(error) => Err(failed(&message, &error).into()),
            };
        }
        let wanted = Wanted::read(events, &message, &delivery, url, &subscribing)?;
        let principal = self.principal(&message, &subscribing, client).await?;
        let granted = events.subscribe(principal, subscribing, wanted).await;
        let granted = granted.map_err(|denial| denial.refusal(&message))?;
        let granted = Granted {
            id: &granted.id,
            refresh_before: written(granted.expires_at),
            cursor: None,
            truncated: false,
        };
        Ok(message.reply(era, tools, granted))
    }

    /// Who the client is, by the handler the app has for it. What its layers answer a client
    /// that has to sign in is the answer.
    async fn principal(
        &self,
        message: &Message,
        subscribing: &Subscribing,
        client: &Client,
    ) -> Result<String> {
        let asked = Asked {
            subscribing: subscribing.clone(),
            answer: Arc::default(),
        };
        let mut request = client.request(Method::GET, Uri::from_static(PATH), Body::empty());
        request.extensions_mut().insert(asked.clone());
        let response = self.ask(request).await;
        if asks_to_sign_in(&response) {
            return Err(response.into());
        }
        let status = response.status();
        let answer = asked.answer.get();
        if status.is_success()
            && let Some(Some(principal)) = answer
        {
            return Ok(principal.clone().into_id());
        }
        let unmounted = status == StatusCode::NOT_FOUND || status == StatusCode::METHOD_NOT_ALLOWED;
        if answer.is_none() && (unmounted || status.is_success()) {
            tell(
                "nobody can subscribe to the MCP events: merge `mcp_events::subscriber(..)` into \
                 the router, before its layers",
            );
            return Err(message
                .refuse(INTERNAL_ERROR, "Internal error", None)
                .into());
        }
        if status.is_server_error() {
            return Err(message
                .refuse(INTERNAL_ERROR, "Internal error", None)
                .into());
        }
        Err(message.refuse(FORBIDDEN, "Forbidden", None).into())
    }
}

/// The text `name` of `object`.
fn text(object: &Map<String, Value>, name: &str) -> std::result::Result<String, String> {
    let value = object.get(name).and_then(Value::as_str);
    let value = value.map(str::to_owned);
    value.ok_or_else(|| format!("`{name}` must be a text"))
}

/// What a subscription is to be, once everything that can be read off the request is right.
struct Wanted {
    url: String,
    target: Target,
    secret: Secret,
    time: Duration,
}

impl Wanted {
    fn read(
        events: &Events,
        message: &Message,
        delivery: &Map<String, Value>,
        url: String,
        subscribing: &Subscribing,
    ) -> std::result::Result<Self, Refusal> {
        let Some(event) = events.types.get(&subscribing.event) else {
            let data = json!({ "kind": "event" });
            return Err(message.refuse(NOT_FOUND, "NotFound", Some(data)));
        };
        let mode = delivery.get("mode").and_then(Value::as_str);
        if mode != Some("webhook") {
            let data = json!({ "feature": "deliveryMode", "value": mode });
            return Err(message.refuse(UNSUPPORTED, "Unsupported", Some(data)));
        }
        let invalid = |reason: Cow<'static, str>| message.invalid_params(reason);
        check(&event.shown["inputSchema"], &subscribing.arguments)
            .and_then(|()| (event.check)(&subscribing.arguments))
            .map_err(|reason| invalid(format!("`arguments`: {reason}").into()))?;
        let target = Target::read(&url, events.post.reach);
        let target = target.map_err(|reason| invalid(reason.into()))?;
        let secret = text(delivery, "secret").ok().and_then(Secret::read);
        let secret = secret.ok_or_else(|| {
            invalid(
                "`delivery.secret` must be `whsec_` and the base64 of 24 to 64 random bytes".into(),
            )
        })?;
        let time = match message.params.get("ttlMs") {
            None => USUAL,
            Some(Value::Null) => LONGEST,
            Some(Value::Number(number)) => {
                let seconds = number.as_f64().unwrap_or_default() / 1000.0;
                let time = Duration::try_from_secs_f64(seconds).unwrap_or_default();
                time.clamp(SHORTEST, LONGEST)
            }
            Some(_) => return Err(invalid("`ttlMs` must be a number or null".into())),
        };
        Ok(Self {
            url,
            target,
            secret,
            time,
        })
    }
}

/// Refuses arguments the event does not have: one that is misspelled would filter nothing,
/// and the client be told of everything.
fn check(schema: &Value, arguments: &Map<String, Value>) -> std::result::Result<(), String> {
    let unknown = |name: &&String| schema["properties"].get(name.as_str()).is_none();
    if schema["additionalProperties"] == false
        && let Some(name) = arguments.keys().find(unknown)
    {
        return Err(format!("there is no argument `{name}`"));
    }
    let length = Value::Object(arguments.clone()).to_string().len();
    if length > ARGUMENTS {
        return Err(format!("they are longer than {ARGUMENTS} bytes"));
    }
    Ok(())
}

impl Events {
    /// Subscribes `principal`, or renews what it has.
    async fn subscribe(
        &self,
        principal: String,
        subscribing: Subscribing,
        wanted: Wanted,
    ) -> std::result::Result<Subscription, Denial> {
        let Wanted {
            url,
            target,
            secret,
            time,
        } = wanted;
        let Subscribing {
            event, arguments, ..
        } = subscribing;
        let arguments = Value::Object(arguments);
        let id = subscription_id(&principal, &url, &event, &arguments);
        let Value::Object(arguments) = arguments else {
            unreachable!("it was made of an object")
        };
        let mut subscription = Subscription {
            id,
            principal,
            event,
            arguments,
            url,
            expires_at: Utc::now() + time,
            secret,
            previous: None,
        };
        // Only a URL that said yes is ever stored, so one this principal has is good.
        let turn = self.lanes.turn(&subscription.principal).await;
        let own = self.room(&subscription).await?;
        drop(turn);
        if !own.iter().any(|other| other.url == subscription.url) {
            let names = [
                format!("principal {}", subscription.principal),
                format!("host {}", target.host),
            ];
            if !names.iter().all(|name| self.quota.take(name, QUESTIONS)) {
                return Err(Denial::TooMany("verifications", QUESTIONS as usize));
            }
            self.confirm(&subscription, &target).await?;
        }
        // Read again, since the receiver took its time: from here on it is one change.
        let _turn = self.lanes.turn(&subscription.principal).await;
        let own = self.room(&subscription).await?;
        if let Some(old) = own.iter().find(|other| other.id == subscription.id) {
            subscription.renew(old, Utc::now());
        }
        self.store.put(subscription.clone()).await?;
        Ok(subscription)
    }

    /// The live subscriptions of the principal of `subscription`, when it can have this one
    /// too. Those that expired are removed, so it has to be the turn of the principal: one
    /// of them may be renewed at the same time.
    async fn room(
        &self,
        subscription: &Subscription,
    ) -> std::result::Result<Vec<Subscription>, Denial> {
        let principal = &subscription.principal;
        let now = Utc::now();
        let own = self.store.of(principal).await?;
        let (own, expired): (Vec<_>, Vec<_>) = own.into_iter().partition(|own| own.is_live(now));
        for expired in expired {
            self.store.remove(principal, &expired.id).await?;
        }
        let renewed = own.iter().any(|other| other.id == subscription.id);
        if !renewed && own.len() >= self.limit {
            return Err(Denial::TooMany("subscriptions", self.limit));
        }
        Ok(own)
    }

    /// Ends a subscription of `principal`; `false` when there is none.
    async fn unsubscribe(
        &self,
        principal: &str,
        url: &str,
        subscribing: Subscribing,
    ) -> std::result::Result<bool, StoreError> {
        let Subscribing {
            event, arguments, ..
        } = subscribing;
        let id = subscription_id(principal, url, &event, &Value::Object(arguments));
        let _turn = self.lanes.turn(principal).await;
        self.store.remove(principal, &id).await
    }
}
