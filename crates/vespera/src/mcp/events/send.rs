//! What is sent to a subscription: its events, the question whether it wants them, and its
//! end.

use std::collections::BTreeSet;

use axum::{
    body::Bytes,
    http::{HeaderName, HeaderValue, StatusCode},
};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serialize;
use serde_json::{Value, json};

use super::{
    Event, Events, Occurrence, StoreError, Subscription,
    address::Target,
    arguments_of,
    lanes::Attempts,
    post::{Failure, Reply},
    sign::{challenge, message_id, same, signature},
    tell,
};

/// The largest body a receiver has to take.
const LARGEST: usize = 256 * 1024;

/// The body of a webhook that tells of an event.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Told<'a> {
    event_id: &'a str,
    name: &'static str,
    timestamp: String,
    data: Value,
    /// There is no replay. OpenClaw refuses a webhook that leaves it out.
    cursor: Option<&'static str>,
}

/// A time as a client reads it.
pub fn written(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Millis, true)
}

impl Events {
    /// Sends `occurrence` to the subscriptions of `principals` that want it.
    pub(super) async fn announce<E: Event>(
        self,
        principals: BTreeSet<String>,
        occurrence: Occurrence<E>,
    ) {
        let body = match self.body(&occurrence) {
            Ok(body) => body,
            Err(reason) => {
                return tell(&format!(
                    "the MCP event `{}` is not sent: {reason}",
                    E::NAME
                ));
            }
        };
        for principal in principals {
            let subscriptions = match self.store.of(&principal).await {
                Ok(subscriptions) => subscriptions,
                Err(error) => {
                    tell(&format!("an MCP event `{}` is not sent: {error}", E::NAME));
                    continue;
                }
            };
            let now = Utc::now();
            for subscription in subscriptions {
                let wanted = subscription.event == E::NAME
                    && subscription.is_live(now)
                    && arguments_of::<E>(&subscription.arguments)
                        .is_ok_and(|arguments| occurrence.event.matches(&arguments));
                if wanted {
                    tokio::spawn(self.clone().deliver(subscription, body.clone()));
                }
            }
        }
    }

    /// The webhook that tells of `occurrence`, or why there can be none.
    fn body<E: Event>(&self, occurrence: &Occurrence<E>) -> Result<Bytes, String> {
        if self.types.get(E::NAME).is_none() {
            return Err("it is not listed in the `mcp_events!` of this app".to_owned());
        }
        if !(1..=1024).contains(&occurrence.id.len()) {
            return Err("its `id` has to have 1 to 1024 bytes".to_owned());
        }
        let data = serde_json::to_value(&occurrence.event).map_err(|error| error.to_string())?;
        if !data.is_object() {
            return Err("it is no JSON object".to_owned());
        }
        let told = Told {
            event_id: &occurrence.id,
            name: E::NAME,
            timestamp: written(occurrence.at),
            data,
            cursor: None,
        };
        let body = serde_json::to_vec(&told).map_err(|error| error.to_string())?;
        if body.len() > LARGEST {
            let length = body.len();
            return Err(format!(
                "it has {length} bytes, and a webhook at most {LARGEST}"
            ));
        }
        Ok(body.into())
    }

    /// Sends `body` until it arrives, nobody wants it any more, or no attempt is left.
    async fn deliver(self, subscription: Subscription, body: Bytes) {
        let Ok(target) = Target::read(&subscription.url, self.post.reach) else {
            return tell("the URL of an MCP subscription in the store is none webhooks may go to");
        };
        let name = subscription.event.clone();
        let Some(_waiting) = self.lanes.join(&target.host) else {
            let host = &target.host;
            return tell(&format!(
                "an MCP event `{name}` is not sent: too many wait for `{host}` already"
            ));
        };
        let message = message_id("");
        let (principal, id) = (subscription.principal.clone(), subscription.id.clone());
        let mut known = Some(subscription);
        let mut attempts = Attempts::new(self.waits);
        loop {
            // After a wait it may have ended, or have another secret.
            let subscription = match known.take() {
                Some(subscription) => Ok(Some(subscription)),
                None => self.current(&principal, &id).await,
            };
            let reason = match subscription {
                Ok(None) => return,
                Ok(Some(subscription)) => {
                    let sent = self.attempt(&subscription, &target, &message, &body).await;
                    let Some(failure) = sent else { return };
                    failure.as_str().to_owned()
                }
                Err(error) => error.to_string(),
            };
            if !attempts.again().await {
                let host = &target.host;
                return tell(&format!(
                    "an MCP event `{name}` did not arrive at `{host}`: {reason}"
                ));
            }
        }
    }

