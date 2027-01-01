//! The events of an MCP server: what happens in the app, sent as signed webhooks to the
//! clients that subscribed (the `io.modelcontextprotocol/events` extension, SEP-3415).
//!
//! An AI client that has the tools of the app can also be told when something happens in
//! it, instead of asking again and again. The app says what can happen ([`Event`]), who
//! subscribes ([`subscriber`]), where the subscriptions are kept ([`Store`]) and, each
//! time, whom it concerns ([`Events::emit`]). The protocol, the check of the URLs, the
//! signatures and the repeated attempts are vespera's.
//!
//! ```ignore
//! use vespera::{McpConfig, Schema, mcp_events::{self, Event, Events, Occurrence, Principal}};
//!
//! /// A task was assigned to you.
//! #[derive(Serialize, Schema)]
//! pub struct TaskAssigned { key: String, project_id: Uuid }
//!
//! #[derive(Deserialize, Schema)]
//! pub struct TaskFilter {
//!     /// Only the tasks of this project.
//!     project_id: Option<Uuid>,
//! }
//!
//! impl Event for TaskAssigned {
//!     const NAME: &'static str = "task.assigned";
//!     type Arguments = TaskFilter;
//!     fn matches(&self, filter: &TaskFilter) -> bool {
//!         filter.project_id.is_none_or(|id| id == self.project_id)
//!     }
//! }
//!
//! async fn who(Extension(user): Extension<User>) -> Principal {
//!     Principal::new(user.id)
//! }
//!
//! let events = Events::new(vespera::mcp_events![TaskAssigned(TaskFilter)], store);
//! let app = vespera!(title = "My API")
//!     .merge(mcp_events::subscriber(who))
//!     .layer(sign_in)
//!     .with_state(AppState { events: events.clone(), .. });
//! let app = vespera::mcp(app, McpConfig::new("/mcp").events(events));
//!
//! // In the handler that assigns a task, after its transaction is committed:
//! state.events.emit([assignee.id], Occurrence { id: change.id.to_string(), at: change.at, event });
//! ```
//!
//! The app needs a route flagged `mcp` as well: the endpoint is the one of its tools.
//!
//! # What may be lost
//!
//! A webhook that does not arrive is tried again, five times within 15 minutes. That is
//! kept **in memory**: what was waiting when the server stops or restarts is gone, and so
//! is what happens while the receiver is down for longer. Nothing can be asked for again
//! either (`cursor` is always `null`). So events tell a client early, and do not replace
//! a look at the data itself: one that must not miss anything still has to compare with a
//! tool call now and then, after a restart above all.
//!
//! An event may also arrive twice, or after a later one. Its
//! [`id`](Occurrence::id) tells the first, its [time](Occurrence::at) the second.
//!
//! # Protocol
//!
//! Delivery is by webhook alone (no `events/poll`, no `events/stream`), for clients of
//! every revision the endpoint speaks. Three things are as receivers need them and not
//! as one might expect:
//!
//! - `webhook-id` names the message, not the event: it is never the `eventId`. The
//!   specification asks for that, while the documentation of OpenAI calls them the same.
//! - A request without the `Mcp-Name` header is answered, though the specification wants it
//!   refused: the MCP TypeScript SDK (2.4) does not send it for events. One that differs
//!   from the body is refused.
//! - The support is announced as `capabilities.events` too, where OpenAI and OpenClaw look
//!   for it, beside `capabilities.extensions`.

mod address;
mod endpoint;
mod lanes;
mod post;
mod send;
mod sign;
mod store;
mod subscriber;

use std::{collections::BTreeSet, fmt, sync::Arc, time::Duration};

use chrono::{DateTime, Utc};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};

pub(super) use self::endpoint::announce;
use self::{
    address::Reach,
    lanes::{Lanes, Quota, WAITS},
    post::Post,
    store::AnyStore,
};
pub use self::{
    store::{MemoryStore, Store, StoreError, Subscription},
    subscriber::{Principal, Subscribing, subscriber},
};

