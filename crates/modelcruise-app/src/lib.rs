mod catalog;
mod engines;
mod jobs;
mod models;
mod pull;
mod runtime;
mod sources;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use modelcruise_core::config::ValidationIssue;
use modelcruise_runtime::Runtime;
use modelcruise_sources::models::{ModelSourceClient, SourceEndpoints};
use modelcruise_store::Store;

pub use modelcruise_core::engine::EngineDefinition;
pub use modelcruise_core::lock::ModelLock;
pub use modelcruise_core::model::ModelManifest;
pub use modelcruise_core::model::Task;
pub use modelcruise_core::sources_config::SourceEntry;
pub use modelcruise_runtime::{ChatResponse, InferenceResponse};
pub use modelcruise_sources::packages::InstalledPackage;
pub use modelcruise_sources::sources::SourceSummary;

pub use crate::engines::DriverDetailResponse;
pub use crate::engines::DriverInstallResponse;
pub use crate::engines::EngineDetailResponse;
pub use crate::engines::EngineInstallResponse;
pub use crate::jobs::DEFAULT_JOB_RETENTION_SECS;
pub use crate::jobs::Job;
pub use crate::jobs::JobDownload;
pub use crate::jobs::JobFile;
pub use crate::jobs::JobStatus;
pub use crate::jobs::JobSubscription;
pub use crate::models::ModelDetail;
pub use crate::models::ModelSummary;
pub use crate::models::OpenAiModel;
pub use crate::pull::DefinitionMode;
pub use crate::pull::PullPlanDriver;
pub use crate::pull::PullPlanEngine;
pub use crate::pull::PullPlanFile;
pub use crate::pull::PullPlanResponse;
pub use crate::runtime::DriverLoadResponse;
pub use crate::runtime::ModelLoadResponse;
pub use crate::runtime::ProcessDriverSummary;
pub use crate::runtime::ProcessSummary;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AppError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Upstream(String),
    #[error("{0}")]
    Busy(String),
    #[error("{0}")]
    Unavailable(String),
    #[error("{0}")]
    Internal(String),
}

#[derive(Debug, Default, Clone)]
pub struct ServiceOptions {
    pub home: Option<PathBuf>,
    pub local_registry: Option<PathBuf>,
    pub hf_endpoint: Option<String>,
    pub modelscope_endpoint: Option<String>,
}

#[derive(Clone)]
pub struct Service {
    store: Store,
    local_registry: Option<PathBuf>,
    client: Arc<ModelSourceClient>,
    endpoints: SourceEndpoints,
    runtime: Arc<Runtime>,
    jobs: Arc<crate::jobs::JobManager>,
}

impl Service {
    pub fn open(options: ServiceOptions) -> Result<Self, AppError> {
        let home = match options.home {
            Some(path) => path,
            None => modelcruise_store::default_home()
                .map_err(|error| AppError::Internal(error.to_string()))?,
        };
        let local_registry = match options.local_registry {
            Some(path) => {
                if !path.is_dir() {
                    return Err(AppError::Invalid(format!(
                        "local registry {} is not a directory",
                        path.display()
                    )));
                }
                Some(path)
            }
            None => None,
        };
        let store = Store::open(home).map_err(|error| AppError::Internal(error.to_string()))?;
        let defaults = SourceEndpoints::default();
        let endpoints = SourceEndpoints {
            hf: options
                .hf_endpoint
                .map(|value| value.trim_end_matches('/').to_string())
                .unwrap_or(defaults.hf),
            modelscope: options
                .modelscope_endpoint
                .map(|value| value.trim_end_matches('/').to_string())
                .unwrap_or(defaults.modelscope),
        };
        let client = ModelSourceClient::new(endpoints.clone())
            .map_err(|error| AppError::Internal(error.to_string()))?;
        let runtime = Runtime::new().map_err(|error| AppError::Internal(error.to_string()))?;
        let jobs = crate::jobs::JobManager::open(store.jobs_dir().to_path_buf())?;
        Ok(Self {
            store,
            local_registry,
            client: Arc::new(client),
            endpoints,
            runtime: Arc::new(runtime),
            jobs: Arc::new(jobs),
        })
    }

    pub(crate) fn store(&self) -> &Store {
        &self.store
    }

    pub(crate) fn local_registry(&self) -> Option<&Path> {
        self.local_registry.as_deref()
    }
}

pub fn is_valid_identifier(value: &str) -> bool {
    let mut bytes = value.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if value.len() > 100 || !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes.all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
    })
}

pub(crate) fn format_issues(issues: &[ValidationIssue]) -> String {
    issues
        .iter()
        .map(|issue| format!("{}: {}", issue.path, issue.message))
        .collect::<Vec<_>>()
        .join("; ")
}