    /// Sends `body` once; the failure when it is worth another attempt.
    async fn attempt(
        &self,
        subscription: &Subscription,
        target: &Target,
        message: &str,
        body: &Bytes,
    ) -> Option<Failure> {
        let _place = self.lanes.enter(&target.host).await;
        let sent = self
            .send(subscription, target, message, body.clone(), false)
            .await;
        match sent {
            // By the specification the receiver does not want this one, however often.
            Ok(Reply {
                status: StatusCode::GONE | StatusCode::PAYLOAD_TOO_LARGE,
                ..
            }) => None,
            Ok(reply) => reply.failure(),
            Err(failure) => Some(failure),
        }
    }

    /// The subscription `id` of `principal` as it is now; `None` when it ended.
    async fn current(&self, principal: &str, id: &str) -> Result<Option<Subscription>, StoreError> {
        let own = self.store.of(principal).await?;
        let now = Utc::now();
        let mut own = own.into_iter();
        Ok(own.find(|current| current.id == id && current.is_live(now)))
    }

    /// Tells the receiver of `subscription`, which is no longer stored, that it ended.
    pub(super) fn say_goodbye(&self, subscription: Subscription) {
        let events = self.clone();
        tokio::spawn(async move {
            let Ok(target) = Target::read(&subscription.url, events.post.reach) else {
                return;
            };
            let Some(_waiting) = events.lanes.join(&target.host) else {
                return;
            };
            let body = json!({
                "type": "terminated",
                "error": {
                    "code": super::endpoint::FORBIDDEN,
                    "message": "Forbidden",
                    "data": { "reason": "Access revoked" },
                },
            });
            let body = Bytes::from(body.to_string());
            let message = message_id("terminated");
            let mut attempts = Attempts::new(events.waits);
            loop {
                let sent = events
                    .attempt(&subscription, &target, &message, &body)
                    .await;
                // Not every receiver knows this message, and one that does not says `4xx`.
                let done = matches!(sent, None | Some(Failure::Http4xx));
                if done || !attempts.again().await {
                    return;
                }
            }
        });
    }

    /// Asks the receiver whether it wants the webhooks of `subscription`: anyone can name
    /// the URL of somebody else.
    pub(super) async fn confirm(
        &self,
        subscription: &Subscription,
        target: &Target,
    ) -> Result<(), Failure> {
        let challenge = challenge();
        let body = json!({ "type": "verification", "challenge": challenge });
        let body = Bytes::from(body.to_string());
        let message = message_id("verification");
        let reply = self
            .send(subscription, target, &message, body, true)
            .await?;
        if let Some(failure) = reply.failure() {
            return Err(failure);
        }
        let echo = serde_json::from_slice::<Value>(&reply.body.unwrap_or_default());
        let echo = echo.unwrap_or_default();
        let echoed = echo["challenge"].as_str();
        if echoed.is_some_and(|echoed| same(echoed, &challenge)) {
            Ok(())
        } else {
            Err(Failure::ChallengeFailed)
        }
    }

    /// Sends the message `id` once, signed now.
    async fn send(
        &self,
        subscription: &Subscription,
        target: &Target,
        id: &str,
        body: Bytes,
        reads: bool,
    ) -> Result<Reply, Failure> {
        let now = Utc::now();
        let timestamp = now.timestamp();
        let signature = signature(subscription.secrets(now), id, timestamp, &body);
        let headers = [
            ("webhook-id", id),
            ("webhook-timestamp", &timestamp.to_string()),
            ("webhook-signature", &signature),
            ("x-mcp-subscription-id", &subscription.id),
        ];
        let headers = headers.into_iter().filter_map(|(name, value)| {
            let value = HeaderValue::from_str(value).ok()?;
            Some((HeaderName::from_static(name), value))
        });
        self.post.send(target, headers.collect(), body, reads).await
    }
}
