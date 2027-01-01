//! MCP events: what happens in an app, sent to the clients that asked for it.

// Until the endpoint sends events, only the tests call what is below.
#![allow(dead_code)]

mod address;
mod lanes;
mod post;
mod sign;

/// Tells whoever runs the app what no client is told.
fn tell(message: &str) {
    #[cfg(feature = "tracing")]
    tracing::warn!(target: "vespera::mcp_events", "{message}");
    #[cfg(not(feature = "tracing"))]
    crate::warn(message);
}
