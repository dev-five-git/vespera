//! A handler that takes axum's `WebSocketUpgrade`: the connection of the request
//! becomes a WebSocket.
//!
//! OpenAPI has no notion of what the two sides say to each other from then on. The
//! route is documented as the `GET` it is, answered with `101 Switching Protocols`.

use std::collections::{BTreeMap, HashMap, HashSet};

use syn::{FnArg, PatType, Signature, Type, ext::IdentExt};
use vespera_core::route::{HttpMethod, Response};

use super::{
    extractors::{extractor_inner_type, request_extractor},
    response::Shadows,
};
use crate::schema_macro::type_utils::last_path_segment;

/// The status of the response that makes the connection a WebSocket.
pub(super) const SWITCHING_PROTOCOLS: &str = "101";

/// The requests a handler with a `WebSocketUpgrade` argument is called for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Upgrade {
    /// WebSocket handshakes alone: axum refuses every other request.
    Always,
    /// Any request: behind a `Result` the handler answers the others itself.
    Maybe,
}

impl Upgrade {
    /// The `WebSocketUpgrade` argument of `sig` and its type. A type of this crate
    /// with that name is not axum's.
    pub(super) fn of<'a>(sig: &'a Signature, shadows: Shadows<'_>) -> Option<(Self, &'a Type)> {
        sig.inputs.iter().find_map(|input| {
            let FnArg::Typed(PatType { ty, .. }) = input else {
                return None;
            };
            let extractor = request_extractor(ty);
            if !is_websocket_upgrade(extractor) || shadows.names_user_type(extractor) {
                return None;
            }
            let answered = extractor_inner_type(ty, "WithRejection").unwrap_or(ty);
            let upgrade = if is_websocket_upgrade(answered) {
                Self::Always
            } else {
                Self::Maybe
            };
            Some((upgrade, extractor))
        })
    }

    /// Puts the `101` in the place of the success response, or beside it.
    pub(super) fn document(self, responses: &mut BTreeMap<String, Response>) {
        if self == Self::Always {
            responses.remove("200");
        }
        let response = Response {
            description: "Switching Protocols: the connection is a WebSocket from now on"
                .to_owned(),
            ..Default::default()
        };
        responses.insert(SWITCHING_PROTOCOLS.to_owned(), response);
    }
}

/// Whether the last segment of `ty` is `WebSocketUpgrade` (`WebSocketUpgrade<F>` too).
fn is_websocket_upgrade(ty: &Type) -> bool {
    last_path_segment(ty).is_some_and(|segment| segment.ident.unraw() == "WebSocketUpgrade")
}

/// Refuses a WebSocket route that no client can open: the handshake is a `GET`
/// request, and `WebSocketUpgrade` answers any other with `405`.
pub fn check_websocket_method(
    sig: &Signature,
    method: HttpMethod,
    known_schemas: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
) -> syn::Result<()> {
    let shadows = Shadows {
        known_schemas,
        struct_definitions,
    };
    match Upgrade::of(sig, shadows) {
        Some((Upgrade::Always, ty)) if method != HttpMethod::Get => Err(syn::Error::new_spanned(
            ty,
            format!(
                "a WebSocket is opened with a `GET` request and `WebSocketUpgrade` refuses \
                 every other one, so no client can use this `{method}` route: make it a \
                 `#[route(get)]`"
            ),
        )),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests;
