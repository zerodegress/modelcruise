use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use modelcruise_core::config::parse_toml;
use modelcruise_core::engine::Protocol;
use modelcruise_core::model::ModelManifest;
use modelcruise_core::model::Task;
use modelcruise_runtime::{
    ComfyuiJob, ComfyuiPoll, InferenceTask, LoadRequest, SdcppJob, SdcppPoll,
};
use modelcruise_store::write_atomic;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::sleep;

use crate::{AppError, Service, is_valid_identifier};

pub const DEFAULT_JOB_RETENTION_SECS: u64 = 86_400;
const JOB_POLL_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl JobStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobFile {
    pub index: u32,
    pub filename: String,
    pub content_type: String,
    pub size: u64,
    pub sha256: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub model: String,
    pub task: Task,
    pub status: JobStatus,
    pub progress: f64,
    pub created_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub retention_secs: u64,
    pub files: Vec<JobFile>,
}

#[derive(Debug, Clone)]
pub struct JobDownload {
    pub file: JobFile,
    pub bytes: Vec<u8>,
}

pub struct JobSubscription {
    pending: Option<Job>,
    receiver: Option<watch::Receiver<Job>>,
}

impl JobSubscription {
    pub async fn next(&mut self) -> Option<Job> {
        if let Some(job) = self.pending.take() {
            if job.status.is_terminal() {
                self.receiver = None;
            }
            return Some(job);
        }
        let receiver = self.receiver.as_mut()?;
        if receiver.changed().await.is_err() {
            self.receiver = None;
            return None;
        }
        let job = receiver.borrow_and_update().clone();
        if job.status.is_terminal() {
            self.receiver = None;
        }
        Some(job)
    }
}

struct SharedJob {
    job: Mutex<Job>,
    updates: watch::Sender<Job>,
    cancel: watch::Sender<bool>,
}

impl SharedJob {
    fn new(job: Job) -> Self {
        let (updates, _) = watch::channel(job.clone());
        let (cancel, _) = watch::channel(false);
        Self {
            job: Mutex::new(job),
            updates,
            cancel,
        }
    }
}

