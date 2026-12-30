use std::collections::BTreeMap;
use std::net::TcpListener;
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::Weak;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use modelcruise_core::engine::EngineDefinition;
use modelcruise_core::engine::Protocol;
use modelcruise_core::model::Task;
use modelcruise_engines::CommandInput;
use modelcruise_engines::CommandSpec;
use modelcruise_engines::DriverCommandInput;
use modelcruise_engines::DriverTemplateContext;
use modelcruise_engines::TemplateContext;
use modelcruise_engines::TemplateSource;
use modelcruise_engines::build_command;
use modelcruise_engines::build_driver_command;
use modelcruise_engines::render_template;
use nix::errno::Errno;
use nix::sys::signal::Signal;
use nix::sys::signal::killpg;
use nix::unistd::Pid;
use reqwest::Client;
use reqwest::Url;
use thiserror::Error;
use tokio::process::Child;
use tokio::sync::Mutex;
use tokio::sync::OwnedSemaphorePermit;
use tokio::sync::Semaphore;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio::time::sleep;
use tokio::time::timeout;

const HOST: &str = "127.0.0.1";
const DEFAULT_READY_TIMEOUT_SECS: u64 = 60;
const DEFAULT_SHUTDOWN_GRACE_SECS: u64 = 10;
const READY_POLL_INTERVAL: Duration = Duration::from_millis(100);
const PROBE_TIMEOUT: Duration = Duration::from_secs(1);
const IDLE_REAP_INTERVAL: Duration = Duration::from_millis(500);
const COMFYUI_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const COMFYUI_QUEUE_TIMEOUT: Duration = Duration::from_secs(5);
const COMFYUI_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);
const SDCPP_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(10);
const PROCESS_GROUP_KILL_WAIT: Duration = Duration::from_secs(2);
const REDIRECT_NOT_ALLOWED: &str = "redirect from loopback engine is not allowed";

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
pub struct LoadRequest {
    pub model: String,
    pub engine: EngineDefinition,
    pub engine_config: BTreeMap<String, toml::Value>,
    pub engine_bin: PathBuf,
    pub model_primary: PathBuf,
    pub logs_dir: PathBuf,
    pub run_dir: PathBuf,
    pub port: Option<u16>,
    pub engine_port: Option<u16>,
    pub engine_template: Option<TemplateSource>,
    pub driver: Option<DriverLoadRequest>,
}

#[derive(Debug, Clone)]
pub struct DriverLoadRequest {
    pub name: String,
    pub entrypoint: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub ready_path: Option<String>,
    pub ready_timeout_secs: Option<u64>,
    pub shutdown_grace_secs: Option<u64>,
    pub template: Option<TemplateSource>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverProcessInfo {
    pub pid: u32,
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub model: String,
    pub pid: u32,
    pub port: u16,
    pub driver: Option<DriverProcessInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InferenceTask {
    Chat,
    Embedding,
    Rerank,
    Tts,
    Asr,
    ImageGeneration,
    VideoGeneration,
    Decision,
}

impl InferenceTask {
    fn core_task(self) -> Task {
        match self {
            Self::Chat => Task::Chat,
            Self::Embedding => Task::Embedding,
            Self::Rerank => Task::Rerank,
            Self::Tts => Task::Tts,
            Self::Asr => Task::Asr,
            Self::ImageGeneration => Task::ImageGeneration,
            Self::VideoGeneration => Task::VideoGeneration,
            Self::Decision => Task::Decision,
        }
    }

    fn as_str(&self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Embedding => "embedding",
            Self::Rerank => "rerank",
            Self::Tts => "tts",
            Self::Asr => "asr",
            Self::ImageGeneration => "image_generation",
            Self::VideoGeneration => "video_generation",
            Self::Decision => "decision",
        }
    }
}

enum InferencePayload<'a> {
    Json(&'a serde_json::Value),
    Multipart {
        content_type: &'a str,
        body: &'a [u8],
    },
}

struct ActivityTracker {
    active: AtomicUsize,
    last_activity: StdMutex<Instant>,
}

impl ActivityTracker {
    fn new(now: Instant) -> Self {
        Self {
            active: AtomicUsize::new(0),
            last_activity: StdMutex::new(now),
        }
    }

    fn enter(self: Arc<Self>) -> ActivityGuard {
        self.active.fetch_add(1, Ordering::SeqCst);
        self.touch();
        ActivityGuard { tracker: self }
    }

    fn touch(&self) {
        let mut last_activity = self
            .last_activity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *last_activity = Instant::now();
    }

    fn active(&self) -> usize {
        self.active.load(Ordering::SeqCst)
    }

    fn elapsed_since_activity(&self) -> Duration {
        let last_activity = self
            .last_activity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        last_activity.elapsed()
    }
}

struct ActivityGuard {
    tracker: Arc<ActivityTracker>,
}

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        self.tracker.touch();
        self.tracker.active.fetch_sub(1, Ordering::SeqCst);
    }
}

pub struct InferenceGuard {
    permit: Option<OwnedSemaphorePermit>,
    _activity: ActivityGuard,
}

impl InferenceGuard {
    pub fn holds_permit(&self) -> bool {
        self.permit.is_some()
    }
}

pub struct InferenceResponse {
    response: reqwest::Response,
    guard: InferenceGuard,
}

pub type ChatResponse = InferenceResponse;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComfyuiFile {
    pub filename: String,
    pub subfolder: String,
    pub kind: String,
}

#[derive(Debug)]
pub enum ComfyuiPoll {
    Running { progress: Option<f64> },
    Completed { files: Vec<ComfyuiFile> },
    Failed { message: String },
}

#[derive(Debug)]
pub struct ComfyuiDownload {
    pub bytes: Vec<u8>,
    pub content_type: Option<String>,
}

pub struct ComfyuiJob {
    client: Client,
    port: u16,
    model: String,
    prompt_id: String,
    guard: InferenceGuard,
}

impl ComfyuiJob {
    pub fn prompt_id(&self) -> &str {
        &self.prompt_id
    }

    pub fn holds_permit(&self) -> bool {
        self.guard.holds_permit()
    }

