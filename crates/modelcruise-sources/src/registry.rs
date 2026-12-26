use std::fs;
use std::path::{Path, PathBuf};

use modelcruise_core::config::parse_toml;
use modelcruise_core::engine::EngineDefinition;
use modelcruise_core::model::ModelManifest;
use modelcruise_core::package::{PackageKind, PackageManifest, PackageSourceKind};
use modelcruise_core::registry::RegistryFile;
use serde::Serialize;

const LOCAL_SOURCE_MESSAGE: &str = "local source path is machine-specific and not portable";
const PACKAGE_KINDS: [&str; 2] = ["engine", "driver"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LintReport {
    pub registry: Option<String>,
    pub counts: LintCounts,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LintCounts {
    pub models: usize,
    pub engines: usize,
    pub engine_packages: usize,
    pub driver_packages: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    pub severity: Severity,
    pub path: String,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
}

impl LintReport {
    pub fn error_count(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity == Severity::Error)
            .count()
    }

    pub fn warning_count(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity == Severity::Warning)
            .count()
    }

    pub fn passed(&self) -> bool {
        self.error_count() == 0
    }
}

impl Diagnostic {
    fn error(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Error,
            path: path.into(),
            message: message.into(),
        }
    }

    fn warning(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Warning,
            path: path.into(),
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LoadedRegistry {
    pub registry: Option<RegistryFile>,
    pub models: Vec<LoadedModel>,
    pub engines: Vec<EngineDefinition>,
    pub engine_packages: Vec<PackageManifest>,
    pub driver_packages: Vec<PackageManifest>,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, Clone)]
pub struct LoadedModel {
    pub manifest: ModelManifest,
    pub content: String,
}

#[derive(Default)]
struct Collected {
    registry: Option<RegistryFile>,
    models: Vec<LoadedModel>,
    engines: Vec<EngineDefinition>,
    engine_packages: Vec<PackageManifest>,
    driver_packages: Vec<PackageManifest>,
    diagnostics: Vec<Diagnostic>,
}

pub fn lint_registry(root: &Path) -> LintReport {
    if let Some(diagnostic) = root_diagnostic(root) {
        return LintReport {
            registry: None,
            counts: LintCounts::default(),
            diagnostics: vec![diagnostic],
        };
    }
    let mut collected = collect_registry(root);
    sort_diagnostics(&mut collected.diagnostics);
    let registry = collected
        .registry
        .as_ref()
        .and_then(|registry| registry.name.clone());
    LintReport {
        registry,
        counts: LintCounts {
            models: collected.models.len(),
            engines: collected.engines.len(),
            engine_packages: collected.engine_packages.len(),
            driver_packages: collected.driver_packages.len(),
        },
        diagnostics: collected.diagnostics,
    }
}

pub fn load_registry(root: &Path) -> LoadedRegistry {
    if let Some(diagnostic) = root_diagnostic(root) {
        return LoadedRegistry {
            registry: None,
            models: Vec::new(),
            engines: Vec::new(),
            engine_packages: Vec::new(),
            driver_packages: Vec::new(),
            diagnostics: vec![diagnostic],
        };
    }
    let mut collected = collect_registry(root);
    sort_diagnostics(&mut collected.diagnostics);
    let Collected {
        registry,
        mut models,
        mut engines,
        mut engine_packages,
        mut driver_packages,
        diagnostics,
    } = collected;
    models.sort_by_key(|loaded| loaded.manifest.name.clone());
    engines.sort_by_key(|engine| engine.name.clone());
    engine_packages.sort_by_key(|package| (package.name.clone(), package.version.clone()));
    driver_packages.sort_by_key(|package| (package.name.clone(), package.version.clone()));
    LoadedRegistry {
        registry,
        models,
        engines,
        engine_packages,
        driver_packages,
        diagnostics,
    }
}

fn root_diagnostic(root: &Path) -> Option<Diagnostic> {
    match fs::metadata(root) {
        Ok(metadata) if metadata.is_dir() => None,
        Ok(_) => Some(Diagnostic::error(".", "registry root is not a directory")),
        Err(error) => Some(Diagnostic::error(
            ".",
            format!("failed to access registry root: {error}"),
        )),
    }
}