pub(crate) struct JobManager {
    dir: PathBuf,
    jobs: Mutex<HashMap<String, Arc<SharedJob>>>,
    workers: Mutex<Vec<JoinHandle<()>>>,
    sequence: AtomicU64,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn job_not_found(id: &str) -> AppError {
    AppError::NotFound(format!("job `{id}` not found"))
}

fn validate_job_id(id: &str) -> Result<(), AppError> {
    if is_valid_identifier(id) {
        Ok(())
    } else {
        Err(job_not_found(id))
    }
}

fn read_record(directory: &Path) -> Option<Job> {
    let name = directory.file_name()?.to_str()?;
    let text = std::fs::read_to_string(directory.join("job.json")).ok()?;
    let job: Job = serde_json::from_str(&text).ok()?;
    (job.id == name).then_some(job)
}

fn persist_job(path: &Path, job: &Job) -> Result<(), AppError> {
    let bytes = serde_json::to_vec_pretty(job)
        .map_err(|error| AppError::Internal(format!("failed to serialize job: {error}")))?;
    write_atomic(path, &bytes).map_err(|error| AppError::Internal(error.to_string()))
}

impl JobManager {
    pub(crate) fn open(dir: PathBuf) -> Result<Self, AppError> {
        let manager = Self {
            dir,
            jobs: Mutex::new(HashMap::new()),
            workers: Mutex::new(Vec::new()),
            sequence: AtomicU64::new(0),
        };
        let entries = match std::fs::read_dir(&manager.dir) {
            Ok(entries) => entries,
            Err(error) => {
                return Err(AppError::Internal(format!(
                    "failed to read jobs directory: {error}"
                )));
            }
        };
        let mut directories = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| {
                AppError::Internal(format!("failed to read jobs directory: {error}"))
            })?;
            let path = entry.path();
            if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                directories.push(path);
            }
        }
        directories.sort();
        for path in directories {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !is_valid_identifier(name) {
                continue;
            }
            let Some(mut job) = read_record(&path) else {
                continue;
            };
            if !job.status.is_terminal() {
                job.status = JobStatus::Failed;
                job.error = Some("job interrupted by server restart".to_string());
                job.finished_at = Some(now_secs());
                persist_job(&path.join("job.json"), &job)?;
            }
            let shared = Arc::new(SharedJob::new(job));
            lock(&manager.jobs).insert(name.to_string(), shared);
        }
        Ok(manager)
    }

    fn record_path(&self, id: &str) -> PathBuf {
        self.dir.join(id).join("job.json")
    }

    fn file_path(&self, id: &str, index: u32) -> PathBuf {
        self.dir.join(id).join("files").join(index.to_string())
    }

    fn new_job_id(&self) -> String {
        loop {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let sequence = self.sequence.fetch_add(1, Ordering::SeqCst);
            let id = format!("job-{nanos:x}-{sequence:x}");
            if !self.dir.join(&id).exists() && !lock(&self.jobs).contains_key(&id) {
                return id;
            }
        }
    }

    fn create_job(&self, job: Job) -> Result<Job, AppError> {
        if self.dir.join(&job.id).exists() {
            return Err(AppError::Internal(format!(
                "job `{}` already exists",
                job.id
            )));
        }
        persist_job(&self.record_path(&job.id), &job)?;
        let shared = Arc::new(SharedJob::new(job.clone()));
        lock(&self.jobs).insert(job.id.clone(), shared);
        Ok(job)
    }

    fn shared(&self, id: &str) -> Result<Arc<SharedJob>, AppError> {
        if let Some(shared) = lock(&self.jobs).get(id) {
            return Ok(Arc::clone(shared));
        }
        let Some(job) = read_record(&self.dir.join(id)) else {
            return Err(job_not_found(id));
        };
        let shared = Arc::new(SharedJob::new(job));
        lock(&self.jobs).insert(id.to_string(), Arc::clone(&shared));
        Ok(shared)
    }

    fn load_job(&self, id: &str) -> Result<Job, AppError> {
        let path = self.record_path(id);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(job_not_found(id));
            }
            Err(error) => {
                return Err(AppError::Internal(format!(
                    "failed to read job record for `{id}`: {error}"
                )));
            }
        };
        serde_json::from_str(&text)
            .map_err(|error| AppError::Internal(format!("invalid job record for `{id}`: {error}")))
    }

    fn list(&self) -> Result<Vec<Job>, AppError> {
        let entries = std::fs::read_dir(&self.dir).map_err(|error| {
            AppError::Internal(format!("failed to read jobs directory: {error}"))
        })?;
        let mut jobs = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| {
                AppError::Internal(format!("failed to read jobs directory: {error}"))
            })?;
            let path = entry.path();
            if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                continue;
            }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !is_valid_identifier(name) {
                continue;
            }
            if let Some(job) = read_record(&path) {
                jobs.push(job);
            }
        }
        jobs.sort_by(|left, right| {
            right
                .created_at
                .cmp(&left.created_at)
                .then_with(|| right.id.cmp(&left.id))
        });
        Ok(jobs)
    }

    fn update_active(
        &self,
        id: &str,
        update: impl FnOnce(&mut Job) -> bool,
    ) -> Result<Option<Job>, AppError> {
        let shared = self.shared(id)?;
        let mut job = lock(&shared.job);
        if job.status.is_terminal() {
            return Ok(None);
        }
        let mut candidate = job.clone();
        let changed = update(&mut candidate) && candidate != *job;
        if !changed {
            return Ok(Some(job.clone()));
        }
        persist_job(&self.record_path(id), &candidate)?;
        *job = candidate.clone();
        let _ = shared.updates.send_replace(candidate.clone());
        Ok(Some(candidate))
    }

    fn cancel(&self, id: &str) -> Result<Job, AppError> {
        let shared = self.shared(id)?;
        let mut job = lock(&shared.job);
        if job.status.is_terminal() {
            return Ok(job.clone());
        }
        job.status = JobStatus::Cancelled;
        job.finished_at = Some(now_secs());
        persist_job(&self.record_path(id), &job)?;
        let snapshot = job.clone();
        let _ = shared.updates.send_replace(snapshot.clone());
        let _ = shared.cancel.send_replace(true);
        Ok(snapshot)
    }

    fn subscribe(&self, id: &str) -> Result<JobSubscription, AppError> {
        let shared = self.shared(id)?;
        let receiver = shared.updates.subscribe();
        let current = receiver.borrow().clone();
        let receiver = if current.status.is_terminal() {
            None
        } else {
            Some(receiver)
        };
        Ok(JobSubscription {
            pending: Some(current),
            receiver,
        })
    }

    fn cancel_receiver(&self, id: &str) -> Result<watch::Receiver<bool>, AppError> {
        Ok(self.shared(id)?.cancel.subscribe())
    }

    fn register_worker(&self, handle: JoinHandle<()>) {
        lock(&self.workers).push(handle);
    }

    pub(crate) fn cancel_active(&self) {
        let shared_jobs: Vec<Arc<SharedJob>> = lock(&self.jobs).values().cloned().collect();
        for shared in shared_jobs {
            let mut job = lock(&shared.job);
            if job.status.is_terminal() {
                continue;
            }
            job.status = JobStatus::Cancelled;
            job.finished_at = Some(now_secs());
            let _ = persist_job(&self.record_path(&job.id), &job);
            let snapshot = job.clone();
            let _ = shared.updates.send_replace(snapshot);
            let _ = shared.cancel.send_replace(true);
        }
    }

    pub(crate) fn abort_workers(&self) {
        let handles = {
            let mut workers = lock(&self.workers);
            std::mem::take(&mut *workers)
        };
        for handle in handles {
            handle.abort();
        }
    }

    fn prune(&self, older_than_secs: Option<u64>) -> Result<Vec<String>, AppError> {
        if older_than_secs == Some(0) {
            return Err(AppError::Invalid(
                "older_than_secs must be greater than 0".to_string(),
            ));
        }
        let entries = std::fs::read_dir(&self.dir).map_err(|error| {
            AppError::Internal(format!("failed to read jobs directory: {error}"))
        })?;
        let mut directories = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| {
                AppError::Internal(format!("failed to read jobs directory: {error}"))
            })?;
            let path = entry.path();
            if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                continue;
            }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !is_valid_identifier(name) {
                continue;
            }
            directories.push((name.to_string(), path));
        }
        directories.sort_by(|left, right| left.0.cmp(&right.0));
        let now = now_secs();
        let mut removed = Vec::new();
        for (id, path) in directories {
            let Some(job) = read_record(&path) else {
                continue;
            };
            if job.id != id || !job.status.is_terminal() {
                continue;
            }
            let threshold = older_than_secs.unwrap_or(job.retention_secs);
            let reference = job.finished_at.unwrap_or(job.created_at);
            if now.saturating_sub(reference) < threshold {
                continue;
            }
            match std::fs::remove_dir_all(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(AppError::Internal(format!(
                        "failed to prune job `{id}`: {error}"
                    )));
                }
            }
            lock(&self.jobs).remove(&id);
            removed.push(id);
        }
        Ok(removed)
    }
}

