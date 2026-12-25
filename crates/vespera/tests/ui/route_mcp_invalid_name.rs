//! Compile-fail: a tool name no MCP client accepts is rejected on the name.

#[vespera::route(get, mcp = "list users")]
pub async fn list() {}

#[vespera::route(get, mcp, mcp = "again")]
pub async fn twice() {}

fn main() {}