    pub async fn poll(&self) -> Result<ComfyuiPoll, RuntimeError> {
        let mut url = comfyui_url(&self.model, self.port, "/history")?;
        url.path_segments_mut()
            .map_err(|_| upstream_error(&self.model, "invalid prompt id"))?
            .push(&self.prompt_id);
        let (status, bytes) = timeout(COMFYUI_REQUEST_TIMEOUT, async {
            let response = self
                .client
                .get(url)
                .send()
                .await
                .map_err(|error| upstream_error(&self.model, error.to_string()))?;
            let status = response.status();
            let bytes = response
                .bytes()
                .await
                .map_err(|error| upstream_error(&self.model, error.to_string()))?
                .to_vec();
            Ok::<_, RuntimeError>((status, bytes))
        })
        .await
        .map_err(|_| upstream_error(&self.model, "request to ComfyUI /history timed out"))??;
        if status.is_redirection() {
            return Err(redirect_not_allowed(&self.model));
        }
        if !status.is_success() {
            return Err(upstream_error(
                &self.model,
                format!(
                    "ComfyUI /history failed with {}",
                    http_detail(status, &bytes)
                ),
            ));
        }
        let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| {
            upstream_error(
                &self.model,
                format!("invalid ComfyUI /history response: {error}"),
            )
        })?;
        let object = value.as_object().ok_or_else(|| {
            upstream_error(
                &self.model,
                "invalid ComfyUI /history response: expected object",
            )
        })?;
        let Some(entry) = object.get(&self.prompt_id) else {
            return Ok(ComfyuiPoll::Running {
                progress: self.queue_progress().await,
            });
        };
        if !entry.is_object() {
            return Err(upstream_error(
                &self.model,
                "invalid ComfyUI /history entry: expected object",
            ));
        }
        let status_object = entry.get("status");
        let status_str = status_object
            .and_then(|status| status.get("status_str"))
            .and_then(serde_json::Value::as_str);
        if status_str == Some("error") {
            return Ok(ComfyuiPoll::Failed {
                message: comfyui_error_message(entry),
            });
        }
        if let Some(completed) = status_object
            .and_then(|status| status.get("completed"))
            .and_then(serde_json::Value::as_bool)
            && !completed
        {
            return Ok(ComfyuiPoll::Running {
                progress: self.queue_progress().await,
            });
        }
        Ok(ComfyuiPoll::Completed {
            files: extract_comfyui_files(entry),
        })
    }

    async fn queue_progress(&self) -> Option<f64> {
        let url = comfyui_url(&self.model, self.port, "/queue").ok()?;
        let response = timeout(COMFYUI_QUEUE_TIMEOUT, self.client.get(url).send())
            .await
            .ok()?
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let value: serde_json::Value = response.json().await.ok()?;
        for (field, progress) in [("queue_running", 0.6_f64), ("queue_pending", 0.2_f64)] {
            let Some(items) = value.get(field).and_then(serde_json::Value::as_array) else {
                continue;
            };
            if items
                .iter()
                .any(|item| queue_entry_matches(item, &self.prompt_id))
            {
                return Some(progress);
            }
        }
        Some(0.25)
    }

    pub async fn download(&self, file: &ComfyuiFile) -> Result<ComfyuiDownload, RuntimeError> {
        let mut url = comfyui_url(&self.model, self.port, "/view")?;
        url.query_pairs_mut()
            .append_pair("filename", &file.filename)
            .append_pair("subfolder", &file.subfolder)
            .append_pair("type", &file.kind);
        let (status, content_type, bytes) = timeout(COMFYUI_DOWNLOAD_TIMEOUT, async {
            let response = self
                .client
                .get(url)
                .send()
                .await
                .map_err(|error| upstream_error(&self.model, error.to_string()))?;
            let status = response.status();
            let content_type = response
                .headers()
                .get("content-type")
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);
            let bytes = response
                .bytes()
                .await
                .map_err(|error| upstream_error(&self.model, error.to_string()))?
                .to_vec();
            Ok::<_, RuntimeError>((status, content_type, bytes))
        })
        .await
        .map_err(|_| upstream_error(&self.model, "request to ComfyUI /view timed out"))??;
        if status.is_redirection() {
            return Err(redirect_not_allowed(&self.model));
        }
        if !status.is_success() {
            return Err(upstream_error(
                &self.model,
                format!("ComfyUI /view failed with {}", http_detail(status, &bytes)),
            ));
        }
        Ok(ComfyuiDownload {
            bytes,
            content_type,
        })
    }

    pub async fn cancel(&self) -> Result<(), RuntimeError> {
        let queue_url = comfyui_url(&self.model, self.port, "/queue")?;
        let interrupt_url = comfyui_url(&self.model, self.port, "/interrupt")?;
        let delete = async {
            timeout(
                COMFYUI_REQUEST_TIMEOUT,
                self.client
                    .post(queue_url)
                    .json(&serde_json::json!({"delete": [self.prompt_id]}))
                    .send(),
            )
            .await
            .map_err(|_| "timed out".to_string())?
            .map_err(|error| error.to_string())
            .map(|response| reject_redirect_status(response.status()))
        };
        let interrupt = async {
            timeout(
                COMFYUI_REQUEST_TIMEOUT,
                self.client
                    .post(interrupt_url)
                    .json(&serde_json::json!({"prompt_id": self.prompt_id}))
                    .send(),
            )
            .await
            .map_err(|_| "timed out".to_string())?
            .map_err(|error| error.to_string())
            .map(|response| reject_redirect_status(response.status()))
        };
        let (delete_result, interrupt_result) = tokio::join!(delete, interrupt);
        match (delete_result, interrupt_result) {
            (Err(left), Err(right)) => Err(upstream_error(
                &self.model,
                format!("failed to cancel upstream ComfyUI job: {left}; {right}"),
            )),
            (Err(message), _) | (_, Err(message)) if message == REDIRECT_NOT_ALLOWED => {
                Err(redirect_not_allowed(&self.model))
            }
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdcppArtifact {
    pub filename: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug)]
pub enum SdcppPoll {
    Pending { progress: Option<f64> },
    Completed { files: Vec<SdcppArtifact> },
    Failed { message: String },
    Cancelled,
}

pub struct SdcppJob {
    client: Client,
    port: u16,
    model: String,
    job_id: String,
    guard: InferenceGuard,
}

impl SdcppJob {
    pub fn job_id(&self) -> &str {
        &self.job_id
    }

    pub fn holds_permit(&self) -> bool {
        self.guard.holds_permit()
    }

    pub async fn poll(&self) -> Result<SdcppPoll, RuntimeError> {
        let mut url = sdcpp_url(&self.model, self.port, "/sdcpp/v1/jobs")?;
        url.path_segments_mut()
            .map_err(|_| upstream_error(&self.model, "invalid sd.cpp job id"))?
            .push(&self.job_id);
        let (status, bytes) = timeout(SDCPP_REQUEST_TIMEOUT, async {
            let response = self
                .client
                .get(url)
                .send()
                .await
                .map_err(|error| upstream_error(&self.model, error.to_string()))?;
            let status = response.status();
            let bytes = response
                .bytes()
                .await
                .map_err(|error| upstream_error(&self.model, error.to_string()))?
                .to_vec();
            Ok::<_, RuntimeError>((status, bytes))
        })
        .await
        .map_err(|_| upstream_error(&self.model, "request to sd.cpp job endpoint timed out"))??;
        if status.is_redirection() {
            return Err(redirect_not_allowed(&self.model));
        }
        if !status.is_success() {
            return Err(upstream_error(
                &self.model,
                format!(
                    "sd.cpp job query failed with {}",
                    http_detail(status, &bytes)
                ),
            ));
        }
        let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| {
            upstream_error(&self.model, format!("invalid sd.cpp job response: {error}"))
        })?;
        let object = value.as_object().ok_or_else(|| {
            upstream_error(&self.model, "invalid sd.cpp job response: expected object")
        })?;
        let status = object
            .get("status")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                upstream_error(&self.model, "invalid sd.cpp job response: missing status")
            })?;
        match status {
            "queued" | "generating" => Ok(SdcppPoll::Pending {
                progress: sdcpp_progress_hint(object.get("progress")),
            }),
            "completed" => Ok(SdcppPoll::Completed {
                files: decode_sdcpp_result(&self.model, object.get("result"))?,
            }),
            "failed" => Ok(SdcppPoll::Failed {
                message: sdcpp_error_message(object),
            }),
            "cancelled" => Ok(SdcppPoll::Cancelled),
            other => Err(upstream_error(
                &self.model,
                format!("unknown sd.cpp job status `{other}`"),
            )),
        }
    }

    pub async fn cancel(&self) -> Result<(), RuntimeError> {
        let mut url = sdcpp_url(&self.model, self.port, "/sdcpp/v1/jobs")?;
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| upstream_error(&self.model, "invalid sd.cpp job id"))?;
            segments.push(&self.job_id).push("cancel");
        }
        let status = timeout(SDCPP_REQUEST_TIMEOUT, async {
            let response = self
                .client
                .post(url)
                .send()
                .await
                .map_err(|error| upstream_error(&self.model, error.to_string()))?;
            Ok::<_, RuntimeError>(response.status())
        })
        .await
        .map_err(|_| {
            upstream_error(&self.model, "request to sd.cpp cancel endpoint timed out")
        })??;
        if status.is_redirection() {
            Err(redirect_not_allowed(&self.model))
        } else if status.is_success() || matches!(status.as_u16(), 404 | 409 | 410) {
            Ok(())
        } else {
            Err(upstream_error(
                &self.model,
                format!("sd.cpp cancel failed with {status}"),
            ))
        }
    }
}

impl InferenceResponse {
    pub fn into_parts(self) -> (reqwest::Response, InferenceGuard) {
        (self.response, self.guard)
    }
}

#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error("engine for model `{model}` is not loaded")]
    NotLoaded { model: String },
    #[error("command for model `{model}` is invalid: {message}")]
    Command { model: String, message: String },
    #[error("failed to start process for model `{model}`: {message}")]
    Spawn { model: String, message: String },
    #[error("process for model `{model}` exited before becoming ready")]
    Exited { model: String },
    #[error("process for model `{model}` did not become ready within {timeout_secs} seconds")]
    ReadyTimeout { model: String, timeout_secs: u64 },
    #[error("engine request for model `{model}` failed: {message}")]
    Upstream { model: String, message: String },
    #[error("engine runtime error: {message}")]
    Io { message: String },
    #[error("engine for model `{model}` is busy (max_in_flight reached)")]
    Busy { model: String },
    #[error("task `{task}` is not supported for model `{model}`")]
    TaskUnsupported { model: String, task: String },
}

struct ManagedProcess {
    child: Child,
    pid: u32,
    shutdown_grace_secs: u64,
}

struct DriverProcess {
    process: ManagedProcess,
    port: u16,
}

struct LoadedEntry {
    engine: ManagedProcess,
    driver: Option<DriverProcess>,
    engine_port: u16,
    semaphore: Option<Arc<Semaphore>>,
    protocol: Protocol,
    tasks: Vec<Task>,
    idle_timeout: Option<Duration>,
    activity: Arc<ActivityTracker>,
}

impl LoadedEntry {
    fn idle_expired(&self) -> bool {
        let Some(timeout) = self.idle_timeout else {
            return false;
        };
        if self.activity.active() != 0 {
            return false;
        }
        self.activity.elapsed_since_activity() >= timeout
    }
}

#[derive(Default)]
struct RuntimeState {
    processes: BTreeMap<String, LoadedEntry>,
}

struct ReaperHandle {
    stop: watch::Sender<bool>,
    handle: JoinHandle<()>,
}

