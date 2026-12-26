use std::path::Path;

use modelcruise_core::config::{Validate, parse_toml};
use modelcruise_core::lock::ModelLock;
use modelcruise_core::model::ModelManifest;
use modelcruise_store::write_atomic;
use serde::Serialize;

use crate::catalog::Catalog;
use crate::{AppError, Service, format_issues, is_valid_identifier};

#[derive(Debug, Clone, Serialize)]
pub struct ModelSummary {
    pub name: String,
    pub engine: String,
    pub engine_version: String,
    pub variant: String,
    pub package: String,
    pub package_version: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelDetail {
    pub name: String,
    pub installed: bool,
    pub definition: ModelManifest,
    pub lock: Option<ModelLock>,
}

impl Service {
    pub fn list_models(&self) -> Result<Vec<ModelSummary>, AppError> {
        let entries = std::fs::read_dir(self.store().models_dir()).map_err(|error| {
            AppError::Internal(format!("failed to read models directory: {error}"))
        })?;
        let mut summaries = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| {
                AppError::Internal(format!("failed to read models directory: {error}"))
            })?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let directory = entry.path();
            if !directory.is_dir() || !is_valid_identifier(&name) {
                continue;
            }
            if !directory.join("model.toml").is_file()
                || !directory.join("model.lock.json").is_file()
            {
                continue;
            }
            let lock = load_lock(&directory.join("model.lock.json"), &name)?;
            summaries.push(ModelSummary {
                name,
                engine: lock.engine.engine.clone(),
                engine_version: lock.engine.engine_version.clone(),
                variant: lock.engine.variant.clone(),
                package: lock.engine.package.name.clone(),
                package_version: lock.engine.package.version.to_string(),
            });
        }
        summaries.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(summaries)
    }

    pub async fn show_model(&self, name: &str) -> Result<ModelDetail, AppError> {
        if !is_valid_identifier(name) {
            return Err(AppError::NotFound(format!("model `{name}` not found")));
        }
        let directory = self.store().models_dir().join(name);
        let definition_path = directory.join("model.toml");
        if definition_path.is_file() {
            let text = std::fs::read_to_string(&definition_path).map_err(|error| {
                AppError::Internal(format!("failed to read model definition: {error}"))
            })?;
            let definition = parse_toml::<ModelManifest>(&text).map_err(|error| {
                AppError::Internal(format!("invalid model definition: {error}"))
            })?;
            let lock_path = directory.join("model.lock.json");
            let lock = if lock_path.is_file() {
                Some(load_lock(&lock_path, name)?)
            } else {
                None
            };
            let installed = lock.is_some();
            return Ok(ModelDetail {
                name: name.to_string(),
                installed,
                definition,
                lock,
            });
        }
        let catalog = Catalog::build(self).await;
        let definition = catalog
            .models
            .into_iter()
            .find(|model| model.manifest.name == name)
            .map(|model| model.manifest)
            .ok_or_else(|| AppError::NotFound(format!("model `{name}` not found")))?;
        Ok(ModelDetail {
            name: name.to_string(),
            installed: false,
            definition,
            lock: None,
        })
    }

    pub fn create_model(&self, toml_text: &str) -> Result<String, AppError> {
        let manifest = parse_toml::<ModelManifest>(toml_text)
            .map_err(|error| AppError::Invalid(error.to_string()))?;
        let directory = self.store().models_dir().join(&manifest.name);
        write_atomic(&directory.join("model.toml"), toml_text.as_bytes())
            .map_err(|error| AppError::Internal(error.to_string()))?;
        let lock_path = directory.join("model.lock.json");
        match std::fs::remove_file(&lock_path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(AppError::Internal(format!(
                    "failed to remove stale model lock: {error}"
                )));
            }
        }
        Ok(manifest.name)
    }

    pub fn delete_model(&self, name: &str) -> Result<String, AppError> {
        if !is_valid_identifier(name) {
            return Err(AppError::NotFound(format!("model `{name}` not found")));
        }
        let directory = self.store().models_dir().join(name);
        if !directory.is_dir() {
            return Err(AppError::NotFound(format!("model `{name}` not found")));
        }
        std::fs::remove_dir_all(&directory).map_err(|error| {
            AppError::Internal(format!("failed to remove model directory: {error}"))
        })?;
        Ok(name.to_string())
    }
}

pub(crate) fn load_lock(path: &Path, name: &str) -> Result<ModelLock, AppError> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        AppError::Internal(format!(
            "failed to read model lock {}: {error}",
            path.display()
        ))
    })?;
    let lock: ModelLock = serde_json::from_str(&text).map_err(|error| {
        AppError::Internal(format!("invalid model lock {}: {error}", path.display()))
    })?;
    let issues = lock.validate();
    if !issues.is_empty() {
        return Err(AppError::Internal(format!(
            "invalid model lock {}: {}",
            path.display(),
            format_issues(&issues)
        )));
    }
    if lock.model != name {
        return Err(AppError::Internal(format!(
            "model lock {} belongs to model `{}` instead of `{name}`",
            path.display(),
            lock.model
        )));
    }
    Ok(lock)
}
