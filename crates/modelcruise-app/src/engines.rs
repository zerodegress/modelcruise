use modelcruise_core::package::{PackageKind, PackageManifest};
use modelcruise_core::resolver::{ResolveRequest, resolve};
use modelcruise_sources::packages::PackagesError;
use semver::VersionReq;
use serde::Serialize;

use crate::catalog::Catalog;
use crate::models::load_lock;
use crate::{AppError, EngineDefinition, InstalledPackage, Service, is_valid_identifier};

#[derive(Debug, Clone, Serialize)]
pub struct EngineDetailResponse {
    pub engine: EngineDefinition,
    pub installed: Vec<InstalledPackage>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EngineInstallResponse {
    pub engine: String,
    pub engine_version: String,
    pub already_installed: bool,
    pub package: InstalledPackage,
}

#[derive(Debug, Clone, Serialize)]
pub struct DriverInstallResponse {
    pub driver: String,
    pub already_installed: bool,
    pub package: InstalledPackage,
}

#[derive(Debug, Clone, Serialize)]
pub struct DriverDetailResponse {
    pub driver: String,
    pub installed: Vec<InstalledPackage>,
}

pub(crate) fn resolver_packages(catalog: &Catalog) -> Vec<PackageManifest> {
    catalog
        .packages
        .iter()
        .map(|package| package.manifest.clone())
        .collect()
}

pub(crate) fn engine_variant(
    engine_name: &str,
    resolution: &modelcruise_core::resolver::Resolution,
) -> Result<String, AppError> {
    resolution.engine_package.variant.clone().ok_or_else(|| {
        AppError::Conflict(format!(
            "engine package `{}` has no variant (engine `{engine_name}`)",
            resolution.engine_package.name
        ))
    })
}

pub(crate) fn declared_package_digest(manifest: &PackageManifest) -> Option<String> {
    manifest
        .source
        .sha256
        .as_ref()
        .map(|sha| format!("sha256:{}", sha.to_ascii_lowercase()))
}

pub(crate) fn package_matches(installed: &InstalledPackage, manifest: &PackageManifest) -> bool {
    installed.kind == PackageKind::Engine
        && manifest.kind == PackageKind::Engine
        && installed.variant == manifest.variant
        && installed.provides == manifest.provides
        && installed.entrypoint == manifest.entrypoint
        && declared_package_digest(manifest)
            .is_none_or(|expected| installed.digest.eq_ignore_ascii_case(&expected))
}

pub(crate) fn driver_package_matches(
    installed: &InstalledPackage,
    manifest: &PackageManifest,
) -> bool {
    installed.kind == PackageKind::Driver
        && manifest.kind == PackageKind::Driver
        && installed.variant == manifest.variant
        && installed.provides == manifest.provides
        && installed.protocol == manifest.protocol
        && installed.wraps == manifest.wraps
        && installed.entrypoint == manifest.entrypoint
        && installed.args == manifest.args
        && installed.env == manifest.env
        && installed.lifecycle == manifest.lifecycle
        && installed.template_target
            == manifest
                .template
                .as_ref()
                .map(|template| template.target.clone())
        && declared_package_digest(manifest)
            .is_none_or(|expected| installed.digest.eq_ignore_ascii_case(&expected))
}

impl Service {
    pub async fn install_engine(
        &self,
        engine_name: &str,
        variant: Option<String>,
        version: Option<String>,
    ) -> Result<EngineInstallResponse, AppError> {
        if !is_valid_identifier(engine_name) {
            return Err(AppError::NotFound(format!(
                "engine `{engine_name}` not found"
            )));
        }
        let catalog = Catalog::build(self).await;
        let engine = catalog
            .engines
            .iter()
            .find(|engine| engine.definition.name == engine_name)
            .ok_or_else(|| AppError::NotFound(format!("engine `{engine_name}` not found")))?;
        let packages = resolver_packages(&catalog);
        let request = ResolveRequest {
            engine: engine_name.to_string(),
            version,
            variant,
        };
        let resolution = resolve(&engine.definition, &request, &packages)
            .map_err(|error| AppError::Conflict(error.to_string()))?;
        engine_variant(engine_name, &resolution)?;
        let registry_root = catalog
            .packages
            .iter()
            .find(|package| package.manifest == resolution.engine_package)
            .map(|package| package.registry_root.clone())
            .ok_or_else(|| {
                let available = catalog
                    .packages
                    .iter()
                    .map(|package| format!("{} from {}", package.manifest.name, package.source))
                    .collect::<Vec<_>>()
                    .join(", ");
                AppError::Internal(format!(
                    "resolved engine package `{}` is not present in the catalog (available: {available})",
                    resolution.engine_package.name
                ))
            })?;
        let result = modelcruise_sources::packages::install_package(
            &resolution.engine_package,
            &registry_root,
            self.store().packages_dir(),
        )
        .await
        .map_err(map_packages_error)?;
        Ok(EngineInstallResponse {
            engine: engine_name.to_string(),
            engine_version: resolution.engine_version,
            already_installed: result.already_installed,
            package: result.package,
        })
    }