/// Something that happens in the app. The type is what a client is told of it: its doc
/// comment describes the event, and its [`Schema`](crate::Schema) the `data` of a webhook.
///
/// Keep it small, an id and what one needs to decide whether to look: a client gets the
/// rest with a tool, with the rights it has then. Fields may be added to it later, but none
/// removed or renamed, since subscriptions outlive a version of the app.
pub trait Event: Serialize + Send + 'static {
    /// What clients subscribe to, such as `task.assigned`: 1 to 256 visible ASCII
    /// characters.
    const NAME: &'static str;

    /// What a subscription may be narrowed with: a struct with
    /// [`Schema`](derive@crate::Schema), or `()`.
    type Arguments: DeserializeOwned;

    /// Whether a subscription with `arguments` is told of this one.
    fn matches(&self, arguments: &Self::Arguments) -> bool;
}

/// One time an [`Event`] happened.
#[derive(Clone, Debug)]
pub struct Occurrence<E> {
    /// The `eventId`, by which a client knows that it was told before: the same for the
    /// same occurrence however often it is emitted, and another for any other. The id of
    /// the row that records it is a good one.
    pub id: String,
    /// When it happened, not when it is told.
    pub at: DateTime<Utc>,
    pub event: E,
}

/// The events of an app, as [`mcp_events!`](macro@crate::mcp_events) lists them.
#[derive(Debug, Default)]
pub struct EventTypes(Vec<EventType>);

/// What is known of an [`Event`] without its type.
struct EventType {
    name: &'static str,
    /// What `events/list` says of it.
    shown: Value,
    /// What is wrong with arguments.
    check: fn(&Map<String, Value>) -> Result<(), String>,
}

impl fmt::Debug for EventType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)
    }
}

impl EventTypes {
    #[doc(hidden)]
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `E`, whose arguments are the type `A` that `table` describes.
    #[doc(hidden)]
    #[must_use]
    pub fn with<E, A>(self, table: &str) -> Self
    where
        E: Event<Arguments = A> + crate::Schema,
        A: DeserializeOwned + crate::Schema,
    {
        self.add::<E>(table)
    }

    /// Adds `E`, which has no arguments.
    #[doc(hidden)]
    #[must_use]
    pub fn plain<E>(self, table: &str) -> Self
    where
        E: Event<Arguments = ()> + crate::Schema,
    {
        self.add::<E>(table)
    }

    fn add<E: Event>(mut self, table: &str) -> Self {
        let name = E::NAME;
        assert!(
            (1..=256).contains(&name.len()) && name.bytes().all(|byte| byte.is_ascii_graphic()),
            "the name of an MCP event is 1 to 256 visible ASCII characters: `{name}`"
        );
        assert!(
            self.get(name).is_none(),
            "two MCP events are named `{name}`"
        );
        let mut shown: Value =
            serde_json::from_str(table).expect("a table is what `mcp_events!` wrote");
        shown["name"] = name.into();
        shown["delivery"] = ["webhook"].into();
        if shown["description"].is_null() {
            shown["description"] = name.into();
        }
        self.0.push(EventType {
            name,
            shown,
            check: |arguments| arguments_of::<E>(arguments).map(drop),
        });
        self
    }

    fn get(&self, name: &str) -> Option<&EventType> {
        self.0.iter().find(|event| event.name == name)
    }
}

/// The arguments of a subscription to `E`, or what is wrong with them.
fn arguments_of<E: Event>(arguments: &Map<String, Value>) -> Result<E::Arguments, String> {
    let read = serde_json::from_value(Value::Object(arguments.clone()));
    if arguments.is_empty() {
        // `()` is `null` in JSON.
        return read
            .or_else(|error| serde_json::from_value(Value::Null).map_err(|_| error.to_string()));
    }
    read.map_err(|error| error.to_string())
}

/// The events of an app, and what sends them. Clones are one and the same: give one to the
/// endpoint ([`McpConfig::events`](crate::McpConfig::events)) and keep one in the state of
/// the app.
#[derive(Clone)]
pub struct Events {
    types: Arc<EventTypes>,
    store: Arc<dyn AnyStore>,
    limit: usize,
    post: Post,
    lanes: Arc<Lanes>,
    quota: Arc<Quota>,
    waits: [Duration; 4],
}

