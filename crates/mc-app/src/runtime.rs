use mc_core::config::parse_toml;
use mc_core::model::ModelManifest;
use mc_runtime::{LoadRequest, RuntimeError};
use mc_store::BlobStore;
use serde::Serialize;

use crate::catalog::Catalog;
use crate::models::load_lock;
use crate::{AppError, Service, is_valid_identifier};

#[derive(Debug, Clone, Serialize)]
pub struct ModelLoadResponse {
    pub model: String,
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
}

impl Service {
    pub async fn shutdown(&self) {
        self.runtime.shutdown().await;
    }

    pub async fn load_model(&self, name: &str) -> Result<ModelLoadResponse, AppError> {
        let request = self.build_load_request(name).await?;
        let info = self
            .runtime
            .load(request)
            .await
            .map_err(|error| AppError::Unavailable(error.to_string()))?;
        Ok(ModelLoadResponse {
            model: name.to_string(),
            pid: info.pid,
            port: info.port,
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
            summaries.push(ProcessSummary {
                name: process.model,
                pid: process.pid,
                port: process.port,
                engine: lock.engine.engine,
                engine_version: lock.engine.engine_version,
                variant: lock.engine.variant,
                package: lock.engine.package.name,
                package_version: lock.engine.package.version.to_string(),
            });
        }
        summaries.sort_by(|left, right| left.name.cmp(&right.name));
        summaries
    }

    pub async fn chat(
        &self,
        name: &str,
        body: serde_json::Value,
    ) -> Result<reqwest::Response, AppError> {
        self.ensure_loaded(name).await?;
        match self.runtime.chat(name, &body).await {
            Ok(response) => Ok(response),
            Err(RuntimeError::NotLoaded { .. }) => {
                self.ensure_loaded(name).await?;
                self.runtime.chat(name, &body).await.map_err(map_chat_error)
            }
            Err(error) => Err(map_chat_error(error)),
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

    async fn build_load_request(&self, name: &str) -> Result<LoadRequest, AppError> {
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
        let engine = catalog
            .engines
            .iter()
            .find(|engine| engine.name == engine_name)
            .cloned()
            .ok_or_else(|| {
                AppError::Conflict(format!("engine definition `{engine_name}` not found"))
            })?;
        let installed = mc_sources::packages::find_installed(
            self.store().packages_dir(),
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
        if !blobs.contains(digest) {
            return Err(AppError::Conflict(format!(
                "model `{name}` file `{}` is missing from the blob store; run `mc pull {name}`",
                primary.path
            )));
        }
        let model_primary = blobs.path_for(digest);
        Ok(LoadRequest {
            model: name.to_string(),
            engine,
            engine_config: manifest.engine.config.clone(),
            engine_bin,
            model_primary,
            logs_dir: self.store().logs_dir().to_path_buf(),
            port: None,
        })
    }
}

fn map_chat_error(error: RuntimeError) -> AppError {
    let message = error.to_string();
    match error {
        RuntimeError::Upstream { .. } => AppError::Upstream(message),
        _ => AppError::Unavailable(message),
    }
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}
