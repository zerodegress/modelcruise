use std::path::{Path, PathBuf};

use modelcruise_core::config::{Validate, parse_toml};
use modelcruise_core::lock::{
    LockedDefinition, LockedEngineSelection, LockedModelSource, LockedPackage, ModelLock,
};
use modelcruise_core::model::ModelManifest;
use modelcruise_core::package::PackageKind;
use modelcruise_core::resolver::{Resolution, ResolveRequest, resolve};
use modelcruise_sources::models::{FetchEvent, ModelPlan, ModelSourceClient, SourceError};
use modelcruise_sources::packages::InstalledPackage;
use modelcruise_store::{BlobStore, write_atomic};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

use crate::catalog::Catalog;
use crate::engines::{
    declared_package_digest, driver_package_matches, engine_variant, package_matches,
    resolver_packages,
};
use crate::runtime::validate_model_tasks;
use crate::{AppError, Service, format_issues, is_valid_identifier};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DefinitionMode {
    #[default]
    Catalog,
    Stored,
}

#[derive(Debug, Clone, Serialize)]
pub struct PullPlanResponse {
    pub model: String,
    pub revision: Option<String>,
    pub files: Vec<PullPlanFile>,
    pub engine: PullPlanEngine,
}

#[derive(Debug, Clone, Serialize)]
pub struct PullPlanFile {
    pub path: String,
    pub size: Option<u64>,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PullPlanDriver {
    pub name: String,
    pub version: String,
    pub installed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PullPlanEngine {
    pub engine: String,
    pub engine_version: String,
    pub variant: String,
    pub package: String,
    pub package_version: String,
    pub installed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub driver: Option<PullPlanDriver>,
}

struct PullDefinition {
    manifest: ModelManifest,
    content: String,
    source: String,
    commit: Option<String>,
}

struct PreparedPull {
    resolution: Resolution,
    variant: String,
    installed: Option<InstalledPackage>,
    driver_installed: Option<InstalledPackage>,
}

struct PullTask {
    name: String,
    manifest: ModelManifest,
    definition_bytes: Vec<u8>,
    provenance_source: String,
    provenance_commit: Option<String>,
    plan: ModelPlan,
    resolution: Resolution,
    variant: String,
    installed: InstalledPackage,
    installed_driver: Option<InstalledPackage>,
    model_dir: PathBuf,
    catalog_mode: bool,
    blobs: BlobStore,
    client: ModelSourceClient,
    sender: mpsc::Sender<String>,
}

impl Service {
    pub async fn pull_dry_run(
        &self,
        name: &str,
        mode: DefinitionMode,
    ) -> Result<PullPlanResponse, AppError> {
        if !is_valid_identifier(name) {
            return Err(AppError::Invalid(format!("invalid model name `{name}`")));
        }
        let catalog = Catalog::build(self).await;
        let definition = self.pull_definition(name, mode, &catalog)?;
        let prepared = self.prepare_pull(&catalog, &definition, false)?;
        let plan = self
            .client
            .resolve(&definition.manifest.source)
            .await
            .map_err(map_source_error)?;
        let driver = prepared
            .resolution
            .driver_package
            .as_ref()
            .map(|manifest| PullPlanDriver {
                name: manifest.name.clone(),
                version: manifest.version.to_string(),
                installed: prepared.driver_installed.is_some(),
            });
        Ok(PullPlanResponse {
            model: name.to_string(),
            revision: plan.revision.clone(),
            files: plan
                .files
                .iter()
                .map(|file| PullPlanFile {
                    path: file.path.clone(),
                    size: file.size,
                    sha256: file.sha256.clone(),
                })
                .collect(),
            engine: PullPlanEngine {
                engine: definition.manifest.engine.name.clone(),
                engine_version: prepared.resolution.engine_version.clone(),
                variant: prepared.variant,
                package: prepared.resolution.engine_package.name.clone(),
                package_version: prepared.resolution.engine_package.version.to_string(),
                installed: prepared.installed.is_some(),
                driver,
            },
        })
    }

    pub async fn pull_stream(
        &self,
        name: &str,
        mode: DefinitionMode,
    ) -> Result<mpsc::Receiver<String>, AppError> {
        if !is_valid_identifier(name) {
            return Err(AppError::Invalid(format!("invalid model name `{name}`")));
        }
        let catalog = Catalog::build(self).await;
        let definition = self.pull_definition(name, mode, &catalog)?;
        let prepared = self.prepare_pull(&catalog, &definition, true)?;
        let engine_name = definition.manifest.engine.name.clone();
        let installed = prepared.installed.ok_or_else(|| {
            AppError::Conflict(format!(
                "engine `{engine_name}` is not installed; run `mc engine install {engine_name}`"
            ))
        })?;
        let installed_driver = prepared.driver_installed;
        let plan = self
            .client
            .resolve(&definition.manifest.source)
            .await
            .map_err(map_source_error)?;
        let blobs = BlobStore::open(self.store().blobs_dir())
            .map_err(|error| AppError::Internal(error.to_string()))?;
        let client = ModelSourceClient::new(self.endpoints.clone())
            .map_err(|error| AppError::Internal(error.to_string()))?;
        let (sender, receiver) = mpsc::channel::<String>(64);
        let task = PullTask {
            name: name.to_string(),
            manifest: definition.manifest,
            definition_bytes: definition.content.into_bytes(),
            provenance_source: definition.source,
            provenance_commit: definition.commit,
            plan,
            resolution: prepared.resolution,
            variant: prepared.variant,
            installed,
            installed_driver,
            model_dir: self.store().models_dir().join(name),
            catalog_mode: mode == DefinitionMode::Catalog,
            blobs,
            client,
            sender,
        };
        tokio::spawn(run_pull(task));
        Ok(receiver)
    }

    fn pull_definition(
        &self,
        name: &str,
        mode: DefinitionMode,
        catalog: &Catalog,
    ) -> Result<PullDefinition, AppError> {
        match mode {
            DefinitionMode::Catalog => {
                let model = catalog
                    .models
                    .iter()
                    .find(|model| model.manifest.name == name)
                    .ok_or_else(|| AppError::NotFound(format!("model `{name}` not found")))?;
                Ok(PullDefinition {
                    manifest: model.manifest.clone(),
                    content: model.content.clone(),
                    source: model.source.clone(),
                    commit: model.commit.clone(),
                })
            }
            DefinitionMode::Stored => {
                let path = self.store().models_dir().join(name).join("model.toml");
                let content = match std::fs::read_to_string(&path) {
                    Ok(content) => content,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        return Err(AppError::NotFound(format!(
                            "model `{name}` is not stored in models directory"
                        )));
                    }
                    Err(error) => {
                        return Err(AppError::Internal(format!(
                            "failed to read stored model definition: {error}"
                        )));
                    }
                };
                let manifest = parse_toml::<ModelManifest>(&content)
                    .map_err(|error| AppError::Invalid(error.to_string()))?;
                if manifest.name != name {
                    return Err(AppError::Invalid(format!(
                        "stored model definition is named `{}` instead of `{name}`",
                        manifest.name
                    )));
                }
                Ok(PullDefinition {
                    manifest,
                    content,
                    source: "local".to_string(),
                    commit: None,
                })
            }
        }
    }

    fn prepare_pull(
        &self,
        catalog: &Catalog,
        definition: &PullDefinition,
        require_installed: bool,
    ) -> Result<PreparedPull, AppError> {
        let engine_name = definition.manifest.engine.name.as_str();
        let engine = catalog
            .engines
            .iter()
            .find(|engine| engine.definition.name == engine_name)
            .ok_or_else(|| {
                AppError::Conflict(format!("engine definition `{engine_name}` not found"))
            })?;
        validate_model_tasks(&definition.manifest, &engine.definition)?;
        let packages = resolver_packages(catalog);
        let request = ResolveRequest::from(&definition.manifest.engine);
        let resolution = resolve(&engine.definition, &request, &packages)
            .map_err(|error| AppError::Conflict(error.to_string()))?;
        let variant = engine_variant(engine_name, &resolution)?;
        let raw_installed = modelcruise_sources::packages::find_installed_kind(
            self.store().packages_dir(),
            PackageKind::Engine,
            &resolution.engine_package.name,
            &resolution.engine_package.version,
        )
        .map_err(|error| AppError::Internal(error.to_string()))?;
        let digest_mismatch = raw_installed.as_ref().is_some_and(|package| {
            declared_package_digest(&resolution.engine_package)
                .is_some_and(|expected| !package.digest.eq_ignore_ascii_case(&expected))
        });
        let installed =
            raw_installed.filter(|package| package_matches(package, &resolution.engine_package));
        if require_installed && installed.is_none() {
            if digest_mismatch {
                return Err(AppError::Conflict(format!(
                    "installed engine package `{}` {} digest does not match declared sha256; run `mc engine install {engine_name}`",
                    resolution.engine_package.name, resolution.engine_package.version
                )));
            }
            return Err(AppError::Conflict(format!(
                "engine `{engine_name}` is not installed; run `mc engine install {engine_name}`"
            )));
        }
        let driver_installed = match &resolution.driver_package {
            Some(manifest) => {
                let raw_installed = modelcruise_sources::packages::find_installed_kind(
                    self.store().packages_dir(),
                    PackageKind::Driver,
                    &manifest.name,
                    &manifest.version,
                )
                .map_err(|error| AppError::Internal(error.to_string()))?;
                let digest_mismatch = raw_installed.as_ref().is_some_and(|package| {
                    declared_package_digest(manifest)
                        .is_some_and(|expected| !package.digest.eq_ignore_ascii_case(&expected))
                });
                let installed =
                    raw_installed.filter(|package| driver_package_matches(package, manifest));
                if require_installed && installed.is_none() {
                    if digest_mismatch {
                        return Err(AppError::Conflict(format!(
                            "installed driver package `{}` {} digest does not match declared sha256; run `mc driver install {}`",
                            manifest.name, manifest.version, manifest.name
                        )));
                    }
                    return Err(AppError::Conflict(format!(
                        "driver `{}` is not installed; run `mc driver install {}`",
                        manifest.name, manifest.name
                    )));
                }
                installed
            }
            None => None,
        };
        Ok(PreparedPull {
            resolution,
            variant,
            installed,
            driver_installed,
        })
    }
}

fn map_source_error(error: SourceError) -> AppError {
    let message = error.to_string();
    match error {
        SourceError::InvalidSource(_)
        | SourceError::UnsupportedScheme(_)
        | SourceError::NoMatchingFiles => AppError::Invalid(message),
        _ => AppError::Upstream(message),
    }
}

async fn run_pull(task: PullTask) {
    let PullTask {
        name,
        manifest,
        definition_bytes,
        provenance_source,
        provenance_commit,
        plan,
        resolution,
        variant,
        installed,
        installed_driver,
        model_dir,
        catalog_mode,
        blobs,
        client,
        sender,
    } = task;
    let (fetch_sender, mut fetch_receiver) = mpsc::channel::<FetchEvent>(64);
    let fetch_source = manifest.source.clone();
    let fetch_plan = plan.clone();
    let fetch_handle = tokio::spawn(async move {
        client
            .fetch(&fetch_source, &fetch_plan, &blobs, &fetch_sender)
            .await
    });
    let mut disconnected = false;
    while let Some(event) = fetch_receiver.recv().await {
        match serde_json::to_string(&event) {
            Ok(line) => {
                if sender.send(line).await.is_err() {
                    disconnected = true;
                    break;
                }
            }
            Err(error) => {
                send_error_line(
                    &sender,
                    &format!("failed to serialize fetch event: {error}"),
                )
                .await;
                disconnected = true;
                break;
            }
        }
    }
    if disconnected {
        fetch_handle.abort();
        let _ = fetch_handle.await;
        return;
    }
    let files = match fetch_handle.await {
        Ok(Ok(files)) => files,
        Ok(Err(error)) => {
            send_error_line(&sender, &error.to_string()).await;
            return;
        }
        Err(error) => {
            send_error_line(&sender, &format!("fetch task failed: {error}")).await;
            return;
        }
    };
    let digest = hex::encode(Sha256::digest(&definition_bytes));
    let lock = ModelLock {
        schema: 1,
        model: manifest.name.clone(),
        definition: LockedDefinition {
            source: provenance_source,
            commit: provenance_commit,
            digest: format!("sha256:{digest}"),
        },
        model_sources: vec![LockedModelSource {
            source: manifest.source.clone(),
            revision: plan.revision.clone(),
            files,
        }],
        engine: LockedEngineSelection {
            engine: manifest.engine.name.clone(),
            engine_version: resolution.engine_version.clone(),
            variant: variant.clone(),
            package: LockedPackage {
                name: resolution.engine_package.name.clone(),
                version: resolution.engine_package.version.clone(),
                digest: installed.digest.clone(),
            },
            driver: match (&resolution.driver_package, &installed_driver) {
                (Some(manifest), Some(package)) => Some(LockedPackage {
                    name: manifest.name.clone(),
                    version: manifest.version.clone(),
                    digest: package.digest.clone(),
                }),
                _ => None,
            },
        },
    };
    let issues = lock.validate();
    if !issues.is_empty() {
        send_error_line(
            &sender,
            &format!(
                "generated model lock is invalid: {}",
                format_issues(&issues)
            ),
        )
        .await;
        return;
    }
    let lock_bytes = match serde_json::to_vec_pretty(&lock) {
        Ok(bytes) => bytes,
        Err(error) => {
            send_error_line(&sender, &format!("failed to serialize model lock: {error}")).await;
            return;
        }
    };
    let definition_path = model_dir.join("model.toml");
    let lock_path = model_dir.join("model.lock.json");
    let dir_existed = model_dir.exists();
    let prior_definition = if catalog_mode {
        std::fs::read(&definition_path).ok()
    } else {
        None
    };
    if catalog_mode && let Err(error) = write_atomic(&definition_path, &definition_bytes) {
        restore_definition(&definition_path, &model_dir, prior_definition, dir_existed);
        send_error_line(
            &sender,
            &format!("failed to write model definition: {error}"),
        )
        .await;
        return;
    }
    if let Err(error) = write_atomic(&lock_path, &lock_bytes) {
        if catalog_mode {
            restore_definition(&definition_path, &model_dir, prior_definition, dir_existed);
        }
        send_error_line(&sender, &format!("failed to write model lock: {error}")).await;
        return;
    }
    let mut complete = serde_json::json!({
        "event": "complete",
        "model": name.as_str(),
        "engine": manifest.engine.name.as_str(),
        "engine_version": resolution.engine_version.as_str(),
        "variant": variant.as_str(),
        "package": resolution.engine_package.name.as_str(),
        "package_version": resolution.engine_package.version.to_string(),
    });
    if let Some(driver) = &resolution.driver_package
        && let Some(object) = complete.as_object_mut()
    {
        object.insert(
            "driver".to_string(),
            serde_json::json!({
                "name": driver.name.as_str(),
                "version": driver.version.to_string(),
            }),
        );
    }
    match serde_json::to_string(&complete) {
        Ok(line) => {
            let _ = sender.send(line).await;
        }
        Err(error) => {
            send_error_line(
                &sender,
                &format!("failed to serialize completion event: {error}"),
            )
            .await;
        }
    }
}

fn restore_definition(
    definition_path: &Path,
    model_dir: &Path,
    prior: Option<Vec<u8>>,
    dir_existed: bool,
) {
    match prior {
        Some(bytes) => {
            let _ = write_atomic(definition_path, &bytes);
        }
        None => {
            let _ = std::fs::remove_file(definition_path);
            if !dir_existed {
                let _ = std::fs::remove_dir_all(model_dir);
            }
        }
    }
}

async fn send_error_line(sender: &mpsc::Sender<String>, message: &str) {
    let value = serde_json::json!({
        "event": "error",
        "message": message,
    });
    let line = serde_json::to_string(&value)
        .unwrap_or_else(|_| "{\"event\":\"error\",\"message\":\"internal error\"}".to_string());
    let _ = sender.send(line).await;
}