// What is shared is behind locks that are taken again after a panic, so a caught one leaves
// nothing half done. Said here because `dyn AnyStore` cannot say it, and `McpConfig` was both
// before it had events.
impl std::panic::UnwindSafe for Events {}
impl std::panic::RefUnwindSafe for Events {}

impl fmt::Debug for Events {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("Events");
        debug.field("types", &self.types.0);
        debug.field("limit", &self.limit).finish_non_exhaustive()
    }
}

impl Events {
    /// The events `types`, whose subscriptions `store` keeps.
    ///
    /// Webhooks are sent to receivers with a certificate this machine trusts, so a
    /// container needs the certificate authorities (`ca-certificates`).
    #[must_use]
    pub fn new(types: EventTypes, store: impl Store) -> Self {
        Self {
            types: Arc::new(types),
            store: Arc::new(store),
            limit: 100,
            post: Post::new(Reach::Public),
            lanes: Arc::default(),
            quota: Arc::default(),
            waits: WAITS,
        }
    }

    /// Lets each principal have so many subscriptions at once, and not 100.
    #[must_use]
    pub fn limit(mut self, subscriptions: usize) -> Self {
        self.limit = subscriptions;
        self
    }

    /// Lets webhooks go to this machine as well (`127.0.0.1` and `::1`, there without TLS
    /// too), for the tests of an app.
    ///
    /// **Only a build with debug assertions has this method.** What calls it does not
    /// compile with `--release`, so no server can be shipped with it by mistake.
    #[cfg(any(test, debug_assertions))]
    #[must_use]
    pub fn allow_loopback(mut self) -> Self {
        self.post.reach = Reach::Loopback;
        self
    }

    /// Tells those of `principals` that subscribed to `E`, with arguments that
    /// [match](Event::matches), of `occurrence`.
    ///
    /// Name everyone it concerns **and who may know of it now**: a subscription says what a
    /// client wants to hear, not what it may.
    ///
    /// # After the commit
    ///
    /// Call it when the transaction that made it happen is **committed**. Before, a client
    /// may be told of what is rolled back, or look for it with a tool and not find it.
    ///
    /// It returns at once, and the rest is done by a task of the Tokio runtime. What fails
    /// is written to the log. What still waits for another attempt is lost when the server
    /// stops, see [what may be lost](self#what-may-be-lost).
    ///
    /// # Panics
    ///
    /// Outside of a Tokio runtime.
    pub fn emit<E: Event>(
        &self,
        principals: impl IntoIterator<Item = impl ToString>,
        occurrence: Occurrence<E>,
    ) {
        let principals = principals
            .into_iter()
            .map(|principal| principal.to_string());
        let principals: BTreeSet<String> = principals.collect();
        if !principals.is_empty() {
            tokio::spawn(self.clone().announce(principals, occurrence));
        }
    }

    /// Ends all subscriptions of `principal` and tells its receivers so: for one that lost
    /// its access, or whose key was replaced.
    ///
    /// # Errors
    ///
    /// When the store fails. Some subscriptions may be left then.
    ///
    /// # Panics
    ///
    /// Outside of a Tokio runtime.
    pub async fn revoke(&self, principal: &str) -> Result<(), StoreError> {
        let _turn = self.lanes.turn(principal).await;
        for subscription in self.store.of(principal).await? {
            let removed = self.store.remove(principal, &subscription.id).await?;
            if removed && subscription.is_live(Utc::now()) {
                self.say_goodbye(subscription);
            }
        }
        Ok(())
    }
}

/// Tells whoever runs the app what no client is told.
fn tell(message: &str) {
    #[cfg(feature = "tracing")]
    tracing::warn!(target: "vespera::mcp_events", "{message}");
    #[cfg(not(feature = "tracing"))]
    crate::warn(message);
}

#[cfg(test)]
mod tests;
