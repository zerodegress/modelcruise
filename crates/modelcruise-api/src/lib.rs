use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use futures_util::{StreamExt, stream};
use modelcruise_app::{
    AppError, DefinitionMode, InferenceResponse, InstalledPackage, Job, ModelSummary, OpenAiModel,
    ProcessSummary, Service, SourceEntry, SourceSummary, Task, is_valid_identifier,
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
        .route("/api/v1/drivers", get(list_drivers))
        .route("/api/v1/drivers/{name}", get(driver_detail))
        .route("/api/v1/drivers/{name}/install", post(install_driver))
        .route("/api/v1/packages", get(list_packages))
        .route(
            "/api/v1/packages/{kind}/{name}/{version}",
            delete(remove_package),
        )
        .route("/api/v1/models", get(list_models).post(create_model))
        .route("/api/v1/models/pull", post(pull_model))
        .route("/api/v1/models/{name}/load", post(load_model))
        .route("/api/v1/models/{name}/unload", post(unload_model))
        .route("/api/v1/ps", get(ps))
        .route("/api/v1/prune", post(prune))
        .route("/v1/models", get(list_openai_models))
        .route("/v1/models/{model}", get(show_openai_model))
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/embeddings", post(embeddings))
        .route("/v1/rerank", post(rerank))
        .route(
            "/v1/audio/speech",
            post(speech).layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/v1/audio/transcriptions",
            post(transcriptions).layer(DefaultBodyLimit::disable()),
        )
        .route("/v1/decisions", post(decisions))
        .route("/v1/systemone", post(decisions))
        .route("/v1/images/generations", post(image_generations))
        .route(
            "/v1/comfyui/images/generations",
            post(comfyui_image_generations),
        )
        .route(
            "/v1/comfyui/videos/generations",
            post(comfyui_video_generations),
        )
        .route(
            "/v1/sdcpp/images/generations",
            post(sdcpp_image_generations),
        )
        .route(
            "/v1/sdcpp/videos/generations",
            post(sdcpp_video_generations),
        )
        .route("/v1/jobs", get(list_jobs))
        .route("/v1/jobs/{id}", get(show_job))
        .route("/v1/jobs/{id}/events", get(job_events))
        .route("/v1/jobs/{id}/cancel", post(cancel_job))
        .route("/v1/jobs/{id}/files/{index}", get(job_file))
        .route(
            "/api/v1/models/{name}",
            get(show_model).delete(delete_model),
        )
        .fallback(not_found)
        .layer(middleware::from_fn(host_origin_guard))
        .with_state(state)
}

async fn host_origin_guard(request: Request, next: middleware::Next) -> Response {
    let headers = request.headers();
    let mut hosts = headers.get_all(header::HOST).iter();
    let host = match (hosts.next(), hosts.next()) {
        (Some(value), None) => value,
        _ => return forbidden_response("forbidden host"),
    };
    if !host.to_str().ok().map(is_allowed_host).unwrap_or(false) {
        return forbidden_response("forbidden host");
    }
    if let Some(origin) = headers.get(header::ORIGIN)
        && !origin.to_str().ok().map(is_allowed_origin).unwrap_or(false)
    {
        return forbidden_response("forbidden origin");
    }
    let cross_site = headers
        .get("sec-fetch-site")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim().eq_ignore_ascii_case("cross-site"))
        .unwrap_or(false);
    if cross_site {
        return forbidden_response("forbidden origin");
    }
    next.run(request).await
}

fn forbidden_response(error: &'static str) -> Response {
    let body = serde_json::json!({ "error": error });
    let bytes = serde_json::to_vec(&body).unwrap_or_else(|_| b"{\"error\":\"forbidden\"}".to_vec());
    let mut response = Response::new(Body::from(bytes));
    *response.status_mut() = StatusCode::FORBIDDEN;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}

fn is_allowed_host(raw: &str) -> bool {
    let host = raw.trim();
    if host.is_empty() {
        return false;
    }
    if let Some(rest) = host.strip_prefix('[') {
        let Some((address, suffix)) = rest.split_once(']') else {
            return false;
        };
        let Ok(address) = address.parse::<Ipv6Addr>() else {
            return false;
        };
        if !address.is_loopback() {
            return false;
        }
        return suffix.is_empty() || suffix.strip_prefix(':').is_some_and(is_valid_port);
    }
    let name = match host.split_once(':') {
        Some((name, port)) => {
            if !is_valid_port(port) {
                return false;
            }
            name
        }
        None => host,
    };
    if name.eq_ignore_ascii_case("localhost") {
        return true;
    }
    name.parse::<Ipv4Addr>()
        .map(|address| address.is_loopback())
        .unwrap_or(false)
}