pub struct Runtime {
    state: Arc<Mutex<RuntimeState>>,
    client: Client,
    reaper: StdMutex<Option<ReaperHandle>>,
}

impl Runtime {
    pub fn new() -> Result<Self, RuntimeError> {
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| RuntimeError::Io {
                message: format!("failed to build HTTP client: {error}"),
            })?;
        Ok(Self {
            state: Arc::new(Mutex::new(RuntimeState::default())),
            client,
            reaper: StdMutex::new(None),
        })
    }

    fn ensure_reaper(&self) {
        let mut slot = self
            .reaper
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if slot
            .as_ref()
            .is_some_and(|reaper| !reaper.handle.is_finished())
        {
            return;
        }
        let (stop, stop_rx) = watch::channel(false);
        let weak = Arc::downgrade(&self.state);
        let handle = tokio::spawn(reaper_loop(weak, stop_rx));
        *slot = Some(ReaperHandle { stop, handle });
    }

    fn take_reaper(&self) -> Option<ReaperHandle> {
        self.reaper
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    pub async fn load(&self, request: LoadRequest) -> Result<ProcessInfo, RuntimeError> {
        let LoadRequest {
            model,
            engine,
            engine_config,
            engine_bin,
            model_primary,
            logs_dir,
            run_dir,
            port: requested_port,
            engine_port: requested_engine_port,
            engine_template,
            driver,
        } = request;
        let mut state = self.state.lock().await;
        if let Some(existing) = state.processes.get_mut(&model) {
            let alive = entry_alive(existing);
            let info = entry_info(&model, existing);
            if alive {
                return Ok(info);
            }
        }
        if let Some(dead) = state.processes.remove(&model) {
            stop_entry(dead).await;
        }
        let (service_port, engine_port) = resolve_ports(
            &model,
            driver.is_some(),
            requested_port,
            requested_engine_port,
        )?;
        let engine_target = engine_template
            .as_ref()
            .map(|template| run_dir.join(&model).join("engine").join(&template.target));
        let driver_target = driver
            .as_ref()
            .and_then(|driver| driver.template.as_ref())
            .map(|template| run_dir.join(&model).join("driver").join(&template.target));
        let driver_context = driver.as_ref().map(|driver| DriverTemplateContext {
            name: &driver.name,
            host: HOST,
            port: service_port,
        });
        let template_context = TemplateContext {
            model_name: &model,
            model_primary: &model_primary,
            engine_name: &engine.name,
            engine_host: HOST,
            engine_port,
            driver: driver_context,
            config: &engine_config,
        };
        let engine_content = match (&engine_template, &engine_target) {
            (Some(template), Some(_)) => Some(
                render_template(template, &template_context).map_err(|error| {
                    RuntimeError::Command {
                        model: model.clone(),
                        message: error.to_string(),
                    }
                })?,
            ),
            _ => None,
        };
        let driver_content = match (
            driver.as_ref().and_then(|driver| driver.template.as_ref()),
            &driver_target,
        ) {
            (Some(template), Some(_)) => Some(
                render_template(template, &template_context).map_err(|error| {
                    RuntimeError::Command {
                        model: model.clone(),
                        message: error.to_string(),
                    }
                })?,
            ),
            _ => None,
        };
        let engine_command = build_command(&CommandInput {
            engine: &engine,
            config: &engine_config,
            engine_bin: &engine_bin,
            model_primary: &model_primary,
            model_name: &model,
            host: HOST,
            port: engine_port,
            config_path: engine_target.as_deref(),
        })
        .map_err(|error| RuntimeError::Command {
            model: model.clone(),
            message: error.to_string(),
        })?;
        let driver_command = match &driver {
            Some(driver_request) => Some(
                build_driver_command(&DriverCommandInput {
                    entrypoint: &driver_request.entrypoint,
                    args: &driver_request.args,
                    env: &driver_request.env,
                    engine_host: HOST,
                    engine_port,
                    host: HOST,
                    port: service_port,
                    model_name: &model,
                    model_primary: &model_primary,
                    config_path: driver_target.as_deref(),
                })
                .map_err(|error| RuntimeError::Command {
                    model: model.clone(),
                    message: error.to_string(),
                })?,
            ),
            None => None,
        };
        let mut written_engine = false;
        if let (Some(path), Some(content)) = (&engine_target, &engine_content) {
            write_template_file(path, content, &model).await?;
            written_engine = true;
        }
        if let (Some(path), Some(content)) = (&driver_target, &driver_content)
            && let Err(error) = write_template_file(path, content, &model).await
        {
            if written_engine && let Some(engine_path) = &engine_target {
                let _ = tokio::fs::remove_file(engine_path).await;
            }
            return Err(error);
        }
        let (engine_stdout, engine_stderr) = open_log_streams(
            &logs_dir,
            &logs_dir.join(format!("{model}.log")),
            "engine",
            &model,
        )
        .await?;
        let mut driver_streams = match &driver {
            Some(_) => Some(
                open_log_streams(
                    &logs_dir,
                    &logs_dir.join(format!("{model}.driver.log")),
                    "driver",
                    &model,
                )
                .await?,
            ),
            None => None,
        };
        let engine_grace = engine
            .lifecycle
            .shutdown_grace_secs
            .unwrap_or(DEFAULT_SHUTDOWN_GRACE_SECS);
        let engine_ready_path = engine.lifecycle.ready_path.clone();
        let engine_ready_timeout = engine
            .lifecycle
            .ready_timeout_secs
            .unwrap_or(DEFAULT_READY_TIMEOUT_SECS);
        let (mut engine_child, engine_pid) =
            spawn_process(&engine_command, engine_stdout, engine_stderr, &model).await?;
        if let Err(error) = wait_until_ready(
            &self.client,
            &mut [&mut engine_child],
            &model,
            engine_port,
            engine_ready_path.as_deref(),
            engine_ready_timeout,
        )
        .await
        {
            terminate_process_group(&mut engine_child, engine_pid).await;
            return Err(error);
        }
        let driver_process = if let Some(driver_request) = &driver {
            let (Some(command), Some(streams)) = (&driver_command, driver_streams.take()) else {
                terminate_process_group(&mut engine_child, engine_pid).await;
                return Err(RuntimeError::Spawn {
                    model: model.clone(),
                    message: "driver command was not prepared".to_string(),
                });
            };
            let (driver_stdout, driver_stderr) = streams;
            let (mut driver_child, driver_pid) =
                match spawn_process(command, driver_stdout, driver_stderr, &model).await {
                    Ok(spawned) => spawned,
                    Err(error) => {
                        terminate_process_group(&mut engine_child, engine_pid).await;
                        return Err(error);
                    }
                };
            let driver_ready_timeout = driver_request
                .ready_timeout_secs
                .unwrap_or(DEFAULT_READY_TIMEOUT_SECS);
            if let Err(error) = wait_until_ready(
                &self.client,
                &mut [&mut engine_child, &mut driver_child],
                &model,
                service_port,
                driver_request.ready_path.as_deref(),
                driver_ready_timeout,
            )
            .await
            {
                terminate_process_group(&mut driver_child, driver_pid).await;
                terminate_process_group(&mut engine_child, engine_pid).await;
                return Err(error);
            }
            let driver_grace = driver_request
                .shutdown_grace_secs
                .unwrap_or(DEFAULT_SHUTDOWN_GRACE_SECS);
            Some(DriverProcess {
                process: ManagedProcess {
                    child: driver_child,
                    pid: driver_pid,
                    shutdown_grace_secs: driver_grace,
                },
                port: service_port,
            })
        } else {
            None
        };
        let semaphore = engine
            .lifecycle
            .max_in_flight
            .map(|limit| Arc::new(Semaphore::new(limit as usize)));
        let idle_timeout = effective_idle_timeout(engine.lifecycle.idle_timeout_secs);
        let idle_enabled = idle_timeout.is_some();
        let activity = Arc::new(ActivityTracker::new(Instant::now()));
        let entry = LoadedEntry {
            engine: ManagedProcess {
                child: engine_child,
                pid: engine_pid,
                shutdown_grace_secs: engine_grace,
            },
            driver: driver_process,
            engine_port,
            semaphore,
            protocol: engine.protocol,
            tasks: engine.tasks.clone(),
            idle_timeout,
            activity,
        };
        let info = entry_info(&model, &entry);
        state.processes.insert(model, entry);
        drop(state);
        if idle_enabled {
            self.ensure_reaper();
        }
        Ok(info)
    }

    pub async fn list(&self) -> Vec<ProcessInfo> {
        let mut dead = Vec::new();
        let alive = {
            let mut state = self.state.lock().await;
            let models: Vec<String> = state.processes.keys().cloned().collect();
            let mut alive = Vec::with_capacity(models.len());
            for model in models {
                let is_alive = match state.processes.get_mut(&model) {
                    Some(entry) => {
                        let entry_is_alive = entry_alive(entry);
                        if entry_is_alive {
                            alive.push(entry_info(&model, entry));
                        }
                        entry_is_alive
                    }
                    None => false,
                };
                if !is_alive && let Some(entry) = state.processes.remove(&model) {
                    dead.push(entry);
                }
            }
            alive
        };
        for entry in dead {
            stop_entry(entry).await;
        }
        alive
    }

    pub async fn unload(&self, model: &str) -> Result<(), RuntimeError> {
        let (alive, entry) = {
            let mut state = self.state.lock().await;
            let Some(existing) = state.processes.get_mut(model) else {
                return Err(RuntimeError::NotLoaded {
                    model: model.to_string(),
                });
            };
            let alive = entry_alive(existing);
            let entry = state.processes.remove(model);
            (alive, entry)
        };
        if let Some(entry) = entry {
            stop_entry(entry).await;
        }
        if alive {
            Ok(())
        } else {
            Err(RuntimeError::NotLoaded {
                model: model.to_string(),
            })
        }
    }

    pub async fn shutdown(&self) {
        if let Some(reaper) = self.take_reaper() {
            let ReaperHandle { stop, handle } = reaper;
            let _ = stop.send(true);
            let _ = handle.await;
        }
        let entries: Vec<LoadedEntry> = {
            let mut state = self.state.lock().await;
            let entries = std::mem::take(&mut state.processes);
            entries.into_values().collect()
        };
        for entry in entries {
            stop_entry(entry).await;
        }
    }

    pub async fn chat(
        &self,
        model: &str,
        body: &serde_json::Value,
    ) -> Result<ChatResponse, RuntimeError> {
        self.infer(model, InferenceTask::Chat, body).await
    }

    pub async fn infer(
        &self,
        model: &str,
        task: InferenceTask,
        body: &serde_json::Value,
    ) -> Result<InferenceResponse, RuntimeError> {
        self.infer_payload(model, task, InferencePayload::Json(body))
            .await
    }

    pub async fn infer_multipart(
        &self,
        model: &str,
        task: InferenceTask,
        content_type: &str,
        body: &[u8],
    ) -> Result<InferenceResponse, RuntimeError> {
        self.infer_payload(
            model,
            task,
            InferencePayload::Multipart { content_type, body },
        )
        .await
    }

    pub async fn start_comfyui_job(
        &self,
        model: &str,
        task: InferenceTask,
        workflow: &serde_json::Value,
    ) -> Result<ComfyuiJob, RuntimeError> {
        let (service_port, guard) = self
            .acquire_generation_guard(model, Protocol::ComfyuiHttp, task)
            .await?;
        if !workflow.is_object() {
            return Err(upstream_error(
                model,
                "request workflow must be a JSON object",
            ));
        }
        let url = comfyui_url(model, service_port, "/prompt")?;
        let (status, bytes) = timeout(COMFYUI_REQUEST_TIMEOUT, async {
            let response = self
                .client
                .post(url)
                .json(&serde_json::json!({ "prompt": workflow }))
                .send()
                .await
                .map_err(|error| upstream_error(model, error.to_string()))?;
            let status = response.status();
            let bytes = response
                .bytes()
                .await
                .map_err(|error| upstream_error(model, error.to_string()))?
                .to_vec();
            Ok::<_, RuntimeError>((status, bytes))
        })
        .await
        .map_err(|_| upstream_error(model, "request to ComfyUI /prompt timed out"))??;
        if status.is_redirection() {
            return Err(redirect_not_allowed(model));
        }
        if !status.is_success() {
            return Err(upstream_error(
                model,
                format!(
                    "ComfyUI /prompt failed with {}",
                    http_detail(status, &bytes)
                ),
            ));
        }
        let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| {
            upstream_error(model, format!("invalid ComfyUI /prompt response: {error}"))
        })?;
        let prompt_id = value
            .get("prompt_id")
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                upstream_error(
                    model,
                    "ComfyUI /prompt response did not include a prompt_id",
                )
            })?
            .to_string();
        Ok(ComfyuiJob {
            client: self.client.clone(),
            port: service_port,
            model: model.to_string(),
            prompt_id,
            guard,
        })
    }

    pub async fn start_sdcpp_job(
        &self,
        model: &str,
        task: InferenceTask,
        body: &serde_json::Value,
    ) -> Result<SdcppJob, RuntimeError> {
        let (service_port, guard) = self
            .acquire_generation_guard(model, Protocol::SdcppHttp, task)
            .await?;
        if !body.is_object() {
            return Err(upstream_error(model, "request body must be a JSON object"));
        }
        let endpoint = match task {
            InferenceTask::ImageGeneration => "/sdcpp/v1/img_gen",
            InferenceTask::VideoGeneration => "/sdcpp/v1/vid_gen",
            _ => {
                return Err(RuntimeError::TaskUnsupported {
                    model: model.to_string(),
                    task: task.as_str().to_string(),
                });
            }
        };
        let url = sdcpp_url(model, service_port, endpoint)?;
        let (status, bytes) = timeout(SDCPP_REQUEST_TIMEOUT, async {
            let response = self
                .client
                .post(url)
                .json(body)
                .send()
                .await
                .map_err(|error| upstream_error(model, error.to_string()))?;
            let status = response.status();
            let bytes = response
                .bytes()
                .await
                .map_err(|error| upstream_error(model, error.to_string()))?
                .to_vec();
            Ok::<_, RuntimeError>((status, bytes))
        })
        .await
        .map_err(|_| upstream_error(model, format!("request to sd.cpp {endpoint} timed out")))??;
        if status.is_redirection() {
            return Err(redirect_not_allowed(model));
        }
        if !status.is_success() {
            return Err(upstream_error(
                model,
                format!(
                    "sd.cpp {endpoint} failed with {}",
                    http_detail(status, &bytes)
                ),
            ));
        }
        let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| {
            upstream_error(
                model,
                format!("invalid sd.cpp {endpoint} response: {error}"),
            )
        })?;
        let job_id = value
            .get("id")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| {
                upstream_error(
                    model,
                    format!("sd.cpp {endpoint} response did not include an id"),
                )
            })?
            .to_string();
        Ok(SdcppJob {
            client: self.client.clone(),
            port: service_port,
            model: model.to_string(),
            job_id,
            guard,
        })
    }

    async fn acquire_generation_guard(
        &self,
        model: &str,
        protocol: Protocol,
        task: InferenceTask,
    ) -> Result<(u16, InferenceGuard), RuntimeError> {
        let mut state = self.state.lock().await;
        let Some(existing) = state.processes.get_mut(model) else {
            return Err(RuntimeError::NotLoaded {
                model: model.to_string(),
            });
        };
        if !entry_alive(existing) {
            let dead = state.processes.remove(model);
            drop(state);
            if let Some(dead) = dead {
                stop_entry(dead).await;
            }
            return Err(RuntimeError::NotLoaded {
                model: model.to_string(),
            });
        }
        let Some(entry) = state.processes.get_mut(model) else {
            return Err(RuntimeError::NotLoaded {
                model: model.to_string(),
            });
        };
        if !entry_generation_supported(entry, protocol, task) {
            return Err(RuntimeError::TaskUnsupported {
                model: model.to_string(),
                task: task.as_str().to_string(),
            });
        }
        let service_port = entry_service_port(entry);
        let permit = match &entry.semaphore {
            Some(semaphore) => match semaphore.clone().try_acquire_owned() {
                Ok(permit) => Some(permit),
                Err(_) => {
                    return Err(RuntimeError::Busy {
                        model: model.to_string(),
                    });
                }
            },
            None => None,
        };
        let activity_guard = entry.activity.clone().enter();
        Ok((
            service_port,
            InferenceGuard {
                permit,
                _activity: activity_guard,
            },
        ))
    }

    async fn infer_payload(
        &self,
        model: &str,
        task: InferenceTask,
        payload: InferencePayload<'_>,
    ) -> Result<InferenceResponse, RuntimeError> {
        let (service_port, endpoint, permit, activity_guard) = {
            let mut state = self.state.lock().await;
            let Some(existing) = state.processes.get_mut(model) else {
                return Err(RuntimeError::NotLoaded {
                    model: model.to_string(),
                });
            };
            let alive = entry_alive(existing);
            if !alive {
                let dead = state.processes.remove(model);
                drop(state);
                if let Some(dead) = dead {
                    stop_entry(dead).await;
                }
                return Err(RuntimeError::NotLoaded {
                    model: model.to_string(),
                });
            }
            let Some(entry) = state.processes.get_mut(model) else {
                return Err(RuntimeError::NotLoaded {
                    model: model.to_string(),
                });
            };
            let Some(endpoint) = entry_endpoint(entry, task) else {
                return Err(RuntimeError::TaskUnsupported {
                    model: model.to_string(),
                    task: task.as_str().to_string(),
                });
            };
            let service_port = entry_service_port(entry);
            let permit = match &entry.semaphore {
                Some(semaphore) => match semaphore.clone().try_acquire_owned() {
                    Ok(permit) => Some(permit),
                    Err(_) => {
                        return Err(RuntimeError::Busy {
                            model: model.to_string(),
                        });
                    }
                },
                None => None,
            };
            let activity_guard = entry.activity.clone().enter();
            (service_port, endpoint, permit, activity_guard)
        };
        let mut dead = None;
        let alive = {
            let mut state = self.state.lock().await;
            let alive = match state.processes.get_mut(model) {
                Some(entry) => entry_alive(entry),
                None => false,
            };
            if !alive {
                dead = state.processes.remove(model);
            }
            alive
        };
        if !alive {
            if let Some(dead) = dead {
                stop_entry(dead).await;
            }
            return Err(RuntimeError::NotLoaded {
                model: model.to_string(),
            });
        }
        let request = self.client.post(inference_url(service_port, endpoint));
        let request = match payload {
            InferencePayload::Json(body) => {
                if !body.is_object() {
                    return Err(RuntimeError::Upstream {
                        model: model.to_string(),
                        message: "request body must be a JSON object".to_string(),
                    });
                }
                request.json(body)
            }
            InferencePayload::Multipart { content_type, body } => {
                let media_type = content_type.split(';').next().unwrap_or("").trim();
                if !media_type.eq_ignore_ascii_case("multipart/form-data") {
                    return Err(RuntimeError::Upstream {
                        model: model.to_string(),
                        message: "request content type must be multipart/form-data".to_string(),
                    });
                }
                if body.is_empty() {
                    return Err(RuntimeError::Upstream {
                        model: model.to_string(),
                        message: "request body must not be empty".to_string(),
                    });
                }
                request
                    .header(reqwest::header::CONTENT_TYPE, content_type)
                    .body(body.to_vec())
            }
        };
        let response = request
            .send()
            .await
            .map_err(|error| RuntimeError::Upstream {
                model: model.to_string(),
                message: error.to_string(),
            })?;
        if response.status().is_redirection() {
            return Err(RuntimeError::Upstream {
                model: model.to_string(),
                message: "engine response attempted a redirect; refusing to follow".to_string(),
            });
        }
        Ok(InferenceResponse {
            response,
            guard: InferenceGuard {
                permit,
                _activity: activity_guard,
            },
        })
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        if let Some(reaper) = self.take_reaper() {
            let _ = reaper.stop.send(true);
            reaper.handle.abort();
        }
    }
}