fn collect_registry(root: &Path) -> Collected {
    let mut collected = Collected::default();
    scan_registry_file(root, &mut collected);
    scan_models(root, &mut collected);
    scan_engines(root, &mut collected);
    scan_packages(root, &mut collected);
    collected
}

fn scan_registry_file(root: &Path, collected: &mut Collected) {
    let manifest_path = root.join("registry.toml");
    let content = match fs::read_to_string(&manifest_path) {
        Ok(content) => content,
        Err(error) => {
            collected.diagnostics.push(Diagnostic::error(
                "registry.toml",
                format!("failed to read registry manifest: {error}"),
            ));
            return;
        }
    };
    match parse_toml::<RegistryFile>(&content) {
        Ok(registry) => collected.registry = Some(registry),
        Err(error) => collected
            .diagnostics
            .push(Diagnostic::error("registry.toml", error.to_string())),
    }
}

fn scan_models(root: &Path, collected: &mut Collected) {
    let directory = root.join("models");
    if !directory.is_dir() {
        return;
    }
    let entries = match sorted_entries(&directory) {
        Ok(entries) => entries,
        Err(error) => {
            collected.diagnostics.push(Diagnostic::error(
                "models",
                format!("failed to read models directory: {error}"),
            ));
            return;
        }
    };
    for (directory_name, directory_path) in entries {
        if !directory_path.is_dir() {
            continue;
        }
        let manifest_path = directory_path.join("model.toml");
        if !manifest_path.exists() {
            continue;
        }
        let relative_path = format!("models/{directory_name}/model.toml");
        let content = match fs::read_to_string(&manifest_path) {
            Ok(content) => content,
            Err(error) => {
                collected.diagnostics.push(Diagnostic::error(
                    relative_path,
                    format!("failed to read model manifest: {error}"),
                ));
                continue;
            }
        };
        let manifest = match parse_toml::<ModelManifest>(&content) {
            Ok(manifest) => manifest,
            Err(error) => {
                collected
                    .diagnostics
                    .push(Diagnostic::error(relative_path, error.to_string()));
                continue;
            }
        };
        if manifest.name != directory_name {
            collected.diagnostics.push(Diagnostic::error(
                relative_path,
                format!(
                    "directory name \"{directory_name}\" does not match model name \"{}\"",
                    manifest.name
                ),
            ));
            continue;
        }
        collected.models.push(LoadedModel { manifest, content });
    }
}

fn scan_engines(root: &Path, collected: &mut Collected) {
    let directory = root.join("engines");
    if !directory.is_dir() {
        return;
    }
    let entries = match sorted_entries(&directory) {
        Ok(entries) => entries,
        Err(error) => {
            collected.diagnostics.push(Diagnostic::error(
                "engines",
                format!("failed to read engines directory: {error}"),
            ));
            return;
        }
    };
    for (directory_name, directory_path) in entries {
        if !directory_path.is_dir() {
            continue;
        }
        let manifest_path = directory_path.join("engine.toml");
        if !manifest_path.exists() {
            continue;
        }
        let relative_path = format!("engines/{directory_name}/engine.toml");
        let content = match fs::read_to_string(&manifest_path) {
            Ok(content) => content,
            Err(error) => {
                collected.diagnostics.push(Diagnostic::error(
                    relative_path,
                    format!("failed to read engine manifest: {error}"),
                ));
                continue;
            }
        };
        let manifest = match parse_toml::<EngineDefinition>(&content) {
            Ok(manifest) => manifest,
            Err(error) => {
                collected
                    .diagnostics
                    .push(Diagnostic::error(relative_path, error.to_string()));
                continue;
            }
        };
        if manifest.name != directory_name {
            collected.diagnostics.push(Diagnostic::error(
                relative_path,
                format!(
                    "directory name \"{directory_name}\" does not match engine name \"{}\"",
                    manifest.name
                ),
            ));
            continue;
        }
        collected.engines.push(manifest);
    }
}

