use std::fs;
use std::path::Path;

use modelcruise_sources::registry::{LintCounts, Severity, lint_registry, load_registry};
use tempfile::tempdir;

const REGISTRY: &str = r#"schema = 1
name = "example"
description = "Example registry"
"#;
const MODEL: &str = r#"schema = 1
name = "tiny-chat"
description = "Tiny chat model"
tasks = ["chat"]
aliases = ["tiny"]

[engine]
name = "llama.cpp"
version = ">=b4500, <b6000"

[source]
uri = "hf://example/tiny-chat"
"#;
const ENGINE: &str = r#"schema = 1
name = "tiny-engine"
description = "Tiny engine"
tasks = ["chat", "embedding"]
protocol = "openai-http"
version_scheme = "llama-build"
prefer = ["cuda", "cpu"]

[exec]
command = ["{engine.bin}", "-m", "{model.primary}", "--host", "{host}", "--port", "{port}"]

[lifecycle]
ready_path = "/health"
ready_timeout_secs = 120
"#;
const ENGINE_PACKAGE: &str = r#"schema = 1
kind = "engine"
name = "tiny-engine"
version = "2026.12.0"
entrypoint = "tiny-server"
variant = "cpu"
provides = [{ engine = "tiny-engine", version = "b5140" }]

[source]
kind = "https"
url = "https://example.com/tiny-engine-2026.12.0.tar.gz"
sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
"#;
const DRIVER_PACKAGE: &str = r#"schema = 1
kind = "driver"
name = "tiny-driver"
version = "0.5.0"
entrypoint = "tiny-driver"
protocol = "openai-http"
wraps = [{ engine = "tiny-engine", version = ">=0.2.0, <0.3.0" }]

[source]
kind = "github-release"
repo = "example/tiny-driver"
tag = "v0.5.0"
asset = "tiny-driver-linux-x86_64.tar.gz"
sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
"#;
const LOCAL_DRIVER_PACKAGE: &str = r#"schema = 1
kind = "driver"
name = "tiny-driver"
version = "0.5.0"
entrypoint = "tiny-driver"
protocol = "openai-http"
wraps = [{ engine = "tiny-engine", version = ">=0.2.0, <0.3.0" }]

[source]
kind = "local"
path = "drivers/tiny-driver"
"#;
const LOCAL_MODEL: &str = r#"schema = 1
name = "tiny-chat"
tasks = ["chat"]

[engine]
name = "llama.cpp"

[source]
uri = "file:///models/tiny-chat"
"#;
const MODEL_WITH_UNKNOWN_FIELD: &str = r#"schema = 1
name = "tiny-chat"
tasks = ["chat"]
unknown = true

[engine]
name = "llama.cpp"

[source]
uri = "hf://example/tiny-chat"
"#;

