//! What the MCP server tells its clients by itself: that a user was created.
//!
//! `create_app` merges [`subscriber`] into the router and gives the [`Events`] to
//! `vespera::mcp`; `routes/users.rs` emits. Try it against the running example (a debug
//! build sends webhooks to this machine too):
//!
//! ```text
//! POST /mcp, Authorization: Bearer demo-token
//! { "jsonrpc": "2.0", "id": 1, "method": "events/subscribe", "params": {
//!     "name": "user.created", "arguments": { "nameStartsWith": "A" },
//!     "delivery": { "mode": "webhook", "url": "http://127.0.0.1:4000/", "secret": "whsec_.." } } }
//! ```

use serde::{Deserialize, Serialize};
use vespera::{
    Schema,
    axum::http::HeaderMap,
    mcp_events::{Event, Events, MemoryStore, Principal},
};

use crate::routes::secured::{AuthError, current_user};

/// Somebody created a user. `get_user` has the rest.
#[derive(Serialize, Schema)]
#[serde(rename_all = "camelCase")]
pub struct UserCreated {
    /// What `get_user` takes.
    pub user_id: u32,
    pub name: String,
}

#[derive(Deserialize, Schema)]
#[serde(rename_all = "camelCase")]
pub struct UserFilter {
    /// Only the users whose name begins with this.
    pub name_starts_with: Option<String>,
}

impl Event for UserCreated {
    const NAME: &'static str = "user.created";
    type Arguments = UserFilter;

    fn matches(&self, filter: &UserFilter) -> bool {
        let start = filter.name_starts_with.as_deref().unwrap_or_default();
        self.name.starts_with(start)
    }
}

/// The user of the demo token, the only one there is to tell.
pub const DEMO_USER: u32 = 1;

/// Who a client is: whoever its token is for, as in `routes/secured.rs`. Without one the
/// `401` is the answer to the client, which can then sign in.
pub async fn subscriber(headers: HeaderMap) -> Result<Principal, AuthError> {
    Ok(Principal::new(current_user(headers).await?.id))
}

/// The list of the events, and where the subscriptions are: a server that restarts, or
/// one of several, needs a `Store` over its database instead.
pub fn events() -> Events {
    let events = Events::new(
        vespera::mcp_events![UserCreated(UserFilter)],
        MemoryStore::default(),
    );
    // To try it on one machine. A release build has no such method.
    #[cfg(debug_assertions)]
    let events = events.allow_loopback();
    events
}