fn is_valid_port(port: &str) -> bool {
    !port.is_empty()
        && port.bytes().all(|byte| byte.is_ascii_digit())
        && port.parse::<u16>().is_ok()
}

fn is_allowed_origin(raw: &str) -> bool {
    if raw.chars().any(char::is_whitespace) {
        return false;
    }
    let Some(rest) = raw.strip_prefix("http://") else {
        return false;
    };
    if rest.is_empty()
        || rest
            .chars()
            .any(|character| matches!(character, '/' | '?' | '#' | '@'))
    {
        return false;
    }
    is_allowed_host(rest)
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
    let result = axum::serve(listener, router(service.clone()))
        .with_graceful_shutdown(shutdown_signal())
        .await;
    service.shutdown().await;
    result
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                let _ = signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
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
            AppError::Busy(_) => StatusCode::TOO_MANY_REQUESTS,
            AppError::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            AppError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let message = match &self.0 {
            AppError::Internal(detail) => {
                tracing::error!(error = %detail, "internal API error");
                "internal server error".to_string()
            }
            other => other.to_string(),
        };
        let body = serde_json::json!({ "error": message });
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
struct DriversResponse {
    drivers: Vec<InstalledPackage>,
}

#[derive(Debug, Serialize)]
struct PackagesResponse {
    packages: Vec<InstalledPackage>,
}

#[derive(Debug, Serialize)]
struct ModelsResponse {
    models: Vec<ModelSummary>,
}

#[derive(Debug, Serialize)]
struct OpenAiModelsResponse {
    object: &'static str,
    data: Vec<OpenAiModel>,
}

#[derive(Debug, Serialize)]
struct NameResponse {
    name: String,
}

#[derive(Debug, Serialize)]
struct PsResponse {
    models: Vec<ProcessSummary>,
}

#[derive(Debug, Serialize)]
struct UnloadedResponse {
    unloaded: String,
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

async fn list_drivers(State(state): State<AppState>) -> Result<Response, ApiError> {
    let drivers = state.service.list_installed_drivers()?;
    json_response(StatusCode::OK, &DriversResponse { drivers })
}

async fn driver_detail(
    State(state): State<AppState>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, ApiError> {
    let name = identifier_param(path, "driver")?;
    let detail = state.service.driver_detail(&name).await?;
    json_response(StatusCode::OK, &detail)
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallDriverBody {
    #[serde(default)]
    version: Option<String>,
}

async fn install_driver(
    State(state): State<AppState>,
    path: Result<Path<String>, PathRejection>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let name = identifier_param(path, "driver")?;
    let parsed: InstallDriverBody = parse_optional_json_body(&body)?;
    let response = state.service.install_driver(&name, parsed.version).await?;
    json_response(StatusCode::OK, &response)
}

async fn list_packages(State(state): State<AppState>) -> Result<Response, ApiError> {
    let packages = state.service.list_packages()?;
    json_response(StatusCode::OK, &PackagesResponse { packages })
}

async fn remove_package(
    State(state): State<AppState>,
    path: Result<Path<(String, String, String)>, PathRejection>,
) -> Result<Response, ApiError> {
    let Path((kind, name, version)) =
        path.map_err(|_| ApiError(AppError::NotFound("invalid path parameter".to_string())))?;
    state.service.remove_package(&kind, &name, &version).await?;
    json_response(
        StatusCode::OK,
        &RemovedResponse {
            removed: format!("{kind}/{name}/{version}"),
        },
    )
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

async fn load_model(
    State(state): State<AppState>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, ApiError> {
    let name = identifier_param(path, "model")?;
    let loaded = state.service.load_model(&name).await?;
    json_response(StatusCode::OK, &loaded)
}

async fn unload_model(
    State(state): State<AppState>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, ApiError> {
    let name = identifier_param(path, "model")?;
    state.service.unload_model(&name).await?;
    json_response(StatusCode::OK, &UnloadedResponse { unloaded: name })
}

async fn ps(State(state): State<AppState>) -> Result<Response, ApiError> {
    let models = state.service.ps().await;
    json_response(StatusCode::OK, &PsResponse { models })
}

async fn list_openai_models(State(state): State<AppState>) -> Result<Response, ApiError> {
    let data = state.service.list_openai_models()?;
    json_response(
        StatusCode::OK,
        &OpenAiModelsResponse {
            object: "list",
            data,
        },
    )
}

async fn show_openai_model(
    State(state): State<AppState>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, ApiError> {
    let name = identifier_param(path, "model")?;
    let model = state.service.show_openai_model(&name)?;
    json_response(StatusCode::OK, &model)
}

async fn chat_completions(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (model, parsed) = parse_inference_body(&body)?;
    let inference = state.service.chat(&model, parsed).await?;
    inference_response(inference)
}

async fn embeddings(State(state): State<AppState>, body: Bytes) -> Result<Response, ApiError> {
    let (model, parsed) = parse_inference_body(&body)?;
    let inference = state.service.embed(&model, parsed).await?;
    inference_response(inference)
}

async fn rerank(State(state): State<AppState>, body: Bytes) -> Result<Response, ApiError> {
    let (model, parsed) = parse_inference_body(&body)?;
    let inference = state.service.rerank(&model, parsed).await?;
    inference_response(inference)
}

async fn speech(State(state): State<AppState>, body: Bytes) -> Result<Response, ApiError> {
    let (model, parsed) = parse_inference_body(&body)?;
    let inference = state.service.tts(&model, parsed).await?;
    inference_response(inference)
}

async fn transcriptions(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| {
            ApiError(AppError::Invalid(
                "request content type must be multipart/form-data".to_string(),
            ))
        })?;
    let model = parse_multipart_model(content_type, &body)?;
    let inference = state.service.asr(&model, content_type, &body).await?;
    inference_response(inference)
}

async fn decisions(State(state): State<AppState>, body: Bytes) -> Result<Response, ApiError> {
    let (model, parsed) = parse_inference_body(&body)?;
    let inference = state.service.decide(&model, parsed).await?;
    inference_response(inference)
}

#[derive(Debug, Serialize)]
struct JobsResponse {
    jobs: Vec<Job>,
}

#[derive(Debug, Serialize)]
struct PruneResponse {
    removed: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PruneBody {
    #[serde(default)]
    older_than_secs: Option<u64>,
}

fn accepted_job(job: &Job) -> Result<Response, ApiError> {
    let mut response = json_response(StatusCode::ACCEPTED, job)?;
    let location = HeaderValue::from_str(&format!("/v1/jobs/{}", job.id))
        .map_err(|error| ApiError(AppError::Internal(error.to_string())))?;
    response.headers_mut().insert(header::LOCATION, location);
    Ok(response)
}

async fn image_generations(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (model, parsed) = parse_inference_body(&body)?;
    let inference = state.service.image(&model, parsed).await?;
    inference_response(inference)
}

async fn comfyui_image_generations(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (model, parsed) = parse_inference_body(&body)?;
    let job = state
        .service
        .submit_comfyui_generation(&model, Task::ImageGeneration, parsed)
        .await?;
    accepted_job(&job)
}

async fn comfyui_video_generations(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (model, parsed) = parse_inference_body(&body)?;
    let job = state
        .service
        .submit_comfyui_generation(&model, Task::VideoGeneration, parsed)
        .await?;
    accepted_job(&job)
}

async fn sdcpp_image_generations(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (model, parsed) = parse_inference_body(&body)?;
    let job = state
        .service
        .submit_sdcpp_generation(&model, Task::ImageGeneration, parsed)
        .await?;
    accepted_job(&job)
}

async fn sdcpp_video_generations(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (model, parsed) = parse_inference_body(&body)?;
    let job = state
        .service
        .submit_sdcpp_generation(&model, Task::VideoGeneration, parsed)
        .await?;
    accepted_job(&job)
}

async fn list_jobs(State(state): State<AppState>) -> Result<Response, ApiError> {
    let jobs = state.service.list_jobs()?;
    json_response(StatusCode::OK, &JobsResponse { jobs })
}

async fn show_job(
    State(state): State<AppState>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, ApiError> {
    let id = identifier_param(path, "job")?;
    let job = state.service.show_job(&id)?;
    json_response(StatusCode::OK, &job)
}

async fn cancel_job(
    State(state): State<AppState>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, ApiError> {
    let id = identifier_param(path, "job")?;
    let job = state.service.cancel_job(&id)?;
    json_response(StatusCode::OK, &job)
}

fn safe_artifact_filename(filename: &str) -> String {
    let sanitized: String = filename
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .take(128)
        .collect();
    if sanitized.is_empty() {
        "artifact".to_string()
    } else {
        sanitized
    }
}

const ALLOWED_ARTIFACT_MEDIA_TYPES: [&str; 13] = [
    "image/png",
    "image/jpeg",
    "image/webp",
    "image/gif",
    "image/bmp",
    "video/mp4",
    "video/webm",
    "video/quicktime",
    "video/x-matroska",
    "video/x-msvideo",
    "audio/mpeg",
    "audio/wav",
    "audio/ogg",
];

fn is_allowed_artifact_content_type(raw: &str) -> bool {
    let media_type = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    ALLOWED_ARTIFACT_MEDIA_TYPES.contains(&media_type.as_str())
}

fn safe_artifact_content_type(raw: &str) -> HeaderValue {
    let media_type = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if ALLOWED_ARTIFACT_MEDIA_TYPES.contains(&media_type.as_str()) {
        HeaderValue::from_str(&media_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"))
    } else {
        HeaderValue::from_static("application/octet-stream")
    }
}

async fn job_file(
    State(state): State<AppState>,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<Response, ApiError> {
    let path = path.map_err(|_| ApiError(AppError::NotFound("file not found".to_string())))?;
    let Path((id, index)) = path;
    if !is_valid_identifier(&id) {
        return Err(ApiError(AppError::NotFound("job not found".to_string())));
    }
    let index = index
        .parse::<u32>()
        .map_err(|_| ApiError(AppError::NotFound("file not found".to_string())))?;
    let download = state.service.job_file(&id, index)?;
    let content_type = safe_artifact_content_type(&download.file.content_type);
    let disposition_type = if is_allowed_artifact_content_type(&download.file.content_type) {
        "inline"
    } else {
        "attachment"
    };
    let disposition = format!(
        "{disposition_type}; filename=\"{}\"",
        safe_artifact_filename(&download.file.filename)
    );
    let mut response = Response::new(Body::from(download.bytes));
    *response.status_mut() = StatusCode::OK;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, content_type);
    if let Ok(value) = HeaderValue::from_str(&disposition) {
        response
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, value);
    }
    response.headers_mut().insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    response.headers_mut().insert(
        "content-security-policy",
        HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    Ok(response)
}

async fn job_events(
    State(state): State<AppState>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, ApiError> {
    let id = identifier_param(path, "job")?;
    let subscription = state.service.job_subscription(&id)?;
    let frames = stream::unfold(subscription, |mut subscription| async move {
        let job = subscription.next().await?;
        let data = serde_json::to_string(&job).ok()?;
        let frame = Bytes::from(format!("data: {data}\n\n"));
        Some((Ok::<_, std::io::Error>(frame), subscription))
    });
    let mut response = Response::new(Body::from_stream(frames));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    Ok(response)
}

async fn prune(State(state): State<AppState>, body: Bytes) -> Result<Response, ApiError> {
    let parsed: PruneBody = parse_optional_json_body(&body)?;
    let removed = state.service.prune_jobs(parsed.older_than_secs)?;
    json_response(StatusCode::OK, &PruneResponse { removed })
}

fn parse_inference_body(body: &[u8]) -> Result<(String, serde_json::Value), ApiError> {
    let parsed: serde_json::Value = serde_json::from_slice(body)
        .map_err(|error| ApiError(AppError::Invalid(format!("invalid request body: {error}"))))?;
    let object = parsed.as_object().ok_or_else(|| {
        ApiError(AppError::Invalid(
            "request body must be a JSON object".to_string(),
        ))
    })?;
    let model = object
        .get("model")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            ApiError(AppError::Invalid(
                "request body must include a non-empty string `model`".to_string(),
            ))
        })?
        .to_string();
    Ok((model, parsed))
}

fn parse_multipart_boundary(content_type: &str) -> Result<String, ApiError> {
    let mut parts = content_type.split(';');
    let media_type = parts.next().unwrap_or("").trim();
    if !media_type.eq_ignore_ascii_case("multipart/form-data") {
        return Err(ApiError(AppError::Invalid(
            "request content type must be multipart/form-data".to_string(),
        )));
    }
    for parameter in parts {
        let Some((name, raw_value)) = parameter.split_once('=') else {
            continue;
        };
        if !name.trim().eq_ignore_ascii_case("boundary") {
            continue;
        }
        let trimmed = raw_value.trim();
        let value = trimmed
            .strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
            .unwrap_or(trimmed);
        if !value.is_empty() {
            return Ok(value.to_string());
        }
    }
    Err(ApiError(AppError::Invalid(
        "multipart request must include a boundary".to_string(),
    )))
}

fn invalid_multipart() -> ApiError {
    ApiError(AppError::Invalid(
        "invalid multipart request body".to_string(),
    ))
}

fn missing_multipart_model() -> ApiError {
    ApiError(AppError::Invalid(
        "multipart request must include a non-empty `model` field".to_string(),
    ))
}

fn find_bytes(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from >= haystack.len() || haystack.len() - from < needle.len() {
        return None;
    }
    let last = haystack.len() - needle.len();
    (from..=last).find(|&index| &haystack[index..index + needle.len()] == needle)
}

fn consume_line_break(body: &[u8], position: usize) -> Option<usize> {
    if body[position..].starts_with(b"\r\n") {
        Some(position + 2)
    } else if body[position..].starts_with(b"\n") {
        Some(position + 1)
    } else {
        None
    }
}

fn unquote_header_value(value: &str) -> String {
    let trimmed = value.trim();
    let Some(inner) = trimmed
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    else {
        return trimmed.to_string();
    };
    let mut result = String::new();
    let mut characters = inner.chars();
    while let Some(character) = characters.next() {
        if character == '\\' {
            if let Some(next) = characters.next() {
                result.push(next);
            }
        } else {
            result.push(character);
        }
    }
    result
}

fn disposition_parameter(value: &str, parameter: &str) -> Option<String> {
    for segment in value.split(';').skip(1) {
        let Some((name, raw_value)) = segment.split_once('=') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case(parameter) {
            return Some(unquote_header_value(raw_value));
        }
    }
    None
}

fn part_field_name(headers: &str) -> Option<String> {
    for line in headers.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("content-disposition") {
            return disposition_parameter(value, "name");
        }
    }
    None
}

fn find_part_headers(body: &[u8], start: usize) -> Option<(usize, usize)> {
    let crlf = find_bytes(body, b"\r\n\r\n", start).map(|index| (index, index + 4));
    let lf = find_bytes(body, b"\n\n", start).map(|index| (index, index + 2));
    match (crlf, lf) {
        (Some(left), Some(right)) => Some(if left.0 <= right.0 { left } else { right }),
        (Some(found), None) | (None, Some(found)) => Some(found),
        (None, None) => None,
    }
}

fn find_next_multipart_boundary(
    body: &[u8],
    start: usize,
    delimiter: &[u8],
) -> Option<(usize, usize)> {
    let mut needle = Vec::with_capacity(delimiter.len() + 1);
    needle.push(b'\n');
    needle.extend_from_slice(delimiter);
    let mut from = start;
    while let Some(index) = find_bytes(body, &needle, from) {
        let delimiter_start = index + 1;
        let content_end = if index > start && body[index - 1] == b'\r' {
            index - 1
        } else {
            index
        };
        if content_end >= start {
            return Some((content_end, delimiter_start));
        }
        from = index + 1;
    }
    None
}

fn parse_multipart_model(content_type: &str, body: &[u8]) -> Result<String, ApiError> {
    let boundary = parse_multipart_boundary(content_type)?;
    let delimiter = format!("--{boundary}");
    let delimiter_bytes = delimiter.as_bytes();
    if !body.starts_with(delimiter_bytes) {
        return Err(invalid_multipart());
    }
    let mut position = delimiter_bytes.len();
    let mut model: Option<String> = None;
    loop {
        if body[position..].starts_with(b"--") {
            break;
        }
        position = consume_line_break(body, position).ok_or_else(invalid_multipart)?;
        let (header_end, content_start) =
            find_part_headers(body, position).ok_or_else(invalid_multipart)?;
        let headers = String::from_utf8_lossy(&body[position..header_end]);
        let field_name = part_field_name(&headers).ok_or_else(invalid_multipart)?;
        let (content_end, delimiter_start) =
            find_next_multipart_boundary(body, content_start, delimiter_bytes)
                .ok_or_else(invalid_multipart)?;
        if field_name == "model" && model.is_none() {
            let value = std::str::from_utf8(&body[content_start..content_end])
                .map_err(|_| invalid_multipart())?;
            if value.is_empty() {
                return Err(missing_multipart_model());
            }
            model = Some(value.to_string());
        }
        position = delimiter_start + delimiter_bytes.len();
    }
    model.ok_or_else(missing_multipart_model)
}

fn inference_response(inference: InferenceResponse) -> Result<Response, ApiError> {
    let (upstream, permit) = inference.into_parts();
    let status = StatusCode::from_u16(upstream.status().as_u16())
        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let content_type = upstream
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.trim().is_empty())
        .and_then(|value| HeaderValue::from_str(value).ok())
        .unwrap_or_else(|| HeaderValue::from_static("application/json"));
    let stream = upstream.bytes_stream().map(move |chunk| {
        let _hold = &permit;
        chunk.map_err(|error| std::io::Error::other(error.to_string()))
    });
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from_stream(stream))
        .map_err(|error| ApiError(AppError::Internal(error.to_string())))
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
