use axum::routing::get;

pub fn router() -> axum::Router {
    axum::Router::new()
        .route("/healthz", get(healthz))
        .route("/api/v1/status", get(status))
}

async fn healthz() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({ "status": "ok" }))
}

async fn status() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({
        "service": "modelcruise",
        "version": env!("CARGO_PKG_VERSION"),
        "api_version": 1,
    }))
}

pub async fn serve(listener: tokio::net::TcpListener) -> std::io::Result<()> {
    axum::serve(listener, router()).await
}