fn entry_info(model: &str, entry: &LoadedEntry) -> ProcessInfo {
    ProcessInfo {
        model: model.to_string(),
        pid: entry.engine.pid,
        port: entry.engine_port,
        driver: entry.driver.as_ref().map(|driver| DriverProcessInfo {
            pid: driver.process.pid,
            port: driver.port,
        }),
    }
}

fn entry_service_port(entry: &LoadedEntry) -> u16 {
    entry
        .driver
        .as_ref()
        .map(|driver| driver.port)
        .unwrap_or(entry.engine_port)
}

fn process_alive(process: &mut ManagedProcess) -> bool {
    matches!(process.child.try_wait(), Ok(None))
}

fn entry_alive(entry: &mut LoadedEntry) -> bool {
    let engine_alive = process_alive(&mut entry.engine);
    let driver_alive = entry
        .driver
        .as_mut()
        .is_none_or(|driver| process_alive(&mut driver.process));
    engine_alive && driver_alive
}

fn select_port(requested: Option<u16>, avoid: Option<u16>) -> Result<u16, RuntimeError> {
    if let Some(port) = requested {
        return Ok(port);
    }
    for _ in 0..64 {
        let listener = TcpListener::bind((HOST, 0)).map_err(|error| RuntimeError::Io {
            message: format!("failed to allocate a local port: {error}"),
        })?;
        let port = listener
            .local_addr()
            .map_err(|error| RuntimeError::Io {
                message: format!("failed to read the allocated local port: {error}"),
            })?
            .port();
        drop(listener);
        if port != 0 && Some(port) != avoid {
            return Ok(port);
        }
    }
    Err(RuntimeError::Io {
        message: "failed to allocate a distinct local port".to_string(),
    })
}

