use std::path::{Path, PathBuf};

use modelcruise_core::engine::EngineDefinition;
use modelcruise_core::model::ModelManifest;
use modelcruise_core::package::PackageManifest;
use modelcruise_sources::registry::LoadedRegistry;

use crate::Service;

#[derive(Debug, Clone)]
pub(crate) struct CatalogModel {
    pub manifest: ModelManifest,
    pub content: String,
    pub source: String,
    pub commit: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct CatalogPackage {
    pub manifest: PackageManifest,
    pub registry_root: PathBuf,
    pub source: String,
}

#[derive(Debug, Clone)]
pub(crate) struct CatalogEngine {
    pub definition: EngineDefinition,
    pub registry_root: PathBuf,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Catalog {
    pub models: Vec<CatalogModel>,
    pub engines: Vec<CatalogEngine>,
    pub packages: Vec<CatalogPackage>,
}

impl Catalog {
    pub(crate) async fn build(service: &Service) -> Self {
        let mut catalog = Self::default();
        if let Some(root) = service.local_registry() {
            let loaded = modelcruise_sources::registry::load_registry(root);
            catalog.merge(loaded, root, "local", None);
        }
        let Ok(file) = modelcruise_sources::sources::read_sources(service.store()) else {
            return catalog;
        };
        let summaries = modelcruise_sources::sources::list_sources(service.store())
            .await
            .unwrap_or_default();
        for entry in &file.sources {
            let Some(summary) = summaries.iter().find(|summary| summary.id == entry.id) else {
                continue;
            };
            if !summary.cached {
                continue;
            }
            let Ok(root) = modelcruise_sources::sources::registry_root(service.store(), entry)
            else {
                continue;
            };
            if !root.is_dir() {
                continue;
            }
            let loaded = modelcruise_sources::registry::load_registry(&root);
            catalog.merge(loaded, &root, &entry.id, summary.commit.clone());
        }
        catalog
    }

    fn merge(&mut self, loaded: LoadedRegistry, root: &Path, source: &str, commit: Option<String>) {
        for loaded_model in loaded.models {
            if self
                .models
                .iter()
                .any(|model| model.manifest.name == loaded_model.manifest.name)
            {
                continue;
            }
            self.models.push(CatalogModel {
                manifest: loaded_model.manifest,
                content: loaded_model.content,
                source: source.to_string(),
                commit: commit.clone(),
            });
        }
        for definition in loaded.engines {
            if self
                .engines
                .iter()
                .any(|engine| engine.definition.name == definition.name)
            {
                continue;
            }
            self.engines.push(CatalogEngine {
                definition,
                registry_root: root.to_path_buf(),
            });
        }
        for manifest in loaded
            .engine_packages
            .into_iter()
            .chain(loaded.driver_packages)
        {
            if self.packages.iter().any(|package| {
                package.manifest.name == manifest.name
                    && package.manifest.version == manifest.version
            }) {
                continue;
            }
            self.packages.push(CatalogPackage {
                manifest,
                registry_root: root.to_path_buf(),
                source: source.to_string(),
            });
        }
    }
}