fn write_file(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn write_full_registry(root: &Path) {
    write_file(root, "registry.toml", REGISTRY);
    write_file(root, "models/tiny-chat/model.toml", MODEL);
    write_file(root, "engines/tiny-engine/engine.toml", ENGINE);
    write_file(
        root,
        "packages/engine/tiny-engine/2026.12.0.toml",
        ENGINE_PACKAGE,
    );
    write_file(
        root,
        "packages/driver/tiny-driver/0.5.0.toml",
        DRIVER_PACKAGE,
    );
}

fn full_counts() -> LintCounts {
    LintCounts {
        models: 1,
        engines: 1,
        engine_packages: 1,
        driver_packages: 1,
    }
}

#[test]
fn valid_full_fixture_lints_cleanly() {
    let temp = tempdir().unwrap();
    write_full_registry(temp.path());
    let report = lint_registry(temp.path());
    assert_eq!(report.registry.as_deref(), Some("example"));
    assert_eq!(report.counts, full_counts());
    assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
    assert_eq!(report.error_count(), 0);
    assert_eq!(report.warning_count(), 0);
    assert!(report.passed());
}

fn write_model(root: &Path, name: &str) {
    let content = format!(
        "schema = 1\nname = \"{name}\"\ntasks = [\"chat\"]\n\n[engine]\nname = \"llama.cpp\"\n\n[source]\nuri = \"file:///models/{name}\"\n"
    );
    write_file(root, &format!("models/{name}/model.toml"), &content);
}

#[test]
fn load_registry_collects_valid_entries_and_raw_content() {
    let temp = tempdir().unwrap();
    write_full_registry(temp.path());
    let loaded = load_registry(temp.path());
    assert_eq!(
        loaded
            .registry
            .as_ref()
            .and_then(|registry| registry.name.as_deref()),
        Some("example")
    );
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
    assert_eq!(loaded.models.len(), 1);
    assert_eq!(loaded.models[0].manifest.name, "tiny-chat");
    assert_eq!(loaded.models[0].content, MODEL);
    assert_eq!(loaded.engines.len(), 1);
    assert_eq!(loaded.engines[0].name, "tiny-engine");
    assert_eq!(loaded.engine_packages.len(), 1);
    assert_eq!(loaded.engine_packages[0].name, "tiny-engine");
    assert_eq!(loaded.driver_packages.len(), 1);
    assert_eq!(loaded.driver_packages[0].name, "tiny-driver");
}

#[test]
fn load_registry_matches_lint_diagnostics_and_sorts_collected_entries() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    write_file(root, "registry.toml", REGISTRY);
    write_model(root, "zeta");
    write_model(root, "alpha");
    write_file(root, "models/bad/model.toml", MODEL);
    for name in ["zeta-engine", "alpha-engine"] {
        let content = ENGINE.replace("tiny-engine", name);
        write_file(root, &format!("engines/{name}/engine.toml"), &content);
    }
    write_file(root, "engines/broken/engine.toml", "schema = [\n");
    let another = ENGINE_PACKAGE
        .replace("tiny-engine", "another-engine")
        .replace("2026.12.0", "0.1.0");
    write_file(root, "packages/engine/another-engine/0.1.0.toml", &another);
    write_file(
        root,
        "packages/engine/tiny-engine/2026.12.0.toml",
        ENGINE_PACKAGE,
    );
    write_file(
        root,
        "packages/driver/tiny-driver/0.5.0.toml",
        LOCAL_DRIVER_PACKAGE,
    );

    let report = lint_registry(root);
    let loaded = load_registry(root);
    assert_eq!(loaded.diagnostics, report.diagnostics);
    assert_eq!(loaded.models.len(), report.counts.models);
    assert_eq!(loaded.engines.len(), report.counts.engines);
    assert_eq!(loaded.engine_packages.len(), report.counts.engine_packages);
    assert_eq!(loaded.driver_packages.len(), report.counts.driver_packages);
    assert_eq!(
        loaded
            .models
            .iter()
            .map(|loaded| loaded.manifest.name.as_str())
            .collect::<Vec<_>>(),
        vec!["alpha", "zeta"]
    );
    assert_eq!(
        loaded
            .engines
            .iter()
            .map(|engine| engine.name.as_str())
            .collect::<Vec<_>>(),
        vec!["alpha-engine", "zeta-engine"]
    );
    assert_eq!(
        loaded
            .engine_packages
            .iter()
            .map(|package| (package.name.as_str(), package.version.to_string()))
            .collect::<Vec<_>>(),
        vec![
            ("another-engine", "0.1.0".to_string()),
            ("tiny-engine", "2026.12.0".to_string()),
        ]
    );
    assert_eq!(
        loaded
            .driver_packages
            .iter()
            .map(|package| package.name.as_str())
            .collect::<Vec<_>>(),
        vec!["tiny-driver"]
    );
    assert_eq!(
        loaded.models[0].content,
        "schema = 1\nname = \"alpha\"\ntasks = [\"chat\"]\n\n[engine]\nname = \"llama.cpp\"\n\n[source]\nuri = \"file:///models/alpha\"\n"
    );
    assert!(loaded.diagnostics.iter().any(|diagnostic| {
        diagnostic.severity == Severity::Warning
            && diagnostic.path == "packages/driver/tiny-driver/0.5.0.toml"
    }));
    assert!(loaded.diagnostics.iter().any(|diagnostic| {
        diagnostic.severity == Severity::Error && diagnostic.path == "models/bad/model.toml"
    }));
    assert!(loaded.diagnostics.iter().any(|diagnostic| {
        diagnostic.severity == Severity::Error && diagnostic.path == "engines/broken/engine.toml"
    }));
}