fn resolve_ports(
    model: &str,
    has_driver: bool,
    requested: Option<u16>,
    requested_engine: Option<u16>,
) -> Result<(u16, u16), RuntimeError> {
    if !has_driver {
        let port = select_port(requested.or(requested_engine), None)?;
        return Ok((port, port));
    }
    match (requested, requested_engine) {
        (Some(service), Some(engine)) => {
            if service == engine {
                return Err(RuntimeError::Command {
                    model: model.to_string(),
                    message: "service port and engine port must be different".to_string(),
                });
            }
            Ok((service, engine))
        }
        (Some(service), None) => {
            let engine = select_port(None, Some(service))?;
            Ok((service, engine))
        }
        (None, Some(engine)) => {
            let service = select_port(None, Some(engine))?;
            Ok((service, engine))
        }
        (None, None) => {
            let service = select_port(None, None)?;
            let engine = select_port(None, Some(service))?;
            Ok((service, engine))
        }
    }
}

async fn write_template_file(path: &Path, content: &str, model: &str) -> Result<(), RuntimeError> {
    let Some(parent) = path.parent() else {
        return Err(RuntimeError::Command {
            model: model.to_string(),
            message: format!(
                "template target has no parent directory: {}",
                path.display()
            ),
        });
    };
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(|error| RuntimeError::Command {
            model: model.to_string(),
            message: format!("failed to create template directory: {error}"),
        })?;
    let temp_path = parent.join(format!(
        ".template-{}-{}.tmp",
        std::process::id(),
        TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let written = tokio::fs::write(&temp_path, content.as_bytes()).await;
    let result = match written {
        Ok(()) => tokio::fs::rename(&temp_path, path).await,
        Err(error) => Err(error),
    };
    match result {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = tokio::fs::remove_file(&temp_path).await;
            Err(RuntimeError::Command {
                model: model.to_string(),
                message: format!("failed to write template file: {error}"),
            })
        }
    }
}

async fn open_log_streams(
    logs_dir: &Path,
    log_path: &Path,
    kind: &str,
    model: &str,
) -> Result<(Stdio, Stdio), RuntimeError> {
    tokio::fs::create_dir_all(logs_dir)
        .await
        .map_err(|error| RuntimeError::Io {
            message: format!("failed to create {kind} log directory for model `{model}`: {error}"),
        })?;
    let file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .await
        .map_err(|error| RuntimeError::Io {
            message: format!("failed to open {kind} log for model `{model}`: {error}"),
        })?;
    let standard = file.into_std().await;
    let stderr = standard.try_clone().map_err(|error| RuntimeError::Io {
        message: format!("failed to clone {kind} log handle for model `{model}`: {error}"),
    })?;
    Ok((Stdio::from(standard), Stdio::from(stderr)))
}

async fn spawn_process(
    command: &CommandSpec,
    stdout: Stdio,
    stderr: Stdio,
    model: &str,
) -> Result<(Child, u32), RuntimeError> {
    let mut builder = tokio::process::Command::new(&command.program);
    builder
        .args(&command.args)
        .envs(&command.env)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        .kill_on_drop(true)
        .process_group(0);
    let mut child = builder.spawn().map_err(|error| RuntimeError::Spawn {
        model: model.to_string(),
        message: error.to_string(),
    })?;
    let Some(pid) = child.id() else {
        let _ = child.start_kill();
        let _ = child.wait().await;
        return Err(RuntimeError::Spawn {
            model: model.to_string(),
            message: "process did not provide a process id".to_string(),
        });
    };
    Ok((child, pid))
}

async fn wait_until_ready(
    client: &Client,
    children: &mut [&mut Child],
    model: &str,
    port: u16,
    ready_path: Option<&str>,
    timeout_secs: u64,
) -> Result<(), RuntimeError> {
    let started = Instant::now();
    let total = Duration::from_secs(timeout_secs);
    loop {
        for child in children.iter_mut() {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return Err(RuntimeError::Exited {
                    model: model.to_string(),
                });
            }
        }
        let remaining = total.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(RuntimeError::ReadyTimeout {
                model: model.to_string(),
                timeout_secs,
            });
        }
        let limit = std::cmp::min(PROBE_TIMEOUT, remaining);
        let ready = match ready_path {
            Some(path) => match probe_url(port, path) {
                Ok(url) => probe_http(client, &url, limit).await,
                Err(message) => {
                    return Err(RuntimeError::Command {
                        model: model.to_string(),
                        message,
                    });
                }
            },
            None => probe_tcp(port, limit).await,
        };
        if ready {
            return Ok(());
        }
        let remaining = total.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(RuntimeError::ReadyTimeout {
                model: model.to_string(),
                timeout_secs,
            });
        }
        sleep(std::cmp::min(READY_POLL_INTERVAL, remaining)).await;
    }
}