enum GenerationPayload {
    Comfyui(serde_json::Value),
    Sdcpp(serde_json::Value),
}

struct GenerationArtifact {
    filename: String,
    content_type: String,
    bytes: Vec<u8>,
}

enum GenerationSession {
    Comfyui(ComfyuiJob),
    Sdcpp(SdcppJob),
}

enum SessionPoll {
    Running { progress: Option<f64> },
    Completed { artifacts: Vec<GenerationArtifact> },
    Failed { message: String },
    Cancelled,
}

impl GenerationSession {
    async fn poll(&self) -> Result<SessionPoll, String> {
        match self {
            Self::Comfyui(job) => match job.poll().await.map_err(|error| error.to_string())? {
                ComfyuiPoll::Running { progress } => Ok(SessionPoll::Running { progress }),
                ComfyuiPoll::Completed { files } => {
                    if files.is_empty() {
                        return Err(
                            "upstream ComfyUI job completed without output files".to_string()
                        );
                    }
                    let mut artifacts = Vec::with_capacity(files.len());
                    for file in &files {
                        let download = job
                            .download(file)
                            .await
                            .map_err(|error| error.to_string())?;
                        let content_type = normalize_content_type(
                            download.content_type.as_deref(),
                            &file.filename,
                        );
                        artifacts.push(GenerationArtifact {
                            filename: file.filename.clone(),
                            content_type,
                            bytes: download.bytes,
                        });
                    }
                    Ok(SessionPoll::Completed { artifacts })
                }
                ComfyuiPoll::Failed { message } => Ok(SessionPoll::Failed { message }),
            },
            Self::Sdcpp(job) => match job.poll().await.map_err(|error| error.to_string())? {
                SdcppPoll::Pending { progress } => Ok(SessionPoll::Running { progress }),
                SdcppPoll::Completed { files } => {
                    if files.is_empty() {
                        return Err(
                            "upstream sd.cpp job completed without output files".to_string()
                        );
                    }
                    let artifacts = files
                        .into_iter()
                        .map(|file| GenerationArtifact {
                            filename: file.filename,
                            content_type: file.content_type,
                            bytes: file.bytes,
                        })
                        .collect();
                    Ok(SessionPoll::Completed { artifacts })
                }
                SdcppPoll::Failed { message } => Ok(SessionPoll::Failed { message }),
                SdcppPoll::Cancelled => Ok(SessionPoll::Cancelled),
            },
        }
    }

