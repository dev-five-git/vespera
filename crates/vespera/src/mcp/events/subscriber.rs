//! Who subscribes: a handler of the app says it, behind all its layers.

use std::{
    future::ready,
    sync::{Arc, OnceLock},
};

use axum::{
    Router,
    extract::{FromRequestParts, Request},
    handler::Handler,
    http::{StatusCode, request::Parts},
    middleware::{Next, from_fn},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Map, Value};

/// Where the handler is mounted, for the endpoint alone.
pub const PATH: &str = "/__vespera/mcp/subscriber";

/// Who a subscription belongs to: whatever the app knows a signed-in client by, and
/// names it with in [`Events::emit`](super::Events::emit).
///
/// It has to stay the same for one client and never become another one's, so an id rather
/// than an e-mail address or a token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Principal(String);

impl Principal {
    #[allow(clippy::needless_pass_by_value)] // an id reads better without its `&`
    pub fn new(id: impl ToString) -> Self {
        Self(id.to_string())
    }

    pub(super) fn into_id(self) -> String {
        self.0
    }
}

impl IntoResponse for Principal {
    fn into_response(self) -> Response {
        let mut response = StatusCode::NO_CONTENT.into_response();
        response.extensions_mut().insert(self);
        response
    }
}

/// What a client asks for, as an extractor of the handler of [`subscriber`]: for an app in
/// which not everyone may subscribe to everything.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Subscribing {
    /// The [`Event::NAME`](super::Event::NAME).
    pub event: String,
    /// The [`Event::Arguments`](super::Event::Arguments), as the client wrote them.
    pub arguments: Map<String, Value>,
    /// Whether the client ends this subscription. Refuse that to nobody who is signed in.
    pub ends: bool,
}

impl<S: Sync> FromRequestParts<S> for Subscribing {
    type Rejection = StatusCode;

    fn from_request_parts(
        parts: &mut Parts,
        _: &S,
    ) -> impl Future<Output = Result<Self, StatusCode>> + Send {
        let asked = parts.extensions.get::<Asked>();
        let asked = asked.map(|asked| asked.subscribing.clone());
        ready(asked.ok_or(StatusCode::NOT_FOUND))
    }
}

/// The question of the endpoint, and the place for its answer: `None` when the handler
/// was reached and named nobody.
#[derive(Clone)]
pub struct Asked {
    pub subscribing: Subscribing,
    pub answer: Arc<OnceLock<Option<Principal>>>,
}

/// The route that tells vespera who subscribes. Merge it into the app **before** its
/// layers, so that they sign the client in as for any other request:
///
/// ```ignore
/// async fn who(Extension(user): Extension<User>) -> Principal {
///     Principal::new(user.id)
/// }
///
/// let app = vespera!(title = "My API")
///     .merge(mcp_events::subscriber(who))
///     .layer(sign_in)
///     .with_state(state);
/// ```
///
/// `handler` is called for each `events/subscribe` and `events/unsubscribe`, as a
/// `GET /__vespera/mcp/subscriber` with the headers of the MCP request. It is a handler
/// like any other: it takes extractors ([`Subscribing`] among them) and returns a
/// [`Principal`], or a `Result` with one. A `401`, or a `403` with `WWW-Authenticate`,
/// whoever answers it, is the answer to the MCP request itself, so that the client can
/// sign in. Any other `4xx` tells it that it may not subscribe.
///
/// A layer with a list of the paths it lets through needs this one on it. Nobody but the
/// endpoint gets anything there: another request is answered `404`.
pub fn subscriber<H, T, S>(handler: H) -> Router<S>
where
    H: Handler<T, S>,
    T: 'static,
    S: Clone + Send + Sync + 'static,
{
    Router::new().route(PATH, get(handler).layer(from_fn(witness)))
}

/// Takes the principal from the response of the handler, before a layer of the app makes
/// another one of it.
async fn witness(request: Request, next: Next) -> Response {
    let Some(asked) = request.extensions().get::<Asked>().cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut response = next.run(request).await;
    let principal = response.extensions_mut().remove::<Principal>();
    let _ = asked
        .answer
        .set(principal.filter(|principal| !principal.0.is_empty()));
    response
}