fn probe_url(port: u16, path: &str) -> Result<Url, String> {
    let invalid = || format!("lifecycle.ready_path `{path}` must stay on loopback");
    if !path.starts_with('/')
        || path.starts_with("//")
        || path.contains('\\')
        || path.chars().any(char::is_control)
    {
        return Err(invalid());
    }
    let url = Url::parse(&format!("http://{HOST}:{port}{path}")).map_err(|_| invalid())?;
    if url.scheme() != "http"
        || url.host_str() != Some(HOST)
        || url.port_or_known_default() != Some(port)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(invalid());
    }
    Ok(url)
}

async fn probe_http(client: &Client, url: &Url, limit: Duration) -> bool {
    match timeout(limit, client.get(url.clone()).send()).await {
        Ok(Ok(response)) => response.status().is_success(),
        _ => false,
    }
}

async fn probe_tcp(port: u16, limit: Duration) -> bool {
    matches!(
        timeout(limit, tokio::net::TcpStream::connect((HOST, port))).await,
        Ok(Ok(_))
    )
}

async fn terminate_process_group(child: &mut Child, pid: u32) {
    let _ = killpg(Pid::from_raw(pid as i32), Signal::SIGKILL);
    let _ = child.start_kill();
    let _ = child.wait().await;
}

fn process_group_exists(group: Pid) -> bool {
    !matches!(killpg(group, None::<Signal>), Err(Errno::ESRCH))
}

async fn stop_process(mut process: ManagedProcess) {
    let group = Pid::from_raw(process.pid as i32);
    let _ = killpg(group, Signal::SIGTERM);
    let grace = Duration::from_secs(process.shutdown_grace_secs);
    let deadline = Instant::now() + grace;
    let mut leader_reaped = false;
    loop {
        if !leader_reaped && matches!(process.child.try_wait(), Ok(Some(_))) {
            leader_reaped = true;
        }
        let group_exists = process_group_exists(group);
        if (leader_reaped && !group_exists) || Instant::now() >= deadline {
            if group_exists {
                let _ = killpg(group, Signal::SIGKILL);
            }
            break;
        }
        sleep(PROCESS_POLL_INTERVAL).await;
    }
    if !leader_reaped {
        match process.child.try_wait() {
            Ok(Some(_)) => {}
            _ => {
                let _ = process.child.start_kill();
                let _ = process.child.wait().await;
            }
        }
    }
    let deadline = Instant::now() + PROCESS_GROUP_KILL_WAIT;
    while process_group_exists(group) && Instant::now() < deadline {
        sleep(PROCESS_POLL_INTERVAL).await;
    }
}

fn reject_redirect_status(status: reqwest::StatusCode) -> Result<(), String> {
    if status.is_redirection() {
        Err(REDIRECT_NOT_ALLOWED.to_string())
    } else {
        Ok(())
    }
}

fn redirect_not_allowed(model: &str) -> RuntimeError {
    upstream_error(model, REDIRECT_NOT_ALLOWED)
}

async fn stop_entry(entry: LoadedEntry) {
    let LoadedEntry { engine, driver, .. } = entry;
    if let Some(driver) = driver {
        stop_process(driver.process).await;
    }
    stop_process(engine).await;
}

async fn reaper_loop(weak: Weak<Mutex<RuntimeState>>, mut stop: watch::Receiver<bool>) {
    loop {
        let (woke, closed) = tokio::select! {
            _ = sleep(IDLE_REAP_INTERVAL) => (false, false),
            result = stop.changed() => (result.is_ok(), result.is_err()),
        };
        if closed || woke && *stop.borrow() {
            return;
        }
        let Some(state) = weak.upgrade() else {
            return;
        };
        let expired: Vec<(String, LoadedEntry)> = {
            let mut guard = state.lock().await;
            let models: Vec<String> = guard.processes.keys().cloned().collect();
            let mut expired = Vec::new();
            for model in models {
                let remove = match guard.processes.get(&model) {
                    Some(entry) => entry.idle_expired(),
                    None => false,
                };
                if remove && let Some(entry) = guard.processes.remove(&model) {
                    expired.push((model, entry));
                }
            }
            expired
        };
        for (model, entry) in expired {
            tracing::info!(model = %model, "unloaded idle model");
            stop_entry(entry).await;
        }
        if stop.has_changed().is_err() || *stop.borrow() {
            return;
        }
    }
}

fn effective_idle_timeout(seconds: Option<u64>) -> Option<Duration> {
    match seconds {
        Some(0) | None => None,
        Some(seconds) => Some(Duration::from_secs(seconds)),
    }
}

fn resolve_endpoint(protocol: Protocol, task: Task) -> Option<&'static str> {
    match (protocol, task) {
        (Protocol::OpenaiHttp, Task::Chat) => Some("/v1/chat/completions"),
        (Protocol::OpenaiHttp, Task::Embedding) => Some("/v1/embeddings"),
        (Protocol::OpenaiHttp, Task::Rerank) => Some("/v1/rerank"),
        (Protocol::OpenaiHttp, Task::Tts) => Some("/v1/audio/speech"),
        (Protocol::OpenaiHttp, Task::Asr) => Some("/v1/audio/transcriptions"),
        (Protocol::OpenaiHttp, Task::ImageGeneration) => Some("/v1/images/generations"),
        (Protocol::SystemoneHttp, Task::Decision) => Some("/v1/systemone"),
        _ => None,
    }
}

fn upstream_error(model: &str, message: impl Into<String>) -> RuntimeError {
    RuntimeError::Upstream {
        model: model.to_string(),
        message: message.into(),
    }
}

fn comfyui_url(model: &str, port: u16, path: &str) -> Result<Url, RuntimeError> {
    Url::parse(&format!("http://{HOST}:{port}{path}"))
        .map_err(|error| upstream_error(model, format!("invalid ComfyUI URL for {path}: {error}")))
}

fn sdcpp_url(model: &str, port: u16, path: &str) -> Result<Url, RuntimeError> {
    Url::parse(&format!("http://{HOST}:{port}{path}"))
        .map_err(|error| upstream_error(model, format!("invalid sd.cpp URL for {path}: {error}")))
}

fn http_detail(status: reqwest::StatusCode, body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        status.to_string()
    } else {
        format!("{status}: {trimmed}")
    }
}

fn queue_entry_matches(item: &serde_json::Value, prompt_id: &str) -> bool {
    match item {
        serde_json::Value::Array(parts) => {
            parts.get(1).and_then(serde_json::Value::as_str) == Some(prompt_id)
        }
        serde_json::Value::Object(map) => {
            map.get("prompt_id").and_then(serde_json::Value::as_str) == Some(prompt_id)
        }
        _ => false,
    }
}

fn extract_comfyui_files(entry: &serde_json::Value) -> Vec<ComfyuiFile> {
    let mut files = Vec::new();
    let Some(outputs) = entry.get("outputs").and_then(serde_json::Value::as_object) else {
        return files;
    };
    for output in outputs.values() {
        let Some(fields) = output.as_object() else {
            continue;
        };
        for value in fields.values() {
            let Some(items) = value.as_array() else {
                continue;
            };
            for item in items {
                let Some(filename) = item
                    .get("filename")
                    .and_then(serde_json::Value::as_str)
                    .filter(|filename| !filename.is_empty())
                else {
                    continue;
                };
                files.push(ComfyuiFile {
                    filename: filename.to_string(),
                    subfolder: item
                        .get("subfolder")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    kind: item
                        .get("type")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("output")
                        .to_string(),
                });
            }
        }
    }
    files
}

fn sdcpp_progress_hint(progress: Option<&serde_json::Value>) -> Option<f64> {
    let object = progress?.as_object()?;
    let stage = object.get("stage")?.as_str()?;
    let progress = match stage {
        "queued" | "waiting" => 0.02,
        "preparing" | "conditioning" | "vae_encode" => 0.05,
        "sampling" => {
            let completed = object.get("completed").and_then(serde_json::Value::as_u64);
            let total = object
                .get("total")
                .and_then(serde_json::Value::as_u64)
                .filter(|total| *total > 0);
            match (completed, total) {
                (Some(completed), Some(total)) => {
                    0.1 + 0.7 * (completed.min(total) as f64 / total as f64)
                }
                _ => 0.25,
            }
        }
        "vae_decode" | "audio_decode" | "upscaling" | "adetailer" => 0.9,
        "encoding" => 0.95,
        _ => return None,
    };
    Some(progress.clamp(0.0, 0.99))
}

fn sdcpp_error_message(object: &serde_json::Map<String, serde_json::Value>) -> String {
    if let Some(error) = object.get("error") {
        if let Some(message) = error
            .get("message")
            .and_then(serde_json::Value::as_str)
            .filter(|message| !message.is_empty())
        {
            return message.to_string();
        }
        if let Some(code) = error
            .get("code")
            .and_then(serde_json::Value::as_str)
            .filter(|code| !code.is_empty())
        {
            return code.to_string();
        }
        if let Some(text) = error.as_str().filter(|message| !message.is_empty()) {
            return text.to_string();
        }
    }
    "sd.cpp job failed".to_string()
}