    pub async fn engine_detail(&self, engine_name: &str) -> Result<EngineDetailResponse, AppError> {
        if !is_valid_identifier(engine_name) {
            return Err(AppError::NotFound(format!(
                "engine `{engine_name}` not found"
            )));
        }
        let catalog = Catalog::build(self).await;
        let engine = catalog
            .engines
            .into_iter()
            .find(|engine| engine.definition.name == engine_name)
            .map(|engine| engine.definition)
            .ok_or_else(|| AppError::NotFound(format!("engine `{engine_name}` not found")))?;
        let installed = self
            .list_installed_engines()?
            .into_iter()
            .filter(|package| {
                package
                    .provides
                    .iter()
                    .any(|provide| provide.engine == engine_name)
            })
            .collect();
        Ok(EngineDetailResponse { engine, installed })
    }

    pub async fn install_driver(
        &self,
        name: &str,
        version: Option<String>,
    ) -> Result<DriverInstallResponse, AppError> {
        if !is_valid_identifier(name) {
            return Err(AppError::NotFound(format!("driver `{name}` not found")));
        }
        let catalog = Catalog::build(self).await;
        let mut candidates = catalog
            .packages
            .iter()
            .filter(|package| {
                package.manifest.kind == PackageKind::Driver && package.manifest.name == name
            })
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return Err(AppError::NotFound(format!("driver `{name}` not found")));
        }
        if let Some(literal) = version.as_deref() {
            let requirement = parse_version_requirement(literal)?;
            candidates.retain(|package| requirement.matches(&package.manifest.version));
            if candidates.is_empty() {
                return Err(AppError::Conflict(format!(
                    "no driver package `{name}` matches the requested version"
                )));
            }
        }
        let selected = match candidates
            .iter()
            .copied()
            .max_by(|left, right| left.manifest.version.cmp(&right.manifest.version))
        {
            Some(package) => package,
            None => return Err(AppError::NotFound(format!("driver `{name}` not found"))),
        };
        let result = modelcruise_sources::packages::install_package(
            &selected.manifest,
            &selected.registry_root,
            self.store().packages_dir(),
        )
        .await
        .map_err(map_packages_error)?;
        Ok(DriverInstallResponse {
            driver: name.to_string(),
            already_installed: result.already_installed,
            package: result.package,
        })
    }

    pub async fn driver_detail(&self, name: &str) -> Result<DriverDetailResponse, AppError> {
        if !is_valid_identifier(name) {
            return Err(AppError::NotFound(format!("driver `{name}` not found")));
        }
        let catalog = Catalog::build(self).await;
        let in_catalog = catalog.packages.iter().any(|package| {
            package.manifest.kind == PackageKind::Driver && package.manifest.name == name
        });
        let installed = self
            .list_installed_drivers()?
            .into_iter()
            .filter(|package| package.name == name)
            .collect::<Vec<_>>();
        if !in_catalog && installed.is_empty() {
            return Err(AppError::NotFound(format!("driver `{name}` not found")));
        }
        Ok(DriverDetailResponse {
            driver: name.to_string(),
            installed,
        })
    }

