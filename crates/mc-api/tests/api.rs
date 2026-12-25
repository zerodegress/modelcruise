use axum::body;
use axum::http;
use serde_json::Value;
use tower::ServiceExt;

async fn get(uri: &str) -> (http::StatusCode, http::HeaderMap, Vec<u8>) {
    let response = mc_api::router()
        .oneshot(
            http::Request::builder()
                .uri(uri)
                .body(body::Body::empty())
                .expect("build request"),
        )
        .await
        .expect("run router");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    (status, headers, bytes.to_vec())
}

fn content_type(headers: &http::HeaderMap) -> Option<&str> {
    headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
}

fn parse_json(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).expect("parse json body")
}

#[tokio::test]
async fn healthz_returns_ok_json() {
    let (status, headers, bytes) = get("/healthz").await;
    assert_eq!(status, http::StatusCode::OK);
    assert_eq!(content_type(&headers), Some("application/json"));
    let body = parse_json(&bytes);
    assert_eq!(body, serde_json::json!({ "status": "ok" }));
}

#[tokio::test]
async fn status_returns_service_metadata() {
    let (status, headers, bytes) = get("/api/v1/status").await;
    assert_eq!(status, http::StatusCode::OK);
    assert_eq!(content_type(&headers), Some("application/json"));
    let body = parse_json(&bytes);
    assert_eq!(
        body,
        serde_json::json!({
            "service": "modelcruise",
            "version": env!("CARGO_PKG_VERSION"),
            "api_version": 1,
        })
    );
}

#[tokio::test]
async fn unknown_paths_return_not_found() {
    let (status, _, _) = get("/unknown").await;
    assert_eq!(status, http::StatusCode::NOT_FOUND);
    let (status, _, _) = get("/api/v1/unknown").await;
    assert_eq!(status, http::StatusCode::NOT_FOUND);
}
