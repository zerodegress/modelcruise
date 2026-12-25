use mc_core::package::PackageManifest;
use mc_core::resolver::{Resolution, ResolveRequest, resolve};
use serde::Serialize;

use crate::catalog::Catalog;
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

pub(crate) fn resolver_packages(catalog: &Catalog) -> Vec<PackageManifest> {
    catalog
        .packages
        .iter()
        .map(|package| package.manifest.clone())
        .collect()
}

pub(crate) fn check_no_driver(resolution: &Resolution, engine_name: &str) -> Result<(), AppError> {
    if resolution.driver_package.is_some() {
        return Err(AppError::Conflict(format!(
            "driver packages are not supported in M1 (engine `{engine_name}` requires one)"
        )));
    }
    Ok(())
}

pub(crate) fn engine_variant(resolution: &Resolution) -> Result<String, AppError> {
    resolution.engine_package.variant.clone().ok_or_else(|| {
        AppError::Conflict(format!(
            "engine package `{}` has no variant",
            resolution.engine_package.name
        ))
    })
}

pub(crate) fn package_matches(installed: &InstalledPackage, manifest: &PackageManifest) -> bool {
    installed.variant == manifest.variant
        && installed.provides == manifest.provides
        && installed.entrypoint == manifest.entrypoint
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
            .find(|engine| engine.name == engine_name)
            .ok_or_else(|| AppError::NotFound(format!("engine `{engine_name}` not found")))?;
        let packages = resolver_packages(&catalog);
        let request = ResolveRequest {
            engine: engine_name.to_string(),
            version,
            variant,
        };
        let resolution = resolve(engine, &request, &packages)
            .map_err(|error| AppError::Conflict(error.to_string()))?;
        check_no_driver(&resolution, engine_name)?;
        engine_variant(&resolution)?;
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
        let result = mc_sources::packages::install_engine_package(
            &resolution.engine_package,
            &registry_root,
            self.store().packages_dir(),
        )
        .await
        .map_err(|error| AppError::Internal(error.to_string()))?;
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
            .find(|engine| engine.name == engine_name)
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

    pub fn list_installed_engines(&self) -> Result<Vec<InstalledPackage>, AppError> {
        mc_sources::packages::list_installed(self.store().packages_dir())
            .map_err(|error| AppError::Internal(error.to_string()))
    }
}