#[test]
fn load_registry_root_errors_match_lint() {
    let temp = tempdir().unwrap();
    let missing = temp.path().join("missing");
    let report = lint_registry(&missing);
    let loaded = load_registry(&missing);
    assert!(loaded.registry.is_none());
    assert!(loaded.models.is_empty());
    assert!(loaded.engines.is_empty());
    assert!(loaded.engine_packages.is_empty());
    assert!(loaded.driver_packages.is_empty());
    assert_eq!(loaded.diagnostics, report.diagnostics);
    assert!(!missing.exists());

    let file = temp.path().join("not-a-directory");
    fs::write(&file, "content").unwrap();
    let report = lint_registry(&file);
    let loaded = load_registry(&file);
    assert!(loaded.registry.is_none());
    assert!(loaded.models.is_empty());
    assert!(loaded.engines.is_empty());
    assert!(loaded.engine_packages.is_empty());
    assert!(loaded.driver_packages.is_empty());
    assert_eq!(loaded.diagnostics, report.diagnostics);
}

#[test]
fn empty_registry_passes() {
    let temp = tempdir().unwrap();
    write_file(temp.path(), "registry.toml", REGISTRY);
    let report = lint_registry(temp.path());
    assert_eq!(report.registry.as_deref(), Some("example"));
    assert_eq!(report.counts, LintCounts::default());
    assert!(report.diagnostics.is_empty());
    assert_eq!(report.error_count(), 0);
    assert_eq!(report.warning_count(), 0);
    assert!(report.passed());
}

#[test]
fn registry_without_name_reports_none() {
    let temp = tempdir().unwrap();
    write_file(temp.path(), "registry.toml", "schema = 1\n");
    let report = lint_registry(temp.path());
    assert!(report.registry.is_none());
    assert!(report.diagnostics.is_empty());
    assert!(report.passed());
}

#[test]
fn missing_registry_toml_is_error() {
    let temp = tempdir().unwrap();
    let report = lint_registry(temp.path());
    assert!(report.registry.is_none());
    assert_eq!(report.counts, LintCounts::default());
    assert_eq!(report.error_count(), 1);
    assert_eq!(report.warning_count(), 0);
    assert_eq!(report.diagnostics.len(), 1);
    let diagnostic = &report.diagnostics[0];
    assert_eq!(diagnostic.severity, Severity::Error);
    assert_eq!(diagnostic.path, "registry.toml");
    assert!(!diagnostic.message.is_empty());
    assert!(!report.passed());
}

#[test]
fn missing_registry_toml_still_scans_entries() {
    let temp = tempdir().unwrap();
    write_full_registry(temp.path());
    fs::remove_file(temp.path().join("registry.toml")).unwrap();
    let report = lint_registry(temp.path());
    assert!(report.registry.is_none());
    assert_eq!(report.counts, full_counts());
    assert_eq!(report.error_count(), 1);
    assert_eq!(report.diagnostics[0].path, "registry.toml");
    assert_eq!(report.diagnostics[0].severity, Severity::Error);
    assert!(!report.passed());
}

#[test]
fn invalid_toml_reports_error_and_continues() {
    let temp = tempdir().unwrap();
    write_full_registry(temp.path());
    write_file(temp.path(), "models/tiny-chat/model.toml", "schema = [\n");
    let report = lint_registry(temp.path());
    assert_eq!(report.registry.as_deref(), Some("example"));
    assert_eq!(
        report.counts,
        LintCounts {
            models: 0,
            engines: 1,
            engine_packages: 1,
            driver_packages: 1,
        }
    );
    assert_eq!(report.error_count(), 1);
    let diagnostic = &report.diagnostics[0];
    assert_eq!(diagnostic.severity, Severity::Error);
    assert_eq!(diagnostic.path, "models/tiny-chat/model.toml");
    assert!(!diagnostic.message.is_empty());
    assert!(!report.passed());
}