    pub fn list_installed_engines(&self) -> Result<Vec<InstalledPackage>, AppError> {
        Ok(self
            .list_packages()?
            .into_iter()
            .filter(|package| package.kind == PackageKind::Engine)
            .collect())
    }

    pub fn list_installed_drivers(&self) -> Result<Vec<InstalledPackage>, AppError> {
        Ok(self
            .list_packages()?
            .into_iter()
            .filter(|package| package.kind == PackageKind::Driver)
            .collect())
    }

    pub fn list_packages(&self) -> Result<Vec<InstalledPackage>, AppError> {
        modelcruise_sources::packages::list_installed(self.store().packages_dir())
            .map_err(|error| AppError::Internal(error.to_string()))
    }

    pub async fn remove_package(
        &self,
        kind: &str,
        name: &str,
        version: &str,
    ) -> Result<InstalledPackage, AppError> {
        let not_found =
            || AppError::NotFound(format!("package `{kind}/{name}/{version}` not found"));
        let package_kind = match kind {
            "engine" => PackageKind::Engine,
            "driver" => PackageKind::Driver,
            _ => return Err(not_found()),
        };
        if !is_valid_identifier(name) {
            return Err(not_found());
        }
        let parsed_version = match semver::Version::parse(version) {
            Ok(parsed) => parsed,
            Err(_) => return Err(not_found()),
        };
        let entries = std::fs::read_dir(self.store().models_dir()).map_err(|error| {
            AppError::Internal(format!("failed to read models directory: {error}"))
        })?;
        let mut directories = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| {
                AppError::Internal(format!("failed to read models directory: {error}"))
            })?;
            let path = entry.path();
            if path.is_dir() {
                directories.push(path);
            }
        }
        directories.sort();
        for directory in directories {
            let Some(model_name) = directory
                .file_name()
                .and_then(|value| value.to_str())
                .map(str::to_string)
            else {
                continue;
            };
            if !is_valid_identifier(&model_name) {
                continue;
            }
            let lock_path = directory.join("model.lock.json");
            let Ok(lock) = load_lock(&lock_path, &model_name) else {
                continue;
            };
            let references = match package_kind {
                PackageKind::Engine => {
                    lock.engine.package.name == name
                        && lock.engine.package.version == parsed_version
                }
                PackageKind::Driver => match &lock.engine.driver {
                    Some(driver) => driver.name == name && driver.version == parsed_version,
                    None => false,
                },
            };
            if references {
                return Err(AppError::Conflict(format!(
                    "package `{kind}/{name}/{version}` is required by model `{}`",
                    lock.model
                )));
            }
        }
        match modelcruise_sources::packages::remove_installed(
            self.store().packages_dir(),
            package_kind,
            name,
            &parsed_version,
        ) {
            Ok(package) => Ok(package),
            Err(modelcruise_sources::packages::PackagesError::NotInstalled { .. }) => {
                Err(AppError::NotFound(format!(
                    "package `{kind}/{name}/{version}` is not installed"
                )))
            }
            Err(error) => Err(AppError::Internal(error.to_string())),
        }
    }
}

fn parse_version_requirement(literal: &str) -> Result<VersionReq, AppError> {
    if literal.trim().is_empty() {
        return Err(AppError::Conflict(format!(
            "invalid version requirement `{literal}`: requirement is empty"
        )));
    }
    VersionReq::parse(literal).map_err(|error| {
        AppError::Conflict(format!("invalid version requirement `{literal}`: {error}"))
    })
}

fn map_packages_error(error: PackagesError) -> AppError {
    let message = error.to_string();
    match error {
        PackagesError::Source { .. }
        | PackagesError::Archive { .. }
        | PackagesError::MissingEntrypoint { .. }
        | PackagesError::UnsupportedKind { .. } => AppError::Invalid(message),
        PackagesError::Download { .. } | PackagesError::ChecksumMismatch { .. } => {
            AppError::Upstream(message)
        }
        PackagesError::Io { .. }
        | PackagesError::InvalidInstalled { .. }
        | PackagesError::NotInstalled { .. } => AppError::Internal(message),
    }
}
