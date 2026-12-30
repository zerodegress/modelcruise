use std::path::Path;

use modelcruise_core::config::parse_toml;
use modelcruise_core::engine::{ConfigTemplate, EngineDefinition};
use modelcruise_core::model::{ModelManifest, Task};
use modelcruise_core::package::{PackageKind, Wrap};
use modelcruise_runtime::{
    DriverLoadRequest, InferenceResponse, InferenceTask, LoadRequest, RuntimeError, TemplateSource,
};
use modelcruise_store::{BlobStore, StoreError};
use semver::VersionReq;
use serde::Serialize;

use crate::catalog::Catalog;
use crate::models::load_lock;
use crate::{AppError, Service, is_valid_identifier};

enum InferencePayload<'a> {
    Json(&'a serde_json::Value),
    Multipart {
        content_type: &'a str,
        body: &'a [u8],
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct DriverLoadResponse {
    pub name: String,
    pub version: String,
    pub pid: u32,
    pub port: u16,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelLoadResponse {
    pub model: String,
    pub pid: u32,
    pub port: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub driver: Option<DriverLoadResponse>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProcessDriverSummary {
    pub name: String,
    pub version: String,
    pub pid: u32,
    pub port: u16,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProcessSummary {
    pub name: String,
    pub pid: u32,
    pub port: u16,
    pub engine: String,
    pub engine_version: String,
    pub variant: String,
    pub package: String,
    pub package_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub driver: Option<ProcessDriverSummary>,
}

impl Service {
    pub async fn shutdown(&self) {
        self.jobs.cancel_active();
        self.runtime.shutdown().await;
        self.jobs.abort_workers();
    }

    pub async fn load_model(&self, name: &str) -> Result<ModelLoadResponse, AppError> {
        let request = self.build_load_request(name).await?;
        let lock_path = self.store().models_dir().join(name).join("model.lock.json");
        let lock = load_lock(&lock_path, name)?;
        let info = self
            .runtime
            .load(request)
            .await
            .map_err(|error| AppError::Unavailable(error.to_string()))?;
        let driver = match (lock.engine.driver, info.driver) {
            (Some(locked_driver), Some(process_driver)) => Some(DriverLoadResponse {
                name: locked_driver.name,
                version: locked_driver.version.to_string(),
                pid: process_driver.pid,
                port: process_driver.port,
            }),
            (None, None) => None,
            _ => {
                return Err(AppError::Internal(format!(
                    "driver process state for model `{name}` is inconsistent"
                )));
            }
        };
        Ok(ModelLoadResponse {
            model: name.to_string(),
            pid: info.pid,
            port: info.port,
            driver,
        })
    }

    pub async fn unload_model(&self, name: &str) -> Result<(), AppError> {
        if !is_valid_identifier(name) {
            return Err(AppError::NotFound(format!("model `{name}` not found")));
        }
        match self.runtime.unload(name).await {
            Ok(()) => Ok(()),
            Err(RuntimeError::NotLoaded { .. }) => {
                Err(AppError::NotFound(format!("model `{name}` is not loaded")))
            }
            Err(error) => Err(AppError::Unavailable(error.to_string())),
        }
    }

    pub async fn ps(&self) -> Vec<ProcessSummary> {
        let mut summaries = Vec::new();
        for process in self.runtime.list().await {
            if !is_valid_identifier(&process.model) {
                continue;
            }
            let lock_path = self
                .store()
                .models_dir()
                .join(&process.model)
                .join("model.lock.json");
            let Ok(lock) = load_lock(&lock_path, &process.model) else {
                continue;
            };
            let driver = match (lock.engine.driver, process.driver) {
                (Some(locked_driver), Some(process_driver)) => Some(ProcessDriverSummary {
                    name: locked_driver.name,
                    version: locked_driver.version.to_string(),
                    pid: process_driver.pid,
                    port: process_driver.port,
                }),
                _ => None,
            };
            summaries.push(ProcessSummary {
                name: process.model,
                pid: process.pid,
                port: process.port,
                engine: lock.engine.engine,
                engine_version: lock.engine.engine_version,
                variant: lock.engine.variant,
                package: lock.engine.package.name,
                package_version: lock.engine.package.version.to_string(),
                driver,
            });
        }
        summaries.sort_by(|left, right| left.name.cmp(&right.name));
        summaries
    }

    pub async fn chat(
        &self,
        name: &str,
        body: serde_json::Value,
    ) -> Result<InferenceResponse, AppError> {
        self.infer_task(name, Task::Chat, InferencePayload::Json(&body))
            .await
    }

    pub async fn embed(
        &self,
        name: &str,
        body: serde_json::Value,
    ) -> Result<InferenceResponse, AppError> {
        self.infer_task(name, Task::Embedding, InferencePayload::Json(&body))
            .await
    }

    pub async fn rerank(
        &self,
        name: &str,
        body: serde_json::Value,
    ) -> Result<InferenceResponse, AppError> {
        self.infer_task(name, Task::Rerank, InferencePayload::Json(&body))
            .await
    }

    pub async fn tts(
        &self,
        name: &str,
        body: serde_json::Value,
    ) -> Result<InferenceResponse, AppError> {
        self.infer_task(name, Task::Tts, InferencePayload::Json(&body))
            .await
    }

    pub async fn asr(
        &self,
        name: &str,
        content_type: &str,
        body: &[u8],
    ) -> Result<InferenceResponse, AppError> {
        self.infer_task(
            name,
            Task::Asr,
            InferencePayload::Multipart { content_type, body },
        )
        .await
    }

    pub async fn image(
        &self,
        name: &str,
        body: serde_json::Value,
    ) -> Result<InferenceResponse, AppError> {
        self.infer_task(name, Task::ImageGeneration, InferencePayload::Json(&body))
            .await
    }

    pub async fn decide(
        &self,
        name: &str,
        body: serde_json::Value,
    ) -> Result<InferenceResponse, AppError> {
        self.infer_task(name, Task::Decision, InferencePayload::Json(&body))
            .await
    }

    async fn infer_task(
        &self,
        name: &str,
        task: Task,
        payload: InferencePayload<'_>,
    ) -> Result<InferenceResponse, AppError> {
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
        let inference_task = match task {
            Task::Chat => InferenceTask::Chat,
            Task::Embedding => InferenceTask::Embedding,
            Task::Rerank => InferenceTask::Rerank,
            Task::Tts => InferenceTask::Tts,
            Task::Asr => InferenceTask::Asr,
            Task::ImageGeneration => InferenceTask::ImageGeneration,
            Task::Decision => InferenceTask::Decision,
            other => {
                return Err(AppError::Invalid(format!(
                    "model `{name}` does not support task `{}`",
                    other.as_str()
                )));
            }
        };
        self.ensure_loaded(name).await?;
        match self.infer_payload(name, inference_task, &payload).await {
            Ok(response) => Ok(response),
            Err(RuntimeError::NotLoaded { .. }) => {
                self.ensure_loaded(name).await?;
                self.infer_payload(name, inference_task, &payload)
                    .await
                    .map_err(map_inference_error)
            }
            Err(error) => Err(map_inference_error(error)),
        }
    }

    async fn infer_payload(
        &self,
        name: &str,
        task: InferenceTask,
        payload: &InferencePayload<'_>,
    ) -> Result<InferenceResponse, RuntimeError> {
        match payload {
            InferencePayload::Json(body) => self.runtime.infer(name, task, body).await,
            InferencePayload::Multipart { content_type, body } => {
                self.runtime
                    .infer_multipart(name, task, content_type, body)
                    .await
            }
        }
    }

    async fn ensure_loaded(&self, name: &str) -> Result<(), AppError> {
        let request = self.build_load_request(name).await?;
        self.runtime
            .load(request)
            .await
            .map_err(|error| AppError::Unavailable(error.to_string()))?;
        Ok(())
    }

    pub(crate) async fn build_load_request(&self, name: &str) -> Result<LoadRequest, AppError> {
        if !is_valid_identifier(name) {
            return Err(AppError::NotFound(format!("model `{name}` not found")));
        }
        let model_dir = self.store().models_dir().join(name);
        let definition_path = model_dir.join("model.toml");
        let lock_path = model_dir.join("model.lock.json");
        if !definition_path.is_file() || !lock_path.is_file() {
            return Err(AppError::NotFound(format!(
                "model `{name}` is not installed"
            )));
        }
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
        let lock = load_lock(&lock_path, name).map_err(|_| {
            AppError::NotFound(format!("model `{name}` is not installed correctly"))
        })?;
        let catalog = Catalog::build(self).await;
        let engine_name = lock.engine.engine.clone();
        let catalog_engine = catalog
            .engines
            .iter()
            .find(|engine| engine.definition.name == engine_name)
            .cloned()
            .ok_or_else(|| {
                AppError::Conflict(format!("engine definition `{engine_name}` not found"))
            })?;
        let registry_root = catalog_engine.registry_root;
        let engine = catalog_engine.definition;
        validate_model_tasks(&manifest, &engine)?;
        let engine_driver = engine.driver.as_ref();
        let lock_driver = lock.engine.driver.as_ref();
        match (engine_driver, lock_driver) {
            (Some(_), None) => {
                return Err(AppError::Conflict(format!(
                    "engine `{engine_name}` requires a driver; run `mc pull {name}`"
                )));
            }
            (None, Some(_)) => {
                return Err(AppError::Conflict(format!(
                    "model `{name}` lock has a driver but engine `{engine_name}` does not require one; run `mc pull {name}`"
                )));
            }
            _ => {}
        }
        if let (Some(requirement), Some(locked_driver)) = (engine_driver, lock_driver) {
            if requirement.name != locked_driver.name {
                return Err(AppError::Conflict(format!(
                    "driver `{}` in the model lock does not match engine `{engine_name}` requirement `{}`; run `mc pull {name}`",
                    locked_driver.name, requirement.name
                )));
            }
            if let Some(literal) = requirement.version.as_deref() {
                let requirement_version = parse_version_requirement(literal)?;
                if !requirement_version.matches(&locked_driver.version) {
                    return Err(AppError::Conflict(format!(
                        "driver `{}` version {} does not satisfy engine `{engine_name}` requirement `{literal}`; run `mc pull {name}`",
                        locked_driver.name, locked_driver.version
                    )));
                }
            }
        }
        let installed = modelcruise_sources::packages::find_installed_kind(
            self.store().packages_dir(),
            PackageKind::Engine,
            &lock.engine.package.name,
            &lock.engine.package.version,
        )
        .map_err(|error| AppError::Internal(error.to_string()))?;
        let installed = match installed {
            Some(package) if package.digest == lock.engine.package.digest => package,
            Some(_) => {
                return Err(AppError::Conflict(format!(
                    "installed engine package `{}` does not match the model lock; run `mc engine install {engine_name}`",
                    lock.engine.package.name
                )));
            }
            None => {
                return Err(AppError::Conflict(format!(
                    "engine `{engine_name}` is not installed; run `mc engine install {engine_name}`"
                )));
            }
        };
        let engine_bin = installed.entrypoint_path().map_err(|error| {
            AppError::Conflict(format!(
                "engine `{engine_name}` is not runnable: {error}; run `mc engine install {engine_name}`"
            ))
        })?;
        let primary = lock
            .model_sources
            .iter()
            .flat_map(|source| source.files.iter())
            .find(|file| file.path.to_ascii_lowercase().ends_with(".gguf"))
            .or_else(|| {
                lock.model_sources
                    .iter()
                    .flat_map(|source| source.files.iter())
                    .next()
            })
            .ok_or_else(|| {
                AppError::Conflict(format!(
                    "model `{name}` has no locked files; run `mc pull {name}`"
                ))
            })?;
        let digest = primary
            .digest
            .strip_prefix("sha256:")
            .filter(|value| is_sha256_hex(value))
            .ok_or_else(|| {
                AppError::Conflict(format!(
                    "model `{name}` file `{}` has an invalid digest in the lock; run `mc pull {name}`",
                    primary.path
                ))
            })?;
        let blobs = BlobStore::open(self.store().blobs_dir())
            .map_err(|error| AppError::Internal(error.to_string()))?;
        match blobs.verify(digest) {
            Ok(Some(_)) => {}
            Ok(None) => {
                return Err(AppError::Conflict(format!(
                    "model `{name}` file `{}` is missing from the blob store; run `mc pull {name}`",
                    primary.path
                )));
            }
            Err(StoreError::DigestMismatch {
                expected, actual, ..
            }) => {
                return Err(AppError::Conflict(format!(
                    "model `{name}` file `{}` failed blob verification: expected sha256 {expected}, got {actual}; run `mc pull {name}`",
                    primary.path
                )));
            }
            Err(error) => return Err(AppError::Internal(error.to_string())),
        }
        let model_primary = blobs.path_for(digest);
        let driver_request = if let (Some(_), Some(locked_driver)) = (engine_driver, lock_driver) {
            let driver_name = locked_driver.name.as_str();
            let driver_package = modelcruise_sources::packages::find_installed_kind(
                self.store().packages_dir(),
                PackageKind::Driver,
                &locked_driver.name,
                &locked_driver.version,
            )
            .map_err(|error| AppError::Internal(error.to_string()))?;
            let driver_package = match driver_package {
                Some(package) if package.digest == locked_driver.digest => package,
                Some(_) => {
                    return Err(AppError::Conflict(format!(
                        "installed driver package `{driver_name}` does not match the model lock; run `mc driver install {driver_name}`"
                    )));
                }
                None => {
                    return Err(AppError::Conflict(format!(
                        "driver `{driver_name}` is not installed; run `mc driver install {driver_name}`"
                    )));
                }
            };
            let wraps_engine = driver_package.wraps.iter().any(|wrap| {
                wrap.engine == engine_name
                    && wrap_accepts(&engine, wrap, &lock.engine.engine_version)
            });
            if !wraps_engine {
                return Err(AppError::Conflict(format!(
                    "driver `{driver_name}` does not wrap engine `{engine_name}` {}; run `mc driver install {driver_name}`",
                    lock.engine.engine_version
                )));
            }
            if driver_package.protocol != Some(engine.protocol) {
                return Err(AppError::Conflict(format!(
                    "driver `{driver_name}` protocol does not match engine `{engine_name}` protocol `{}`; run `mc driver install {driver_name}`",
                    engine.protocol.as_str()
                )));
            }
            let entrypoint = driver_package.entrypoint_path().map_err(|error| {
                AppError::Conflict(format!(
                    "driver `{driver_name}` is not runnable: {error}; run `mc driver install {driver_name}`"
                ))
            })?;
            let template_target = driver_package.template_target.clone();
            let template = match driver_package.read_template() {
                Ok(Some(content)) => {
                    let target = template_target.ok_or_else(|| {
                        AppError::Conflict(format!(
                            "driver `{driver_name}` config template is not readable: missing target"
                        ))
                    })?;
                    Some(TemplateSource { target, content })
                }
                Ok(None) => None,
                Err(error) => {
                    return Err(AppError::Conflict(format!(
                        "driver `{driver_name}` config template is not readable: {error}"
                    )));
                }
            };
            Some(DriverLoadRequest {
                name: locked_driver.name.clone(),
                entrypoint,
                args: driver_package.args.clone(),
                env: driver_package.env.clone(),
                ready_path: driver_package.lifecycle.ready_path.clone(),
                ready_timeout_secs: driver_package.lifecycle.ready_timeout_secs,
                shutdown_grace_secs: driver_package.lifecycle.shutdown_grace_secs,
                template,
            })
        } else {
            None
        };
        let engine_template = match &engine.template {
            Some(template) => Some(read_engine_template(
                &registry_root,
                &engine_name,
                template,
            )?),
            None => None,
        };
        Ok(LoadRequest {
            model: name.to_string(),
            engine,
            engine_config: manifest.engine.config.clone(),
            engine_bin,
            model_primary,
            logs_dir: self.store().logs_dir().to_path_buf(),
            run_dir: self.store().run_dir().to_path_buf(),
            port: None,
            engine_port: None,
            engine_template,
            driver: driver_request,
        })
    }
}

pub(crate) fn validate_model_tasks(
    manifest: &ModelManifest,
    engine: &EngineDefinition,
) -> Result<(), AppError> {
    for task in &manifest.tasks {
        if !engine.tasks.contains(task) {
            return Err(AppError::Conflict(format!(
                "model `{}` task `{}` is not supported by engine `{}`",
                manifest.name,
                task.as_str(),
                engine.name
            )));
        }
        if !engine.protocol.supports(*task) {
            return Err(AppError::Conflict(format!(
                "engine `{}` protocol `{}` does not support task `{}`",
                engine.name,
                engine.protocol.as_str(),
                task.as_str()
            )));
        }
    }
    Ok(())
}

fn map_inference_error(error: RuntimeError) -> AppError {
    let message = error.to_string();
    match error {
        RuntimeError::Busy { .. } => AppError::Busy(message),
        RuntimeError::Upstream { .. } => AppError::Upstream(message),
        RuntimeError::TaskUnsupported { .. } => AppError::Conflict(message),
        _ => AppError::Unavailable(message),
    }
}

fn parse_version_requirement(literal: &str) -> Result<VersionReq, AppError> {
    VersionReq::parse(literal).map_err(|error| {
        AppError::Conflict(format!("invalid version requirement `{literal}`: {error}"))
    })
}

fn wrap_accepts(engine: &EngineDefinition, wrap: &Wrap, engine_version: &str) -> bool {
    let Ok(version) = engine.version_scheme.parse_version(engine_version) else {
        return false;
    };
    let Ok(requirement) = engine.version_scheme.parse_requirement(&wrap.version) else {
        return false;
    };
    requirement.matches(&version)
}

fn read_engine_template(
    registry_root: &Path,
    engine_name: &str,
    template: &ConfigTemplate,
) -> Result<TemplateSource, AppError> {
    let message = |detail: String| {
        AppError::Conflict(format!(
            "engine `{engine_name}` config template `{}` is not readable: {detail}",
            template.file
        ))
    };
    let directory = registry_root.join("engines").join(engine_name);
    let directory_canonical =
        std::fs::canonicalize(&directory).map_err(|error| message(error.to_string()))?;
    let source = directory.join(&template.file);
    let source_canonical =
        std::fs::canonicalize(&source).map_err(|error| message(error.to_string()))?;
    if !source_canonical.starts_with(&directory_canonical) {
        return Err(message("template escapes the engine directory".to_string()));
    }
    let metadata =
        std::fs::metadata(&source_canonical).map_err(|error| message(error.to_string()))?;
    if !metadata.is_file() {
        return Err(message("template is not a regular file".to_string()));
    }
    let content =
        std::fs::read_to_string(&source_canonical).map_err(|error| message(error.to_string()))?;
    Ok(TemplateSource {
        target: template.target.clone(),
        content,
    })
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}
