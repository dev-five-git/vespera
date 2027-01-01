use axum_example::create_app;
use vespera::Serve;

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let port = std::env::var("PORT").unwrap_or_else(|_| "3000".to_string());
    println!("🚀 Server running on http://localhost:{port}");

    // `serve_with_graceful_shutdown` stops accepting connections on Ctrl-C and
    // returns once in-flight requests finish (plain `.serve(addr)` runs forever).
    create_app()
        .await
        .serve_with_graceful_shutdown(format!("0.0.0.0:{port}"), async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
}