    async fn cancel(&self) -> Result<(), String> {
        match self {
            Self::Comfyui(job) => job.cancel().await.map_err(|error| error.to_string()),
            Self::Sdcpp(job) => job.cancel().await.map_err(|error| error.to_string()),
        }
    }
}

impl Service {
    pub async fn submit_comfyui_generation(
        &self,
        name: &str,
        task: Task,
        body: serde_json::Value,
    ) -> Result<Job, AppError> {
        self.validate_generation_model(name, task)?;
        let object = body
            .as_object()
            .ok_or_else(|| AppError::Invalid("request body must be a JSON object".to_string()))?;
        let workflow = object
            .get("workflow")
            .filter(|value| value.is_object())
            .cloned()
            .ok_or_else(|| {
                AppError::Invalid("request body must include a `workflow` object".to_string())
            })?;
        let request = self.build_load_request(name).await?;
        if request.engine.protocol != Protocol::ComfyuiHttp {
            return Err(AppError::Conflict(format!(
                "model `{name}` uses protocol `{}` and cannot run ComfyUI workflow jobs",
                request.engine.protocol.as_str()
            )));
        }
        self.create_generation_job(name, task, request, GenerationPayload::Comfyui(workflow))
    }

    pub async fn submit_sdcpp_generation(
        &self,
        name: &str,
        task: Task,
        body: serde_json::Value,
    ) -> Result<Job, AppError> {
        self.validate_generation_model(name, task)?;
        let mut object = body
            .as_object()
            .cloned()
            .ok_or_else(|| AppError::Invalid("request body must be a JSON object".to_string()))?;
        object.remove("model");
        let request = self.build_load_request(name).await?;
        if request.engine.protocol != Protocol::SdcppHttp {
            return Err(AppError::Conflict(format!(
                "model `{name}` uses protocol `{}` and cannot run sd.cpp native jobs",
                request.engine.protocol.as_str()
            )));
        }
        self.create_generation_job(
            name,
            task,
            request,
            GenerationPayload::Sdcpp(serde_json::Value::Object(object)),
        )
    }

