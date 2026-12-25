use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use futures_util::stream;
use mc_app::{
    AppError, DefinitionMode, InstalledPackage, ModelSummary, Service, SourceEntry, SourceSummary,
    is_valid_identifier,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

#[derive(Clone)]
struct AppState {
    service: Arc<Service>,
}

pub fn router(service: Arc<Service>) -> Router {
    let state = AppState { service };
    Router::new()
        .route("/healthz", get(healthz))
        .route("/api/v1/status", get(status))
        .route("/api/v1/sources", get(list_sources).post(create_source))
        .route("/api/v1/sources/{id}", delete(remove_source))
        .route("/api/v1/sources/{id}/update", post(update_source))
        .route("/api/v1/engines", get(list_engines))
        .route("/api/v1/engines/{name}", get(engine_detail))
        .route("/api/v1/engines/{name}/install", post(install_engine))
        .route("/api/v1/models", get(list_models).post(create_model))
        .route("/api/v1/models/pull", post(pull_model))
        .route(
            "/api/v1/models/{name}",
            get(show_model).delete(delete_model),
        )
        .fallback(not_found)
        .with_state(state)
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

pub async fn serve(
    listener: tokio::net::TcpListener,
    service: Arc<Service>,
) -> std::io::Result<()> {
    axum::serve(listener, router(service)).await
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct ApiError(AppError);

impl From<AppError> for ApiError {
    fn from(error: AppError) -> Self {
        Self(error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match &self.0 {
            AppError::Invalid(_) => StatusCode::BAD_REQUEST,
            AppError::NotFound(_) => StatusCode::NOT_FOUND,
            AppError::Conflict(_) => StatusCode::CONFLICT,
            AppError::Upstream(_) => StatusCode::BAD_GATEWAY,
            AppError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let body = serde_json::json!({ "error": self.0.to_string() });
        let bytes = serde_json::to_vec(&body)
            .unwrap_or_else(|_| b"{\"error\":\"internal error\"}".to_vec());
        let mut response = Response::new(Body::from(bytes));
        *response.status_mut() = status;
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        response
    }
}

fn json_response<T: Serialize>(status: StatusCode, body: &T) -> Result<Response, ApiError> {
    let bytes = serde_json::to_vec(body)
        .map_err(|error| ApiError(AppError::Internal(error.to_string())))?;
    let mut response = Response::new(Body::from(bytes));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    Ok(response)
}

fn parse_json_body<T: DeserializeOwned>(body: &[u8]) -> Result<T, ApiError> {
    serde_json::from_slice(body)
        .map_err(|error| ApiError(AppError::Invalid(format!("invalid request body: {error}"))))
}

fn parse_optional_json_body<T: DeserializeOwned + Default>(body: &[u8]) -> Result<T, ApiError> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(T::default());
    }
    parse_json_body(body)
}

fn path_param(path: Result<Path<String>, PathRejection>) -> Result<String, ApiError> {
    match path {
        Ok(Path(value)) => Ok(value),
        Err(_) => Err(ApiError(AppError::NotFound(
            "invalid path parameter".to_string(),
        ))),
    }
}

fn identifier_param(
    path: Result<Path<String>, PathRejection>,
    kind: &str,
) -> Result<String, ApiError> {
    let value = path_param(path)?;
    if is_valid_identifier(&value) {
        Ok(value)
    } else {
        Err(ApiError(AppError::NotFound(format!("{kind} not found"))))
    }
}

async fn not_found() -> ApiError {
    ApiError(AppError::NotFound("not found".to_string()))
}

#[derive(Debug, Serialize)]
struct SourcesResponse {
    sources: Vec<SourceSummary>,
}

#[derive(Debug, Serialize)]
struct SourceResponse {
    source: SourceSummary,
}

#[derive(Debug, Serialize)]
struct RemovedResponse {
    removed: String,
}

#[derive(Debug, Serialize)]
struct EnginesResponse {
    engines: Vec<InstalledPackage>,
}

#[derive(Debug, Serialize)]
struct ModelsResponse {
    models: Vec<ModelSummary>,
}

#[derive(Debug, Serialize)]
struct NameResponse {
    name: String,
}

async fn list_sources(State(state): State<AppState>) -> Result<Response, ApiError> {
    let sources = state.service.list_sources().await?;
    json_response(StatusCode::OK, &SourcesResponse { sources })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceBody {
    id: String,
    git: String,
    #[serde(default, rename = "ref")]
    r#ref: Option<String>,
    #[serde(default)]
    root: Option<String>,
}

async fn create_source(State(state): State<AppState>, body: Bytes) -> Result<Response, ApiError> {
    let parsed: SourceBody = parse_json_body(&body)?;
    let entry = SourceEntry {
        id: parsed.id,
        git: parsed.git,
        r#ref: parsed.r#ref,
        root: parsed.root,
    };
    let source = state.service.add_source(entry).await?;
    json_response(StatusCode::CREATED, &SourceResponse { source })
}

async fn update_source(
    State(state): State<AppState>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, ApiError> {
    let id = identifier_param(path, "source")?;
    let source = state.service.update_source(&id).await?;
    json_response(StatusCode::OK, &SourceResponse { source })
}

async fn remove_source(
    State(state): State<AppState>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, ApiError> {
    let id = identifier_param(path, "source")?;
    let removed = state.service.remove_source(&id).await?;
    json_response(
        StatusCode::OK,
        &RemovedResponse {
            removed: removed.id,
        },
    )
}

async fn list_engines(State(state): State<AppState>) -> Result<Response, ApiError> {
    let engines = state.service.list_installed_engines()?;
    json_response(StatusCode::OK, &EnginesResponse { engines })
}

async fn engine_detail(
    State(state): State<AppState>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, ApiError> {
    let name = identifier_param(path, "engine")?;
    let detail = state.service.engine_detail(&name).await?;
    json_response(StatusCode::OK, &detail)
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallBody {
    #[serde(default)]
    variant: Option<String>,
    #[serde(default)]
    version: Option<String>,
}

async fn install_engine(
    State(state): State<AppState>,
    path: Result<Path<String>, PathRejection>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let name = identifier_param(path, "engine")?;
    let parsed: InstallBody = parse_optional_json_body(&body)?;
    let response = state
        .service
        .install_engine(&name, parsed.variant, parsed.version)
        .await?;
    json_response(StatusCode::OK, &response)
}

async fn list_models(State(state): State<AppState>) -> Result<Response, ApiError> {
    let models = state.service.list_models()?;
    json_response(StatusCode::OK, &ModelsResponse { models })
}

async fn show_model(
    State(state): State<AppState>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, ApiError> {
    let name = identifier_param(path, "model")?;
    let detail = state.service.show_model(&name).await?;
    json_response(StatusCode::OK, &detail)
}

async fn create_model(State(state): State<AppState>, body: Bytes) -> Result<Response, ApiError> {
    let text = std::str::from_utf8(&body).map_err(|_| {
        ApiError(AppError::Invalid(
            "model definition must be UTF-8".to_string(),
        ))
    })?;
    let name = state.service.create_model(text)?;
    json_response(StatusCode::OK, &NameResponse { name })
}

async fn delete_model(
    State(state): State<AppState>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, ApiError> {
    let name = identifier_param(path, "model")?;
    let removed = state.service.delete_model(&name)?;
    json_response(StatusCode::OK, &RemovedResponse { removed })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PullBody {
    name: String,
    #[serde(default)]
    definition: DefinitionMode,
}

async fn pull_model(
    State(state): State<AppState>,
    query: Result<Query<HashMap<String, String>>, QueryRejection>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let Query(query) =
        query.map_err(|_| ApiError(AppError::Invalid("invalid query string".to_string())))?;
    let dry_run = match query.get("dry_run").map(String::as_str) {
        None => false,
        Some("true") => true,
        Some("false") => false,
        Some(other) => {
            return Err(ApiError(AppError::Invalid(format!(
                "invalid dry_run value `{other}`"
            ))));
        }
    };
    let parsed: PullBody = parse_json_body(&body)?;
    if dry_run {
        let plan = state
            .service
            .pull_dry_run(&parsed.name, parsed.definition)
            .await?;
        return json_response(StatusCode::OK, &plan);
    }
    let receiver = state
        .service
        .pull_stream(&parsed.name, parsed.definition)
        .await?;
    let body_stream = stream::unfold(receiver, |mut receiver| async move {
        let line = receiver.recv().await?;
        let mut bytes = line.into_bytes();
        bytes.push(b'\n');
        Some((Ok::<_, std::io::Error>(Bytes::from(bytes)), receiver))
    });
    let mut response = Response::new(Body::from_stream(body_stream));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-ndjson"),
    );
    Ok(response)
}