fn sdcpp_media_format(
    output_format: Option<&str>,
    mime_type: Option<&str>,
) -> (String, &'static str) {
    let normalized = output_format
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase);
    let (fallback_type, fallback_extension) = match normalized.as_deref() {
        Some("png") => ("image/png", "png"),
        Some("jpg") => ("image/jpeg", "jpg"),
        Some("jpeg") => ("image/jpeg", "jpeg"),
        Some("webp") => ("image/webp", "webp"),
        Some("mp4") => ("video/mp4", "mp4"),
        Some("webm") => ("video/webm", "webm"),
        Some("avi") => ("video/x-msvideo", "avi"),
        _ => ("application/octet-stream", "bin"),
    };
    let content_type = mime_type
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| fallback_type.to_string());
    let extension = match normalized.as_deref() {
        Some("png" | "jpg" | "jpeg" | "webp" | "mp4" | "webm" | "avi") => fallback_extension,
        _ => match content_type.as_str() {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            "video/mp4" => "mp4",
            "video/webm" => "webm",
            "video/x-msvideo" => "avi",
            _ => "bin",
        },
    };
    (content_type, extension)
}

fn decode_sdcpp_result(
    model: &str,
    result: Option<&serde_json::Value>,
) -> Result<Vec<SdcppArtifact>, RuntimeError> {
    let result = result
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| upstream_error(model, "sd.cpp job completed without a result object"))?;
    let output_format = result
        .get("output_format")
        .and_then(serde_json::Value::as_str);
    if let Some(images) = result.get("images").and_then(serde_json::Value::as_array) {
        if images.is_empty() {
            return Err(upstream_error(
                model,
                "sd.cpp job completed without output files",
            ));
        }
        let (content_type, extension) = sdcpp_media_format(output_format, None);
        let mut files = Vec::with_capacity(images.len());
        for (position, item) in images.iter().enumerate() {
            let object = item.as_object().ok_or_else(|| {
                upstream_error(model, "invalid sd.cpp image result: expected object")
            })?;
            let encoded = object
                .get("b64_json")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    upstream_error(model, "invalid sd.cpp image result: missing b64_json")
                })?;
            let index = object
                .get("index")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(position as u64);
            files.push(SdcppArtifact {
                filename: format!("image-{index}.{extension}"),
                content_type: content_type.clone(),
                bytes: decode_sdcpp_base64(model, encoded)?,
            });
        }
        return Ok(files);
    }
    if let Some(encoded) = result.get("b64_json").and_then(serde_json::Value::as_str) {
        let mime_type = result.get("mime_type").and_then(serde_json::Value::as_str);
        let (content_type, extension) = sdcpp_media_format(output_format, mime_type);
        return Ok(vec![SdcppArtifact {
            filename: format!("video-0.{extension}"),
            content_type,
            bytes: decode_sdcpp_base64(model, encoded)?,
        }]);
    }
    Err(upstream_error(
        model,
        "sd.cpp job completed without output files",
    ))
}

fn decode_sdcpp_base64(model: &str, encoded: &str) -> Result<Vec<u8>, RuntimeError> {
    BASE64_STANDARD
        .decode(encoded)
        .map_err(|error| upstream_error(model, format!("invalid base64 in sd.cpp result: {error}")))
}

fn comfyui_error_message(entry: &serde_json::Value) -> String {
    if let Some(messages) = entry
        .pointer("/status/messages")
        .and_then(serde_json::Value::as_array)
    {
        for message in messages.iter().rev() {
            let Some(parts) = message.as_array() else {
                continue;
            };
            let Some(data) = parts.get(1) else {
                continue;
            };
            if let Some(text) = data
                .get("exception_message")
                .and_then(serde_json::Value::as_str)
                .filter(|text| !text.is_empty())
            {
                return text.to_string();
            }
        }
    }
    if let Some(error) = entry
        .get("error")
        .and_then(serde_json::Value::as_str)
        .filter(|error| !error.is_empty())
    {
        return error.to_string();
    }
    "upstream ComfyUI job failed".to_string()
}

fn entry_endpoint(entry: &LoadedEntry, task: InferenceTask) -> Option<&'static str> {
    let core_task = task.core_task();
    if !entry.tasks.contains(&core_task) || !entry.protocol.supports(core_task) {
        return None;
    }
    resolve_endpoint(entry.protocol, core_task)
}

fn entry_generation_supported(
    entry: &LoadedEntry,
    protocol: Protocol,
    task: InferenceTask,
) -> bool {
    let core_task = task.core_task();
    entry.protocol == protocol
        && entry.tasks.contains(&core_task)
        && protocol.supports(core_task)
        && matches!(
            task,
            InferenceTask::ImageGeneration | InferenceTask::VideoGeneration
        )
}