    fn validate_generation_model(&self, name: &str, task: Task) -> Result<(), AppError> {
        if !matches!(task, Task::ImageGeneration | Task::VideoGeneration) {
            return Err(AppError::Invalid(format!(
                "task `{}` is not a generation task",
                task.as_str()
            )));
        }
        if !is_valid_identifier(name) {
            return Err(AppError::NotFound(format!("model `{name}` not found")));
        }
        let definition_path = self.store().models_dir().join(name).join("model.toml");
        let definition_text = match std::fs::read_to_string(&definition_path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(AppError::NotFound(format!(
                    "model `{name}` is not installed"
                )));
            }
            Err(error) => {
                return Err(AppError::Internal(format!(
                    "failed to read model definition: {error}"
                )));
            }
        };
        let manifest = parse_toml::<ModelManifest>(&definition_text).map_err(|_| {
            AppError::NotFound(format!("model `{name}` is not installed correctly"))
        })?;
        if !manifest.tasks.contains(&task) {
            return Err(AppError::Invalid(format!(
                "model `{name}` does not support task `{}`",
                task.as_str()
            )));
        }
        Ok(())
    }

    fn create_generation_job(
        &self,
        name: &str,
        task: Task,
        request: LoadRequest,
        payload: GenerationPayload,
    ) -> Result<Job, AppError> {
        let retention_secs = request
            .engine
            .lifecycle
            .job_retention_secs
            .unwrap_or(DEFAULT_JOB_RETENTION_SECS);
        self.jobs.prune(None)?;
        let id = self.jobs.new_job_id();
        let job = Job {
            id: id.clone(),
            model: name.to_string(),
            task,
            status: JobStatus::Queued,
            progress: 0.0,
            created_at: now_secs(),
            started_at: None,
            finished_at: None,
            error: None,
            retention_secs,
            files: Vec::new(),
        };
        let created = self.jobs.create_job(job)?;
        let cancel = self.jobs.cancel_receiver(&id)?;
        let service = self.clone();
        let model = name.to_string();
        let handle = tokio::spawn(async move {
            service
                .run_generation_job(id, model, task, payload, request, cancel)
                .await;
        });
        self.jobs.register_worker(handle);
        Ok(created)
    }

    async fn run_generation_job(
        &self,
        id: String,
        model: String,
        task: Task,
        payload: GenerationPayload,
        request: LoadRequest,
        mut cancel: watch::Receiver<bool>,
    ) {
        let result = self
            .execute_generation_job(&id, &model, task, &payload, request, &mut cancel)
            .await;
        if let Err(message) = result
            && !*cancel.borrow()
        {
            let _ = self.fail_job(&id, message);
        }
    }

    async fn execute_generation_job(
        &self,
        id: &str,
        model: &str,
        task: Task,
        payload: &GenerationPayload,
        request: LoadRequest,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<(), String> {
        if *cancel.borrow() {
            return Ok(());
        }
        let updated = self
            .jobs
            .update_active(id, |job| {
                job.status = JobStatus::Running;
                job.started_at = Some(now_secs());
                job.progress = 0.05;
                true
            })
            .map_err(|error| error.to_string())?;
        if updated.is_none() {
            return Ok(());
        }
        self.runtime
            .load(request)
            .await
            .map_err(|error| error.to_string())?;
        if *cancel.borrow() {
            return Ok(());
        }
        let inference_task = match task {
            Task::ImageGeneration => InferenceTask::ImageGeneration,
            Task::VideoGeneration => InferenceTask::VideoGeneration,
            _ => return Err("unsupported generation task".to_string()),
        };
        let session = match payload {
            GenerationPayload::Comfyui(workflow) => GenerationSession::Comfyui(
                self.runtime
                    .start_comfyui_job(model, inference_task, workflow)
                    .await
                    .map_err(|error| error.to_string())?,
            ),
            GenerationPayload::Sdcpp(body) => GenerationSession::Sdcpp(
                self.runtime
                    .start_sdcpp_job(model, inference_task, body)
                    .await
                    .map_err(|error| error.to_string())?,
            ),
        };
        if *cancel.borrow() {
            let _ = session.cancel().await;
            return Ok(());
        }
        let updated = self
            .jobs
            .update_active(id, |job| {
                if (job.progress - 0.25).abs() < f64::EPSILON {
                    false
                } else {
                    job.progress = 0.25;
                    true
                }
            })
            .map_err(|error| error.to_string())?;
        if updated.is_none() {
            let _ = session.cancel().await;
            return Ok(());
        }
        loop {
            if *cancel.borrow() {
                let _ = session.cancel().await;
                return Ok(());
            }
            let poll_result = session.poll().await;
            if *cancel.borrow() {
                let _ = session.cancel().await;
                return Ok(());
            }
            match poll_result {
                Ok(SessionPoll::Running { progress }) => {
                    if let Some(progress) = progress {
                        let value = progress.clamp(0.0, 0.99);
                        let updated = self
                            .jobs
                            .update_active(id, |job| {
                                if job.status == JobStatus::Running
                                    && (job.progress - value).abs() > f64::EPSILON
                                {
                                    job.progress = value;
                                    true
                                } else {
                                    false
                                }
                            })
                            .map_err(|error| error.to_string())?;
                        if updated.is_none() {
                            let _ = session.cancel().await;
                            return Ok(());
                        }
                    }
                }
                Ok(SessionPoll::Completed { artifacts }) => {
                    let files = self.save_artifacts(id, &artifacts)?;
                    if *cancel.borrow() {
                        let _ = session.cancel().await;
                        return Ok(());
                    }
                    let now = now_secs();
                    let finalized = self
                        .jobs
                        .update_active(id, |job| {
                            job.status = JobStatus::Completed;
                            job.progress = 1.0;
                            job.finished_at = Some(now);
                            job.files = files;
                            true
                        })
                        .map_err(|error| error.to_string())?;
                    if finalized.is_none() {
                        let _ = session.cancel().await;
                    }
                    return Ok(());
                }
                Ok(SessionPoll::Failed { message }) => return Err(message),
                Ok(SessionPoll::Cancelled) => {
                    let _ = self.jobs.cancel(id);
                    return Ok(());
                }
                Err(message) => return Err(message),
            }
            tokio::select! {
                _ = sleep(JOB_POLL_INTERVAL) => {}
                result = cancel.changed() => {
                    if result.is_err() || *cancel.borrow() {
                        let _ = session.cancel().await;
                        return Ok(());
                    }
                }
            }
        }
    }

    fn save_artifacts(
        &self,
        id: &str,
        artifacts: &[GenerationArtifact],
    ) -> Result<Vec<JobFile>, String> {
        let mut files = Vec::new();
        for (position, artifact) in artifacts.iter().enumerate() {
            let sha256 = hex::encode(Sha256::digest(&artifact.bytes));
            let index = position as u32;
            let path = self.jobs.file_path(id, index);
            write_atomic(&path, &artifact.bytes).map_err(|error| error.to_string())?;
            files.push(JobFile {
                index,
                filename: artifact.filename.clone(),
                content_type: artifact.content_type.clone(),
                size: artifact.bytes.len() as u64,
                sha256,
                url: format!("/v1/jobs/{id}/files/{index}"),
            });
        }
        Ok(files)
    }

    fn fail_job(&self, id: &str, message: String) -> Result<(), AppError> {
        let now = now_secs();
        self.jobs.update_active(id, |job| {
            job.status = JobStatus::Failed;
            job.error = Some(message);
            job.finished_at = Some(now);
            true
        })?;
        Ok(())
    }

    pub fn list_jobs(&self) -> Result<Vec<Job>, AppError> {
        self.jobs.prune(None)?;
        self.jobs.list()
    }

    pub fn show_job(&self, id: &str) -> Result<Job, AppError> {
        validate_job_id(id)?;
        self.jobs.prune(None)?;
        self.jobs.load_job(id)
    }

    pub fn cancel_job(&self, id: &str) -> Result<Job, AppError> {
        validate_job_id(id)?;
        self.jobs.prune(None)?;
        self.jobs.cancel(id)
    }

    pub fn job_subscription(&self, id: &str) -> Result<JobSubscription, AppError> {
        validate_job_id(id)?;
        self.jobs.prune(None)?;
        self.jobs.subscribe(id)
    }

    pub async fn wait_job(&self, id: &str) -> Result<Job, AppError> {
        validate_job_id(id)?;
        self.jobs.prune(None)?;
        let mut subscription = self.jobs.subscribe(id)?;
        while let Some(job) = subscription.next().await {
            if job.status.is_terminal() {
                return Ok(job);
            }
        }
        self.jobs.load_job(id)
    }

    pub fn job_file(&self, id: &str, index: u32) -> Result<JobDownload, AppError> {
        validate_job_id(id)?;
        self.jobs.prune(None)?;
        let job = self.jobs.load_job(id)?;
        let file = job
            .files
            .into_iter()
            .find(|file| file.index == index)
            .ok_or_else(|| AppError::NotFound(format!("file {index} for job `{id}` not found")))?;
        let path = self.jobs.file_path(id, index);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(AppError::NotFound(format!(
                    "file {index} for job `{id}` not found"
                )));
            }
            Err(error) => {
                return Err(AppError::Internal(format!(
                    "failed to read artifact for job `{id}`: {error}"
                )));
            }
        };
        Ok(JobDownload { file, bytes })
    }

    pub fn prune_jobs(&self, older_than_secs: Option<u64>) -> Result<Vec<String>, AppError> {
        self.jobs.prune(older_than_secs)
    }
}