#[test]
fn unknown_fields_are_rejected() {
    let temp = tempdir().unwrap();
    write_file(
        temp.path(),
        "registry.toml",
        "schema = 1\nname = \"example\"\nunknown = true\n",
    );
    let report = lint_registry(temp.path());
    assert!(report.registry.is_none());
    assert_eq!(report.error_count(), 1);
    assert_eq!(report.diagnostics.len(), 1);
    assert_eq!(report.diagnostics[0].severity, Severity::Error);
    assert_eq!(report.diagnostics[0].path, "registry.toml");
    assert!(!report.diagnostics[0].message.is_empty());
    assert!(!report.passed());

    let temp = tempdir().unwrap();
    write_full_registry(temp.path());
    write_file(
        temp.path(),
        "models/tiny-chat/model.toml",
        MODEL_WITH_UNKNOWN_FIELD,
    );
    let report = lint_registry(temp.path());
    assert_eq!(report.counts.models, 0);
    assert_eq!(report.error_count(), 1);
    assert_eq!(report.diagnostics.len(), 1);
    assert_eq!(report.diagnostics[0].path, "models/tiny-chat/model.toml");
    assert!(!report.diagnostics[0].message.is_empty());
    assert!(!report.passed());
}

#[test]
fn model_directory_name_mismatch_is_error() {
    let temp = tempdir().unwrap();
    write_file(temp.path(), "registry.toml", REGISTRY);
    write_file(temp.path(), "models/other/model.toml", MODEL);
    let report = lint_registry(temp.path());
    assert_eq!(report.counts.models, 0);
    assert_eq!(report.error_count(), 1);
    assert_eq!(report.diagnostics.len(), 1);
    let diagnostic = &report.diagnostics[0];
    assert_eq!(diagnostic.severity, Severity::Error);
    assert_eq!(diagnostic.path, "models/other/model.toml");
    assert_eq!(
        diagnostic.message,
        "directory name \"other\" does not match model name \"tiny-chat\""
    );
    assert!(!report.passed());
}

#[test]
fn engine_directory_name_mismatch_is_error() {
    let temp = tempdir().unwrap();
    write_file(temp.path(), "registry.toml", REGISTRY);
    write_file(temp.path(), "engines/other/engine.toml", ENGINE);
    let report = lint_registry(temp.path());
    assert_eq!(report.counts.engines, 0);
    assert_eq!(report.error_count(), 1);
    assert_eq!(report.diagnostics.len(), 1);
    let diagnostic = &report.diagnostics[0];
    assert_eq!(diagnostic.severity, Severity::Error);
    assert_eq!(diagnostic.path, "engines/other/engine.toml");
    assert_eq!(
        diagnostic.message,
        "directory name \"other\" does not match engine name \"tiny-engine\""
    );
    assert!(!report.passed());
}

#[test]
fn package_directory_name_mismatch_is_error() {
    let temp = tempdir().unwrap();
    write_file(temp.path(), "registry.toml", REGISTRY);
    write_file(
        temp.path(),
        "packages/engine/other/2026.12.0.toml",
        ENGINE_PACKAGE,
    );
    let report = lint_registry(temp.path());
    assert_eq!(report.counts.engine_packages, 0);
    assert_eq!(report.error_count(), 1);
    let diagnostic = &report.diagnostics[0];
    assert_eq!(diagnostic.severity, Severity::Error);
    assert_eq!(diagnostic.path, "packages/engine/other/2026.12.0.toml");
    assert_eq!(
        diagnostic.message,
        "directory name \"other\" does not match package name \"tiny-engine\""
    );
    assert!(!report.passed());
}

#[test]
fn package_kind_mismatch_is_error() {
    let temp = tempdir().unwrap();
    write_file(temp.path(), "registry.toml", REGISTRY);
    write_file(
        temp.path(),
        "packages/engine/tiny-driver/0.5.0.toml",
        DRIVER_PACKAGE,
    );
    let report = lint_registry(temp.path());
    assert_eq!(report.counts.engine_packages, 0);
    assert_eq!(report.counts.driver_packages, 0);
    assert_eq!(report.error_count(), 1);
    let diagnostic = &report.diagnostics[0];
    assert_eq!(diagnostic.severity, Severity::Error);
    assert_eq!(diagnostic.path, "packages/engine/tiny-driver/0.5.0.toml");
    assert_eq!(
        diagnostic.message,
        "package kind does not match packages/engine/ directory"
    );
    assert!(!report.passed());
}

