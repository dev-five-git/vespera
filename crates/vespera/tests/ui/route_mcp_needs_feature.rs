//! Compile-fail: without the `mcp` feature there is no endpoint to serve the
//! route as a tool, so the flag is rejected instead of being ignored.

#[vespera::route(get, mcp)]
pub async fn list() {}

fn main() {}
