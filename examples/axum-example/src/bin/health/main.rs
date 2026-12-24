//! A second app of the package. Its route files and models are modules of this binary,
//! not of the library: `dir` names their folder below `src/` all the same.

// Route handlers are `pub async fn` by contract, even when they never await.
#![allow(clippy::unused_async)]

mod models;
mod routes;

use vespera::Serve;

fn create_app() -> vespera::axum::Router {
    vespera::vespera!(
        dir = "bin/health/routes",
        title = "Health",
        version = "1.0.0",
        spec_url = "/openapi.json"
    )
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    create_app().serve("0.0.0.0:3001").await
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    async fn get(uri: &str) -> Value {
        let server = testkit::TestServer::new(super::create_app());
        server.get(uri).await.json()
    }

    #[tokio::test]
    async fn the_routes_of_the_binary_are_served() {
        assert_eq!(get("/health").await, json!({ "waiting": 0 }));
        assert_eq!(get("/health/worker").await, json!({ "busy": false }));
    }

    /// The two models have one Rust name: what a handler imports tells which it means.
    #[tokio::test]
    async fn the_routes_of_the_binary_are_documented() {
        let document = get("/openapi.json").await;
        for (path, schema) in [("/health", "Queue"), ("/health/worker", "Worker")] {
            let content = &document["paths"][path]["get"]["responses"]["200"]["content"];
            assert_eq!(
                content["application/json"]["schema"],
                json!({ "$ref": format!("#/components/schemas/{schema}") }),
            );
        }
    }
}
