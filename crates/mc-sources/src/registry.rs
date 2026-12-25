use std::fs;
use std::path::{Path, PathBuf};

use mc_core::config::parse_toml;
use mc_core::engine::EngineDefinition;
use mc_core::model::ModelManifest;
use mc_core::package::{PackageKind, PackageManifest, PackageSourceKind};
use mc_core::registry::RegistryFile;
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

pub fn lint_registry(root: &Path) -> LintReport {
    match fs::metadata(root) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return root_error("registry root is not a directory"),
        Err(error) => return root_error(format!("failed to access registry root: {error}")),
    }
    let mut report = LintReport {
        registry: None,
        counts: LintCounts::default(),
        diagnostics: Vec::new(),
    };
    scan_registry_file(root, &mut report);
    scan_models(root, &mut report);
    scan_engines(root, &mut report);
    scan_packages(root, &mut report);
    sort_diagnostics(&mut report);
    report
}

fn root_error(message: impl Into<String>) -> LintReport {
    LintReport {
        registry: None,
        counts: LintCounts::default(),
        diagnostics: vec![Diagnostic::error(".", message)],
    }
}

fn scan_registry_file(root: &Path, report: &mut LintReport) {
    let manifest_path = root.join("registry.toml");
    let content = match fs::read_to_string(&manifest_path) {
        Ok(content) => content,
        Err(error) => {
            report.diagnostics.push(Diagnostic::error(
                "registry.toml",
                format!("failed to read registry manifest: {error}"),
            ));
            return;
        }
    };
    match parse_toml::<RegistryFile>(&content) {
        Ok(registry) => report.registry = registry.name,
        Err(error) => report
            .diagnostics
            .push(Diagnostic::error("registry.toml", error.to_string())),
    }
}

fn scan_models(root: &Path, report: &mut LintReport) {
    let directory = root.join("models");
    if !directory.is_dir() {
        return;
    }
    let entries = match sorted_entries(&directory) {
        Ok(entries) => entries,
        Err(error) => {
            report.diagnostics.push(Diagnostic::error(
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
                report.diagnostics.push(Diagnostic::error(
                    relative_path,
                    format!("failed to read model manifest: {error}"),
                ));
                continue;
            }
        };
        let manifest = match parse_toml::<ModelManifest>(&content) {
            Ok(manifest) => manifest,
            Err(error) => {
                report
                    .diagnostics
                    .push(Diagnostic::error(relative_path, error.to_string()));
                continue;
            }
        };
        if manifest.name != directory_name {
            report.diagnostics.push(Diagnostic::error(
                relative_path,
                format!(
                    "directory name \"{directory_name}\" does not match model name \"{}\"",
                    manifest.name
                ),
            ));
            continue;
        }
        report.counts.models += 1;
    }
}

fn scan_engines(root: &Path, report: &mut LintReport) {
    let directory = root.join("engines");
    if !directory.is_dir() {
        return;
    }
    let entries = match sorted_entries(&directory) {
        Ok(entries) => entries,
        Err(error) => {
            report.diagnostics.push(Diagnostic::error(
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
                report.diagnostics.push(Diagnostic::error(
                    relative_path,
                    format!("failed to read engine manifest: {error}"),
                ));
                continue;
            }
        };
        let manifest = match parse_toml::<EngineDefinition>(&content) {
            Ok(manifest) => manifest,
            Err(error) => {
                report
                    .diagnostics
                    .push(Diagnostic::error(relative_path, error.to_string()));
                continue;
            }
        };
        if manifest.name != directory_name {
            report.diagnostics.push(Diagnostic::error(
                relative_path,
                format!(
                    "directory name \"{directory_name}\" does not match engine name \"{}\"",
                    manifest.name
                ),
            ));
            continue;
        }
        report.counts.engines += 1;
    }
}

fn scan_packages(root: &Path, report: &mut LintReport) {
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
                report.diagnostics.push(Diagnostic::error(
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
                    report.diagnostics.push(Diagnostic::error(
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
                    report,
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
    report: &mut LintReport,
) {
    let content = match fs::read_to_string(file_path) {
        Ok(content) => content,
        Err(error) => {
            report.diagnostics.push(Diagnostic::error(
                relative_path,
                format!("failed to read package manifest: {error}"),
            ));
            return;
        }
    };
    let manifest = match parse_toml::<PackageManifest>(&content) {
        Ok(manifest) => manifest,
        Err(error) => {
            report
                .diagnostics
                .push(Diagnostic::error(relative_path, error.to_string()));
            return;
        }
    };
    if matches!(&manifest.source.kind, PackageSourceKind::Local) {
        report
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
        report
            .diagnostics
            .push(Diagnostic::error(relative_path, problems.join("; ")));
        return;
    }
    match path_kind {
        "engine" => report.counts.engine_packages += 1,
        "driver" => report.counts.driver_packages += 1,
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

fn sort_diagnostics(report: &mut LintReport) {
    report.diagnostics.sort_by(|left, right| {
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