fn inference_url(port: u16, path: &str) -> String {
    format!("http://{HOST}:{port}{path}")
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use modelcruise_core::engine::Protocol;
    use modelcruise_core::model::Task;
    use nix::errno::Errno;
    use nix::sys::signal::Signal;
    use nix::sys::signal::kill;
    use nix::sys::signal::killpg;
    use nix::unistd::Pid;
    use tempfile::tempdir;
    use tokio::time::Instant;

    use super::ActivityTracker;
    use super::InferenceGuard;
    use super::InferenceResponse;
    use super::InferenceTask;
    use super::ManagedProcess;
    use super::RuntimeError;
    use super::effective_idle_timeout;
    use super::inference_url;
    use super::probe_url;
    use super::resolve_endpoint;
    use super::resolve_ports;
    use super::select_port;
    use super::stop_process;

    fn process_gone(pid: u32) -> bool {
        matches!(
            kill(Pid::from_raw(pid as i32), None::<Signal>),
            Err(Errno::ESRCH)
        )
    }

    fn group_gone(pid: u32) -> bool {
        matches!(
            killpg(Pid::from_raw(pid as i32), None::<Signal>),
            Err(Errno::ESRCH)
        )
    }

    async fn read_pid_file(path: &Path) -> u32 {
        for _ in 0..250 {
            if let Ok(text) = tokio::fs::read_to_string(path).await
                && let Ok(pid) = text.trim().parse::<u32>()
            {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("pid file was not written: {}", path.display());
    }

    #[test]
    fn probe_url_targets_loopback_engine_port() {
        assert_eq!(
            probe_url(8080, "/health").unwrap().as_str(),
            "http://127.0.0.1:8080/health"
        );
        assert_eq!(
            probe_url(9000, "/v1/health?verbose=1").unwrap().as_str(),
            "http://127.0.0.1:9000/v1/health?verbose=1"
        );
    }

    #[test]
    fn probe_url_rejects_paths_that_escape_loopback() {
        let invalid_paths = [
            "@attacker.example/health",
            "//attacker.example/health",
            "health",
            "/a\\b",
            "/health\r\nHost: attacker.example",
        ];
        for path in invalid_paths {
            let error = probe_url(8080, path).unwrap_err();
            assert_eq!(
                error,
                format!("lifecycle.ready_path `{path}` must stay on loopback")
            );
        }
    }

    #[tokio::test]
    async fn stop_process_kills_sigterm_ignoring_group_child_after_grace() {
        let temp = tempdir().unwrap();
        let child_pid_file = temp.path().join("child.pid");
        let leader_pid_file = temp.path().join("leader.pid");
        let script = format!(
            "sh -c 'trap \"\" TERM; echo $$ > \"{}\"; exec sleep 30' & echo $$ > \"{}\"; exec sleep 30",
            child_pid_file.display(),
            leader_pid_file.display()
        );
        let mut command = tokio::process::Command::new("/bin/sh");
        command.args(["-c", script.as_str()]).process_group(0);
        let child = command.spawn().unwrap();
        let pid = child.id().expect("leader pid");
        let child_pid = read_pid_file(&child_pid_file).await;
        let leader_pid = read_pid_file(&leader_pid_file).await;
        assert_eq!(leader_pid, pid);
        assert_ne!(child_pid, pid);
        let process = ManagedProcess {
            child,
            pid,
            shutdown_grace_secs: 1,
        };
        let started = Instant::now();
        stop_process(process).await;
        let elapsed = started.elapsed();
        assert!(
            process_gone(child_pid),
            "group child {child_pid} survived stop_process"
        );
        assert!(
            process_gone(pid) && group_gone(pid),
            "process group {pid} survived stop_process"
        );
        assert!(
            elapsed >= Duration::from_millis(800),
            "stop_process returned before the grace period: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(2500),
            "stop_process exceeded the grace period by too much: {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn stop_process_returns_early_when_group_exits() {
        let mut command = tokio::process::Command::new("/bin/sh");
        command.args(["-c", "exec sleep 30"]).process_group(0);
        let child = command.spawn().unwrap();
        let pid = child.id().expect("leader pid");
        let process = ManagedProcess {
            child,
            pid,
            shutdown_grace_secs: 10,
        };
        let started = Instant::now();
        stop_process(process).await;
        let elapsed = started.elapsed();
        assert!(
            process_gone(pid) && group_gone(pid),
            "process group {pid} survived stop_process"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "stop_process waited for the full grace period: {elapsed:?}"
        );
    }

    #[test]
    fn inference_url_targets_endpoint_paths() {
        assert_eq!(
            inference_url(8080, "/v1/chat/completions"),
            "http://127.0.0.1:8080/v1/chat/completions"
        );
        assert_eq!(
            inference_url(8080, "/v1/embeddings"),
            "http://127.0.0.1:8080/v1/embeddings"
        );
        assert_eq!(
            inference_url(8080, "/v1/rerank"),
            "http://127.0.0.1:8080/v1/rerank"
        );
        assert_eq!(
            inference_url(8080, "/v1/audio/speech"),
            "http://127.0.0.1:8080/v1/audio/speech"
        );
        assert_eq!(
            inference_url(8080, "/v1/audio/transcriptions"),
            "http://127.0.0.1:8080/v1/audio/transcriptions"
        );
        assert_eq!(
            inference_url(8080, "/v1/images/generations"),
            "http://127.0.0.1:8080/v1/images/generations"
        );
        assert_eq!(
            inference_url(8080, "/v1/systemone"),
            "http://127.0.0.1:8080/v1/systemone"
        );
    }

    #[test]
    fn resolve_endpoint_maps_protocol_task_pairs() {
        assert_eq!(
            resolve_endpoint(Protocol::OpenaiHttp, Task::Chat),
            Some("/v1/chat/completions")
        );
        assert_eq!(
            resolve_endpoint(Protocol::OpenaiHttp, Task::Embedding),
            Some("/v1/embeddings")
        );
        assert_eq!(
            resolve_endpoint(Protocol::OpenaiHttp, Task::Rerank),
            Some("/v1/rerank")
        );
        assert_eq!(
            resolve_endpoint(Protocol::OpenaiHttp, Task::Tts),
            Some("/v1/audio/speech")
        );
        assert_eq!(
            resolve_endpoint(Protocol::OpenaiHttp, Task::Asr),
            Some("/v1/audio/transcriptions")
        );
        assert_eq!(
            resolve_endpoint(Protocol::OpenaiHttp, Task::ImageGeneration),
            Some("/v1/images/generations")
        );
        assert_eq!(
            resolve_endpoint(Protocol::ComfyuiHttp, Task::ImageGeneration),
            None
        );
        assert_eq!(
            resolve_endpoint(Protocol::ComfyuiHttp, Task::VideoGeneration),
            None
        );
        assert_eq!(
            resolve_endpoint(Protocol::SdcppHttp, Task::ImageGeneration),
            None
        );
        assert_eq!(
            resolve_endpoint(Protocol::SdcppHttp, Task::VideoGeneration),
            None
        );
        assert_eq!(
            resolve_endpoint(Protocol::SystemoneHttp, Task::Decision),
            Some("/v1/systemone")
        );
        assert_eq!(resolve_endpoint(Protocol::OpenaiHttp, Task::Decision), None);
        assert_eq!(resolve_endpoint(Protocol::SystemoneHttp, Task::Chat), None);
        assert_eq!(
            resolve_endpoint(Protocol::SystemoneHttp, Task::Embedding),
            None
        );
        assert_eq!(
            resolve_endpoint(Protocol::SystemoneHttp, Task::Rerank),
            None
        );
        assert_eq!(resolve_endpoint(Protocol::SystemoneHttp, Task::Tts), None);
        assert_eq!(resolve_endpoint(Protocol::SystemoneHttp, Task::Asr), None);
        assert_eq!(resolve_endpoint(Protocol::ComfyuiHttp, Task::Tts), None);
        assert_eq!(resolve_endpoint(Protocol::ComfyuiHttp, Task::Asr), None);
        assert_eq!(
            resolve_endpoint(Protocol::OpenaiHttp, Task::VideoGeneration),
            None
        );
        assert_eq!(
            resolve_endpoint(Protocol::SystemoneHttp, Task::ImageGeneration),
            None
        );
        assert_eq!(
            resolve_endpoint(Protocol::SystemoneHttp, Task::VideoGeneration),
            None
        );
        assert_eq!(resolve_endpoint(Protocol::Cli, Task::ImageGeneration), None);
        assert_eq!(resolve_endpoint(Protocol::Cli, Task::VideoGeneration), None);
        assert_eq!(resolve_endpoint(Protocol::Cli, Task::Tts), None);
        assert_eq!(resolve_endpoint(Protocol::Cli, Task::Asr), None);
        assert_eq!(resolve_endpoint(Protocol::ComfyuiHttp, Task::Chat), None);
        assert_eq!(resolve_endpoint(Protocol::Cli, Task::Chat), None);
    }

    #[test]
    fn inference_task_maps_core_task_and_names() {
        let cases = [
            (InferenceTask::Chat, Task::Chat, "chat"),
            (InferenceTask::Embedding, Task::Embedding, "embedding"),
            (InferenceTask::Rerank, Task::Rerank, "rerank"),
            (InferenceTask::Tts, Task::Tts, "tts"),
            (InferenceTask::Asr, Task::Asr, "asr"),
            (
                InferenceTask::ImageGeneration,
                Task::ImageGeneration,
                "image_generation",
            ),
            (
                InferenceTask::VideoGeneration,
                Task::VideoGeneration,
                "video_generation",
            ),
            (InferenceTask::Decision, Task::Decision, "decision"),
        ];
        for (task, core, name) in cases {
            assert_eq!(task.core_task(), core);
            assert_eq!(task.as_str(), name);
        }
    }

    #[test]
    fn select_port_prefers_requested_and_allocates_free_port() {
        assert_eq!(select_port(Some(12345), None).unwrap(), 12345);
        let first = select_port(None, None).unwrap();
        let second = select_port(None, Some(first)).unwrap();
        assert!(first > 0);
        assert_ne!(first, second);
    }

    #[test]
    fn resolve_ports_without_driver_prefers_port_over_engine_port() {
        assert_eq!(
            resolve_ports("model", false, Some(8000), Some(9000)).unwrap(),
            (8000, 8000)
        );
        assert_eq!(
            resolve_ports("model", false, None, Some(9000)).unwrap(),
            (9000, 9000)
        );
        assert_eq!(
            resolve_ports("model", false, Some(8000), None).unwrap(),
            (8000, 8000)
        );
        let (service, engine) = resolve_ports("model", false, None, None).unwrap();
        assert_eq!(service, engine);
        assert!(service > 0);
    }

    #[test]
    fn resolve_ports_with_driver_requires_distinct_ports() {
        let error = resolve_ports("model", true, Some(7000), Some(7000)).unwrap_err();
        match error {
            RuntimeError::Command { model, message } => {
                assert_eq!(model, "model");
                assert!(
                    message.contains("different"),
                    "unexpected message: {message}"
                );
            }
            other => panic!("expected Command error, got {other:?}"),
        }
        assert_eq!(
            resolve_ports("model", true, Some(7000), Some(8000)).unwrap(),
            (7000, 8000)
        );
        let (service, engine) = resolve_ports("model", true, Some(7000), None).unwrap();
        assert_eq!(service, 7000);
        assert_ne!(engine, service);
        let (service, engine) = resolve_ports("model", true, None, Some(8000)).unwrap();
        assert_eq!(engine, 8000);
        assert_ne!(service, engine);
        let (service, engine) = resolve_ports("model", true, None, None).unwrap();
        assert!(service > 0 && engine > 0);
        assert_ne!(service, engine);
    }

    #[test]
    fn effective_idle_timeout_treats_none_and_zero_as_disabled() {
        assert_eq!(effective_idle_timeout(None), None);
        assert_eq!(effective_idle_timeout(Some(0)), None);
        assert_eq!(
            effective_idle_timeout(Some(1)),
            Some(Duration::from_secs(1))
        );
        assert_eq!(
            effective_idle_timeout(Some(30)),
            Some(Duration::from_secs(30))
        );
    }

    #[test]
    fn activity_tracker_tracks_active_requests_and_refreshes_on_drop() {
        let tracker = Arc::new(ActivityTracker::new(Instant::now()));
        assert_eq!(tracker.active(), 0);
        let guard = tracker.clone().enter();
        assert_eq!(tracker.active(), 1);
        drop(guard);
        assert_eq!(tracker.active(), 0);
        assert!(tracker.elapsed_since_activity() < Duration::from_secs(1));
    }

    #[test]
    fn inference_guard_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<InferenceGuard>();
        assert_send::<InferenceResponse>();
    }
}