fn normalize_content_type(upstream: Option<&str>, filename: &str) -> String {
    if let Some(value) = upstream.map(str::trim).filter(|value| {
        !value.is_empty() && !value.eq_ignore_ascii_case("application/octet-stream")
    }) {
        return value.to_string();
    }
    let lower = filename.to_ascii_lowercase();
    let extension = lower.rsplit('.').next().unwrap_or("");
    let fallback = match extension {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "avi" => "video/x-msvideo",
        _ => "application/octet-stream",
    };
    fallback.to_string()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Barrier};
    use std::thread;

    use tempfile::tempdir;

    use super::*;

    fn queued_job(id: &str) -> Job {
        Job {
            id: id.to_string(),
            model: "image-model".to_string(),
            task: Task::ImageGeneration,
            status: JobStatus::Queued,
            progress: 0.0,
            created_at: now_secs(),
            started_at: None,
            finished_at: None,
            error: None,
            retention_secs: 3600,
            files: Vec::new(),
        }
    }

    fn open_manager(directory: &Path) -> JobManager {
        std::fs::create_dir_all(directory).unwrap();
        JobManager::open(directory.to_path_buf()).unwrap()
    }

    #[tokio::test]
    async fn cancelled_job_rejects_updates_and_closes_subscription() {
        let temp = tempdir().unwrap();
        let manager = open_manager(&temp.path().join("jobs"));
        let job = queued_job("job-cancel");
        manager.create_job(job.clone()).unwrap();
        let cancelled = manager.cancel("job-cancel").unwrap();
        assert_eq!(cancelled.status, JobStatus::Cancelled);

        let updated = manager
            .update_active("job-cancel", |job| {
                job.progress = 0.5;
                true
            })
            .unwrap();
        assert_eq!(updated, None);

        let stored = manager.load_job("job-cancel").unwrap();
        assert_eq!(stored.status, JobStatus::Cancelled);
        assert_eq!(stored.progress, job.progress);
        let record: Job = serde_json::from_str(
            &std::fs::read_to_string(manager.record_path("job-cancel")).unwrap(),
        )
        .unwrap();
        assert_eq!(record.status, JobStatus::Cancelled);
        assert_eq!(record.progress, job.progress);

        let mut subscription = manager.subscribe("job-cancel").unwrap();
        assert_eq!(
            subscription.next().await.map(|job| job.status),
            Some(JobStatus::Cancelled)
        );
        assert!(subscription.next().await.is_none());
    }

    #[test]
    fn concurrent_updates_and_cancel_keep_cancelled_state() {
        let temp = tempdir().unwrap();
        let manager = Arc::new(open_manager(&temp.path().join("jobs")));
        manager.create_job(queued_job("job-stress")).unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let barrier = Arc::new(Barrier::new(5));
        let mut handles = Vec::new();
        for worker in 0..4 {
            let manager = Arc::clone(&manager);
            let cancelled = Arc::clone(&cancelled);
            let barrier = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                barrier.wait();
                for iteration in 0..200 {
                    let progress = ((worker * 200 + iteration) as f64) / 1000.0;
                    if cancelled.load(Ordering::SeqCst) {
                        let updated = manager
                            .update_active("job-stress", |job| {
                                job.progress = progress;
                                true
                            })
                            .unwrap();
                        assert!(
                            updated.is_none(),
                            "update_active returned a snapshot after cancellation"
                        );
                        continue;
                    }
                    let updated = manager
                        .update_active("job-stress", |job| {
                            job.progress = progress;
                            true
                        })
                        .unwrap();
                    if let Some(job) = updated {
                        assert!(!job.status.is_terminal());
                    }
                    thread::yield_now();
                }
            }));
        }
        let cancel_manager = Arc::clone(&manager);
        let cancel_flag = Arc::clone(&cancelled);
        let cancel_barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            cancel_barrier.wait();
            for _ in 0..20 {
                let job = cancel_manager.cancel("job-stress").unwrap();
                assert_eq!(job.status, JobStatus::Cancelled);
                cancel_flag.store(true, Ordering::SeqCst);
                thread::yield_now();
            }
        }));
        for handle in handles {
            handle.join().unwrap();
        }

        let shared = manager.shared("job-stress").unwrap();
        assert_eq!(lock(&shared.job).status, JobStatus::Cancelled);
        let disk = manager.load_job("job-stress").unwrap();
        assert_eq!(disk.status, JobStatus::Cancelled);
        assert_eq!(
            read_record(&manager.dir.join("job-stress")).unwrap().status,
            JobStatus::Cancelled
        );
        let watch = shared.updates.subscribe();
        assert_eq!(watch.borrow().status, JobStatus::Cancelled);
    }

    #[tokio::test]
    async fn subscription_closes_after_terminal_update() {
        let temp = tempdir().unwrap();
        let manager = open_manager(&temp.path().join("jobs"));
        manager.create_job(queued_job("job-complete")).unwrap();
        let mut subscription = manager.subscribe("job-complete").unwrap();
        assert_eq!(
            subscription.next().await.map(|job| job.status),
            Some(JobStatus::Queued)
        );
        let updated = manager
            .update_active("job-complete", |job| {
                job.status = JobStatus::Completed;
                job.progress = 1.0;
                true
            })
            .unwrap()
            .unwrap();
        assert_eq!(updated.status, JobStatus::Completed);
        let terminal = subscription.next().await.unwrap();
        assert_eq!(terminal.status, JobStatus::Completed);
        assert!(subscription.next().await.is_none());

        let mut later = manager.subscribe("job-complete").unwrap();
        assert_eq!(
            later.next().await.map(|job| job.status),
            Some(JobStatus::Completed)
        );
        assert!(later.next().await.is_none());
    }
}