fn scan_packages(root: &Path, collected: &mut Collected) {
    let packages_directory = root.join("packages");
    if !packages_directory.is_dir() {
        return;
    }
    for path_kind in PACKAGE_KINDS {
        let kind_directory = packages_directory.join(path_kind);
        if !kind_directory.is_dir() {
            continue;
        }
        let package_directories = match sorted_entries(&kind_directory) {
            Ok(entries) => entries,
            Err(error) => {
                collected.diagnostics.push(Diagnostic::error(
                    format!("packages/{path_kind}"),
                    format!("failed to read {path_kind} packages directory: {error}"),
                ));
                continue;
            }
        };
        for (directory_name, directory_path) in package_directories {
            if !directory_path.is_dir() {
                continue;
            }
            let files = match sorted_entries(&directory_path) {
                Ok(entries) => entries,
                Err(error) => {
                    collected.diagnostics.push(Diagnostic::error(
                        format!("packages/{path_kind}/{directory_name}"),
                        format!("failed to read package directory: {error}"),
                    ));
                    continue;
                }
            };
            for (file_name, file_path) in files {
                if !file_path.is_file() || !is_toml_file(&file_name) {
                    continue;
                }
                let relative_path = format!("packages/{path_kind}/{directory_name}/{file_name}");
                scan_package_file(
                    &relative_path,
                    &file_path,
                    path_kind,
                    &directory_name,
                    &file_name,
                    collected,
                );
            }
        }
    }
}

fn scan_package_file(
    relative_path: &str,
    file_path: &Path,
    path_kind: &str,
    directory_name: &str,
    file_name: &str,
    collected: &mut Collected,
) {
    let content = match fs::read_to_string(file_path) {
        Ok(content) => content,
        Err(error) => {
            collected.diagnostics.push(Diagnostic::error(
                relative_path,
                format!("failed to read package manifest: {error}"),
            ));
            return;
        }
    };
    let manifest = match parse_toml::<PackageManifest>(&content) {
        Ok(manifest) => manifest,
        Err(error) => {
            collected
                .diagnostics
                .push(Diagnostic::error(relative_path, error.to_string()));
            return;
        }
    };
    if matches!(&manifest.source.kind, PackageSourceKind::Local) {
        collected
            .diagnostics
            .push(Diagnostic::warning(relative_path, LOCAL_SOURCE_MESSAGE));
    }
    let kind_matches = match path_kind {
        "engine" => matches!(&manifest.kind, PackageKind::Engine),
        "driver" => matches!(&manifest.kind, PackageKind::Driver),
        _ => false,
    };
    let mut problems = Vec::new();
    if !kind_matches {
        problems.push(format!(
            "package kind does not match packages/{path_kind}/ directory"
        ));
    }
    if manifest.name != directory_name {
        problems.push(format!(
            "directory name \"{directory_name}\" does not match package name \"{}\"",
            manifest.name
        ));
    }
    let expected_version = manifest.version.to_string();
    let file_stem = Path::new(file_name)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    if file_stem != expected_version {
        problems.push(format!(
            "file name version \"{file_stem}\" does not match package version \"{expected_version}\""
        ));
    }
    if !problems.is_empty() {
        collected
            .diagnostics
            .push(Diagnostic::error(relative_path, problems.join("; ")));
        return;
    }
    match path_kind {
        "engine" => collected.engine_packages.push(manifest),
        "driver" => collected.driver_packages.push(manifest),
        _ => {}
    }
}

fn sorted_entries(directory: &Path) -> std::io::Result<Vec<(String, PathBuf)>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        entries.push((
            entry.file_name().to_string_lossy().into_owned(),
            entry.path(),
        ));
    }
    entries.sort();
    Ok(entries)
}

fn is_toml_file(file_name: &str) -> bool {
    Path::new(file_name)
        .extension()
        .and_then(|extension| extension.to_str())
        == Some("toml")
}

fn sort_diagnostics(diagnostics: &mut [Diagnostic]) {
    diagnostics.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then(severity_rank(left.severity).cmp(&severity_rank(right.severity)))
            .then(left.message.cmp(&right.message))
    });
}

fn severity_rank(severity: Severity) -> u8 {
    match severity {
        Severity::Error => 0,
        Severity::Warning => 1,
    }
}