#[test]
fn package_filename_version_mismatch_is_error() {
    let temp = tempdir().unwrap();
    write_file(temp.path(), "registry.toml", REGISTRY);
    write_file(
        temp.path(),
        "packages/engine/tiny-engine/1.0.0.toml",
        ENGINE_PACKAGE,
    );
    let report = lint_registry(temp.path());
    assert_eq!(report.counts.engine_packages, 0);
    assert_eq!(report.error_count(), 1);
    let diagnostic = &report.diagnostics[0];
    assert_eq!(diagnostic.severity, Severity::Error);
    assert_eq!(diagnostic.path, "packages/engine/tiny-engine/1.0.0.toml");
    assert_eq!(
        diagnostic.message,
        "file name version \"1.0.0\" does not match package version \"2026.12.0\""
    );
    assert!(!report.passed());
}

#[test]
fn local_package_source_warns() {
    let temp = tempdir().unwrap();
    write_file(temp.path(), "registry.toml", REGISTRY);
    write_file(
        temp.path(),
        "packages/driver/tiny-driver/0.5.0.toml",
        LOCAL_DRIVER_PACKAGE,
    );
    let report = lint_registry(temp.path());
    assert_eq!(report.counts.driver_packages, 1);
    assert_eq!(report.error_count(), 0);
    assert_eq!(report.warning_count(), 1);
    assert_eq!(report.diagnostics.len(), 1);
    let diagnostic = &report.diagnostics[0];
    assert_eq!(diagnostic.severity, Severity::Warning);
    assert_eq!(diagnostic.path, "packages/driver/tiny-driver/0.5.0.toml");
    assert!(diagnostic.message.contains("local"));
    assert!(report.passed());
}

#[test]
fn local_package_source_warns_even_when_identity_fails() {
    let temp = tempdir().unwrap();
    write_file(temp.path(), "registry.toml", REGISTRY);
    write_file(
        temp.path(),
        "packages/driver/mismatch/0.5.0.toml",
        LOCAL_DRIVER_PACKAGE,
    );
    let report = lint_registry(temp.path());
    assert_eq!(report.counts.driver_packages, 0);
    assert_eq!(report.error_count(), 1);
    assert_eq!(report.warning_count(), 1);
    assert_eq!(report.diagnostics.len(), 2);
    assert_eq!(report.diagnostics[0].severity, Severity::Error);
    assert_eq!(report.diagnostics[1].severity, Severity::Warning);
    assert_eq!(
        report.diagnostics[0].path,
        "packages/driver/mismatch/0.5.0.toml"
    );
    assert_eq!(
        report.diagnostics[1].path,
        "packages/driver/mismatch/0.5.0.toml"
    );
    assert!(!report.passed());
}

#[test]
fn local_model_source_does_not_warn() {
    let temp = tempdir().unwrap();
    write_file(temp.path(), "registry.toml", REGISTRY);
    write_file(temp.path(), "models/tiny-chat/model.toml", LOCAL_MODEL);
    let report = lint_registry(temp.path());
    assert_eq!(report.counts.models, 1);
    assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
    assert!(report.passed());
}

#[test]
fn scanning_continues_after_errors() {
    let temp = tempdir().unwrap();
    write_full_registry(temp.path());
    write_file(temp.path(), "models/bad/model.toml", MODEL);
    write_file(temp.path(), "engines/broken/engine.toml", "schema = [\n");
    let report = lint_registry(temp.path());
    assert_eq!(report.registry.as_deref(), Some("example"));
    assert_eq!(report.counts, full_counts());
    assert_eq!(report.error_count(), 2);
    assert_eq!(report.warning_count(), 0);
    let paths: Vec<&str> = report
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.path.as_str())
        .collect();
    assert_eq!(
        paths,
        vec!["engines/broken/engine.toml", "models/bad/model.toml"]
    );
    assert!(!report.passed());
}

#[test]
fn diagnostics_are_sorted_deterministically() {
    let temp = tempdir().unwrap();
    write_file(temp.path(), "registry.toml", "schema = [\n");
    write_file(temp.path(), "models/bad/model.toml", MODEL);
    write_file(temp.path(), "engines/tiny-engine/engine.toml", ENGINE);
    write_file(
        temp.path(),
        "packages/engine/tiny-engine/2026.12.0.toml",
        ENGINE_PACKAGE,
    );
    write_file(
        temp.path(),
        "packages/driver/tiny-driver/0.5.0.toml",
        LOCAL_DRIVER_PACKAGE,
    );
    write_file(
        temp.path(),
        "packages/driver/mismatch/0.5.0.toml",
        LOCAL_DRIVER_PACKAGE,
    );
    let report = lint_registry(temp.path());
    let repeated = lint_registry(temp.path());
    assert_eq!(report, repeated);
    assert_eq!(report.error_count(), 3);
    assert_eq!(report.warning_count(), 2);
    assert_eq!(report.diagnostics.len(), 5);
    let summary: Vec<(&str, Severity)> = report
        .diagnostics
        .iter()
        .map(|diagnostic| (diagnostic.path.as_str(), diagnostic.severity))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("models/bad/model.toml", Severity::Error),
            ("packages/driver/mismatch/0.5.0.toml", Severity::Error),
            ("packages/driver/mismatch/0.5.0.toml", Severity::Warning),
            ("packages/driver/tiny-driver/0.5.0.toml", Severity::Warning),
            ("registry.toml", Severity::Error),
        ]
    );
    assert_eq!(
        report.counts,
        LintCounts {
            models: 0,
            engines: 1,
            engine_packages: 1,
            driver_packages: 1,
        }
    );
    assert!(!report.passed());
}

#[test]
fn missing_root_is_error() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("missing");
    let report = lint_registry(&root);
    assert!(report.registry.is_none());
    assert_eq!(report.counts, LintCounts::default());
    assert_eq!(report.error_count(), 1);
    assert_eq!(report.diagnostics.len(), 1);
    let diagnostic = &report.diagnostics[0];
    assert_eq!(diagnostic.severity, Severity::Error);
    assert_eq!(diagnostic.path, ".");
    assert!(!diagnostic.message.is_empty());
    assert!(!report.passed());
    assert!(!root.exists());
}

#[test]
fn file_root_is_error() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("not-a-directory");
    fs::write(&root, "content").unwrap();
    let report = lint_registry(&root);
    assert!(report.registry.is_none());
    assert_eq!(report.counts, LintCounts::default());
    assert_eq!(report.error_count(), 1);
    assert_eq!(report.diagnostics.len(), 1);
    let diagnostic = &report.diagnostics[0];
    assert_eq!(diagnostic.severity, Severity::Error);
    assert_eq!(diagnostic.path, ".");
    assert!(!diagnostic.message.is_empty());
    assert!(!report.passed());
}

#[test]
fn ignores_unrelated_files_and_directories() {
    let temp = tempdir().unwrap();
    write_full_registry(temp.path());
    write_file(
        temp.path(),
        "engines/tiny-engine/template.j2",
        "{{ model }}",
    );
    write_file(temp.path(), "models/without-manifest/notes.txt", "notes");
    write_file(temp.path(), "models/README.md", "not a model");
    write_file(
        temp.path(),
        "packages/engine/tiny-engine/notes.txt",
        "not a package",
    );
    write_file(
        temp.path(),
        "packages/engine/tiny-engine/nested/2026.12.0.toml",
        ENGINE_PACKAGE,
    );
    write_file(
        temp.path(),
        "packages/other/unknown/0.1.0.toml",
        ENGINE_PACKAGE,
    );
    let report = lint_registry(temp.path());
    assert_eq!(report.counts, full_counts());
    assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
    assert_eq!(report.error_count(), 0);
    assert_eq!(report.warning_count(), 0);
    assert!(report.passed());
}
