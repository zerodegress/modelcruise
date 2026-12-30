use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

use flate2::read::GzDecoder;
use futures_util::StreamExt;
use modelcruise_core::engine::{DriverLifecycle, Protocol};
use modelcruise_core::package::{PackageKind, PackageManifest, PackageSourceKind, Provide, Wrap};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::io::AsyncWriteExt;

const MAX_ARCHIVE_ENTRIES: usize = 10_000;
const MAX_ARCHIVE_UNCOMPRESSED_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_ENTRY_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_PACKAGE_DOWNLOAD_BYTES: u64 = 4 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InstalledPackage {
    pub kind: PackageKind,
    pub name: String,
    pub version: Version,
    pub variant: Option<String>,
    pub provides: Vec<Provide>,
    pub protocol: Option<Protocol>,
    pub wraps: Vec<Wrap>,
    pub entrypoint: Option<String>,
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    pub lifecycle: DriverLifecycle,
    pub template_target: Option<String>,
    pub digest: String,
    #[serde(skip)]
    files_root: PathBuf,
    #[serde(skip)]
    package_root: PathBuf,
}

impl InstalledPackage {
    pub fn read_template(&self) -> Result<Option<String>, PackagesError> {
        let Some(target) = self.template_target.as_deref() else {
            return Ok(None);
        };
        let path = self.package_root.join("template");
        let metadata =
            fs::symlink_metadata(&path).map_err(|error| PackagesError::InvalidInstalled {
                name: self.name.clone(),
                message: format!("template for target `{target}` is missing: {error}"),
            })?;
        if !metadata.is_file() {
            return Err(PackagesError::InvalidInstalled {
                name: self.name.clone(),
                message: format!("template for target `{target}` is not a regular file"),
            });
        }
        let bytes = fs::read(&path).map_err(|error| PackagesError::InvalidInstalled {
            name: self.name.clone(),
            message: format!("failed to read template for target `{target}`: {error}"),
        })?;
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|error| PackagesError::InvalidInstalled {
                name: self.name.clone(),
                message: format!("template for target `{target}` is not valid UTF-8: {error}"),
            })
    }

    pub fn entrypoint_path(&self) -> Result<PathBuf, PackagesError> {
        let entrypoint =
            self.entrypoint
                .as_deref()
                .ok_or_else(|| PackagesError::MissingEntrypoint {
                    name: self.name.clone(),
                })?;
        let relative = safe_relative_path(entrypoint).map_err(|message| PackagesError::Source {
            message: format!(
                "invalid entrypoint `{entrypoint}` for package `{}`: {message}",
                self.name
            ),
        })?;
        let path = self.files_root.join(&relative);
        let metadata = fs::metadata(&path).map_err(|error| PackagesError::Io {
            message: format!(
                "entrypoint `{entrypoint}` for package `{}` is not accessible: {error}",
                self.name
            ),
        })?;
        if !metadata.is_file() {
            return Err(PackagesError::Source {
                message: format!(
                    "entrypoint `{entrypoint}` for package `{}` is not a regular file",
                    self.name
                ),
            });
        }
        let root_canonical =
            fs::canonicalize(&self.files_root).map_err(|error| PackagesError::Io {
                message: format!(
                    "failed to resolve package files root for `{}`: {error}",
                    self.name
                ),
            })?;
        let path_canonical = fs::canonicalize(&path).map_err(|error| PackagesError::Io {
            message: format!(
                "failed to resolve entrypoint `{entrypoint}` for package `{}`: {error}",
                self.name
            ),
        })?;
        if !path_canonical.starts_with(&root_canonical) {
            return Err(PackagesError::Source {
                message: format!(
                    "entrypoint `{entrypoint}` for package `{}` escapes the package files",
                    self.name
                ),
            });
        }
        Ok(path)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct InstallResult {
    pub package: InstalledPackage,
    pub already_installed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PackagesError {
    #[error("package `{name}` is a {kind} package; only engine packages can be installed")]
    UnsupportedKind { name: String, kind: String },
    #[error("package `{name}` {version} ({kind}) is not installed")]
    NotInstalled {
        kind: String,
        name: String,
        version: String,
    },
    #[error("package `{name}` has no entrypoint")]
    MissingEntrypoint { name: String },
    #[error("invalid package source: {message}")]
    Source { message: String },
    #[error("failed to download {url}: {message}")]
    Download { url: String, message: String },
    #[error("checksum mismatch for {url}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        url: String,
        expected: String,
        actual: String,
    },
    #[error("unsupported archive {name}: {message}")]
    Archive { name: String, message: String },
    #[error("invalid installed package `{name}`: {message}")]
    InvalidInstalled { name: String, message: String },
    #[error("failed to access package files: {message}")]
    Io { message: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallRecord {
    schema: u32,
    #[serde(default)]
    kind: Option<PackageKind>,
    name: String,
    version: String,
    variant: Option<String>,
    provides: Vec<Provide>,
    #[serde(default)]
    protocol: Option<Protocol>,
    #[serde(default)]
    wraps: Vec<Wrap>,
    entrypoint: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    env: BTreeMap<String, String>,
    #[serde(default)]
    lifecycle: DriverLifecycle,
    #[serde(default)]
    template_target: Option<String>,
    digest: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArchiveKind {
    Zip,
    Tar,
    TarGz,
    TarZst,
}

enum ArtifactLocation {
    Local {
        path: PathBuf,
        name: String,
        label: String,
    },
    Remote {
        url: String,
        name: String,
    },
}

impl ArtifactLocation {
    fn name(&self) -> &str {
        match self {
            ArtifactLocation::Local { name, .. } | ArtifactLocation::Remote { name, .. } => name,
        }
    }
}

struct TemplateSource {
    target: String,
    content: String,
}

pub async fn install_engine_package(
    package: &PackageManifest,
    registry_root: &Path,
    packages_dir: &Path,
) -> Result<InstallResult, PackagesError> {
    if package.kind != PackageKind::Engine {
        return Err(PackagesError::UnsupportedKind {
            name: package.name.clone(),
            kind: package.kind.as_str().to_string(),
        });
    }
    install_package(package, registry_root, packages_dir).await
}

pub async fn install_package(
    package: &PackageManifest,
    registry_root: &Path,
    packages_dir: &Path,
) -> Result<InstallResult, PackagesError> {
    if package.kind == PackageKind::Engine && package.template.is_some() {
        return Err(PackagesError::Source {
            message: format!(
                "engine package `{}` must not define a config template",
                package.name
            ),
        });
    }
    if !is_safe_component(&package.name) {
        return Err(PackagesError::Source {
            message: format!("invalid package name `{}`", package.name),
        });
    }
    let entrypoint =
        package
            .entrypoint
            .as_deref()
            .ok_or_else(|| PackagesError::MissingEntrypoint {
                name: package.name.clone(),
            })?;
    if entrypoint.trim().is_empty() {
        return Err(PackagesError::Source {
            message: format!("package `{}` has a blank entrypoint", package.name),
        });
    }
    let entrypoint_relative =
        safe_relative_path(entrypoint).map_err(|message| PackagesError::Source {
            message: format!(
                "invalid entrypoint `{entrypoint}` for package `{}`: {message}",
                package.name
            ),
        })?;
    let template_source = load_template_source(package, registry_root)?;
    let template_target = template_source.as_ref().map(|source| source.target.clone());
    let target = packages_dir
        .join(package.kind.as_str())
        .join(&package.name)
        .join(package.version.to_string());
    let parent = target
        .parent()
        .ok_or_else(|| PackagesError::Io {
            message: format!(
                "package target directory `{}` has no parent",
                target.display()
            ),
        })?
        .to_path_buf();
    if target.join("install.json").exists() {
        let template_matches = match &template_source {
            Some(source) => template_file_matches(&target, &source.content),
            None => true,
        };
        if let Ok(installed) =
            load_installed_at(&target, package.kind, &package.name, &package.version)
            && installed.kind == package.kind
            && installed.variant == package.variant
            && installed.provides == package.provides
            && installed.protocol == package.protocol
            && installed.wraps == package.wraps
            && installed.entrypoint == package.entrypoint
            && installed.args == package.args
            && installed.env == package.env
            && installed.lifecycle == package.lifecycle
            && installed.template_target == template_target
            && template_matches
            && declared_digest(package)
                .is_none_or(|expected| installed.digest.eq_ignore_ascii_case(&expected))
        {
            return Ok(InstallResult {
                package: installed,
                already_installed: true,
            });
        }
        remove_path(&target)?;
    } else if target.exists() {
        remove_path(&target)?;
    }
    let location = localize_artifact(package, registry_root)?;
    let artifact_name = location.name().to_string();
    let archive_kind = archive_kind(&artifact_name).ok_or_else(|| PackagesError::Archive {
        name: artifact_name.clone(),
        message: "unsupported archive format".to_string(),
    })?;
    let expected_sha = package
        .source
        .sha256
        .as_deref()
        .map(|value| value.to_ascii_lowercase());
    if expected_sha.is_none() && !matches!(&location, ArtifactLocation::Local { .. }) {
        return Err(PackagesError::Source {
            message: format!("package `{}` remote source requires sha256", package.name),
        });
    }
    fs::create_dir_all(&parent).map_err(|error| PackagesError::Io {
        message: format!("failed to create package directory: {error}"),
    })?;
    let staging = tempfile::Builder::new()
        .prefix(".staging-")
        .tempdir_in(&parent)
        .map_err(|error| PackagesError::Io {
            message: format!("failed to create staging directory: {error}"),
        })?;
    let files_root = staging.path().join("files");
    fs::create_dir_all(&files_root).map_err(|error| PackagesError::Io {
        message: format!("failed to create package files directory: {error}"),
    })?;
    let (artifact_path, actual_sha) = match &location {
        ArtifactLocation::Local { path, label, .. } => {
            let actual_sha = hash_local_file(path)?;
            verify_checksum(label, expected_sha.as_deref(), &actual_sha)?;
            (path.clone(), actual_sha)
        }
        ArtifactLocation::Remote { url, .. } => {
            let path = staging.path().join("artifact");
            let actual_sha = download_artifact(url, &path).await?;
            verify_checksum(url, expected_sha.as_deref(), &actual_sha)?;
            (path, actual_sha)
        }
    };
    extract_archive(archive_kind, &artifact_name, &artifact_path, &files_root)?;
    if matches!(&location, ArtifactLocation::Remote { .. }) {
        fs::remove_file(&artifact_path).map_err(|error| PackagesError::Io {
            message: format!("failed to remove downloaded artifact: {error}"),
        })?;
    }
    let entrypoint_path = files_root.join(&entrypoint_relative);
    let files_canonical = fs::canonicalize(&files_root).map_err(|error| PackagesError::Io {
        message: format!("failed to resolve package files root: {error}"),
    })?;
    let entrypoint_canonical =
        fs::canonicalize(&entrypoint_path).map_err(|error| PackagesError::Io {
            message: format!(
                "package entrypoint `{entrypoint}` is missing from the archive: {error}"
            ),
        })?;
    if !entrypoint_canonical.starts_with(&files_canonical) {
        return Err(PackagesError::Archive {
            name: artifact_name.clone(),
            message: format!("package entrypoint `{entrypoint}` escapes the extracted files"),
        });
    }
    let metadata = fs::metadata(&entrypoint_canonical).map_err(|error| PackagesError::Io {
        message: format!("package entrypoint `{entrypoint}` is missing from the archive: {error}"),
    })?;
    if !metadata.is_file() {
        return Err(PackagesError::Io {
            message: format!("package entrypoint `{entrypoint}` is not a regular file"),
        });
    }
    let mut permissions = metadata.permissions();
    permissions.set_mode(permissions.mode() | 0o111);
    fs::set_permissions(&entrypoint_canonical, permissions).map_err(|error| PackagesError::Io {
        message: format!("failed to mark entrypoint executable: {error}"),
    })?;
    if let Some(source) = &template_source {
        modelcruise_store::write_atomic(
            &staging.path().join("template"),
            source.content.as_bytes(),
        )
        .map_err(|error| PackagesError::Io {
            message: format!("failed to write package template: {error}"),
        })?;
    }
    let digest = format!("sha256:{actual_sha}");
    let record = InstallRecord {
        schema: 1,
        kind: Some(package.kind),
        name: package.name.clone(),
        version: package.version.to_string(),
        variant: package.variant.clone(),
        provides: package.provides.clone(),
        protocol: package.protocol,
        wraps: package.wraps.clone(),
        entrypoint: package.entrypoint.clone(),
        args: package.args.clone(),
        env: package.env.clone(),
        lifecycle: package.lifecycle.clone(),
        template_target: template_target.clone(),
        digest: digest.clone(),
    };
    let record_bytes = serde_json::to_vec_pretty(&record).map_err(|error| PackagesError::Io {
        message: format!("failed to serialize install record: {error}"),
    })?;
    modelcruise_store::write_atomic(&staging.path().join("install.json"), &record_bytes).map_err(
        |error| PackagesError::Io {
            message: format!("failed to write install record: {error}"),
        },
    )?;
    let staging_path = staging.keep();
    if let Err(error) = remove_path(&target) {
        let _ = fs::remove_dir_all(&staging_path);
        return Err(error);
    }
    if let Err(error) = fs::rename(&staging_path, &target) {
        let _ = fs::remove_dir_all(&staging_path);
        return Err(PackagesError::Io {
            message: format!("failed to move package into place: {error}"),
        });
    }
    let files_root = target.join("files");
    let package_root = target.clone();
    let installed = InstalledPackage {
        kind: package.kind,
        name: package.name.clone(),
        version: package.version.clone(),
        variant: package.variant.clone(),
        provides: package.provides.clone(),
        protocol: package.protocol,
        wraps: package.wraps.clone(),
        entrypoint: package.entrypoint.clone(),
        args: package.args.clone(),
        env: package.env.clone(),
        lifecycle: package.lifecycle.clone(),
        template_target,
        digest,
        files_root,
        package_root,
    };
    Ok(InstallResult {
        package: installed,
        already_installed: false,
    })
}

pub fn list_installed(packages_dir: &Path) -> Result<Vec<InstalledPackage>, PackagesError> {
    let mut installed = Vec::new();
    for kind in [PackageKind::Engine, PackageKind::Driver] {
        let kind_dir = packages_dir.join(kind.as_str());
        let names = match fs::read_dir(&kind_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(PackagesError::Io {
                    message: format!("failed to read installed packages: {error}"),
                });
            }
        };
        for name_entry in names {
            let name_entry = name_entry.map_err(|error| PackagesError::Io {
                message: format!("failed to read installed packages: {error}"),
            })?;
            let name_path = name_entry.path();
            if !name_path.is_dir() {
                continue;
            }
            let package_name = name_entry.file_name().to_string_lossy().into_owned();
            if package_name.starts_with('.') {
                continue;
            }
            let versions = fs::read_dir(&name_path).map_err(|error| PackagesError::Io {
                message: format!("failed to read installed packages: {error}"),
            })?;
            for version_entry in versions {
                let version_entry = version_entry.map_err(|error| PackagesError::Io {
                    message: format!("failed to read installed packages: {error}"),
                })?;
                let version_path = version_entry.path();
                if !version_path.is_dir() {
                    continue;
                }
                let version_name = version_entry.file_name().to_string_lossy().into_owned();
                if version_name.starts_with('.') {
                    continue;
                }
                if !version_path.join("install.json").exists() {
                    continue;
                }
                let version = Version::parse(&version_name).map_err(|error| {
                    PackagesError::InvalidInstalled {
                        name: package_name.clone(),
                        message: format!("invalid version directory {version_name}: {error}"),
                    }
                })?;
                installed.push(load_installed_at(
                    &version_path,
                    kind,
                    &package_name,
                    &version,
                )?);
            }
        }
    }
    installed.sort_by_key(|package| {
        (
            package.kind.as_str(),
            package.name.clone(),
            package.version.clone(),
        )
    });
    Ok(installed)
}

pub fn find_installed_kind(
    packages_dir: &Path,
    kind: PackageKind,
    name: &str,
    version: &Version,
) -> Result<Option<InstalledPackage>, PackagesError> {
    if !is_safe_component(name) {
        return Ok(None);
    }
    let dir = packages_dir
        .join(kind.as_str())
        .join(name)
        .join(version.to_string());
    if !dir.join("install.json").exists() {
        return Ok(None);
    }
    load_installed_at(&dir, kind, name, version).map(Some)
}

pub fn find_installed(
    packages_dir: &Path,
    name: &str,
    version: &Version,
) -> Result<Option<InstalledPackage>, PackagesError> {
    find_installed_kind(packages_dir, PackageKind::Engine, name, version)
}

pub fn remove_installed(
    packages_dir: &Path,
    kind: PackageKind,
    name: &str,
    version: &Version,
) -> Result<InstalledPackage, PackagesError> {
    let not_installed = || PackagesError::NotInstalled {
        kind: kind.as_str().to_string(),
        name: name.to_string(),
        version: version.to_string(),
    };
    if !is_safe_component(name) {
        return Err(not_installed());
    }
    let relative = Path::new(kind.as_str())
        .join(name)
        .join(version.to_string());
    if path_contains_symlink(packages_dir, &relative)? {
        return Err(not_installed());
    }
    let dir = packages_dir.join(&relative);
    if !dir.join("install.json").exists() {
        return Err(not_installed());
    }
    let installed = load_installed_at(&dir, kind, name, version)?;
    remove_path(&dir)?;
    if let Some(parent) = dir.parent() {
        let _ = fs::remove_dir(parent);
    }
    Ok(installed)
}

fn load_installed_at(
    dir: &Path,
    expected_kind: PackageKind,
    expected_name: &str,
    expected_version: &Version,
) -> Result<InstalledPackage, PackagesError> {
    let invalid = |message: String| PackagesError::InvalidInstalled {
        name: expected_name.to_string(),
        message,
    };
    let record_path = dir.join("install.json");
    let text = fs::read_to_string(&record_path)
        .map_err(|error| invalid(format!("failed to read install.json: {error}")))?;
    let record: InstallRecord = serde_json::from_str(&text)
        .map_err(|error| invalid(format!("invalid install.json: {error}")))?;
    if record.schema != 1 {
        return Err(invalid(format!(
            "unsupported install schema {}",
            record.schema
        )));
    }
    let kind = record.kind.unwrap_or(expected_kind);
    if kind != expected_kind {
        return Err(invalid(format!(
            "installed kind {} does not match directory kind {}",
            kind.as_str(),
            expected_kind.as_str()
        )));
    }
    let version = Version::parse(&record.version)
        .map_err(|error| invalid(format!("invalid version `{}`: {error}", record.version)))?;
    if record.name.as_str() != expected_name {
        return Err(invalid(format!(
            "installed name `{}` does not match `{expected_name}`",
            record.name
        )));
    }
    if version != *expected_version {
        return Err(invalid(format!(
            "installed version `{}` does not match `{expected_version}`",
            record.version
        )));
    }
    if !is_valid_digest(&record.digest) {
        return Err(invalid(format!("invalid digest `{}`", record.digest)));
    }
    if record
        .provides
        .iter()
        .any(|provide| provide.engine.trim().is_empty() || provide.version.trim().is_empty())
    {
        return Err(invalid("provides entries must not be blank".to_string()));
    }
    if record
        .variant
        .as_deref()
        .is_some_and(|variant| variant.trim().is_empty())
    {
        return Err(invalid("variant must not be blank".to_string()));
    }
    if record.args.iter().any(|arg| arg.trim().is_empty()) {
        return Err(invalid("args entries must not be blank".to_string()));
    }
    for (key, value) in &record.env {
        if !is_valid_env_name(key) {
            return Err(invalid(format!("invalid env variable name `{key}`")));
        }
        if value.contains('\0') {
            return Err(invalid(format!(
                "env variable `{key}` must not contain NUL characters"
            )));
        }
    }
    if record
        .lifecycle
        .ready_path
        .as_deref()
        .is_some_and(|path| path.trim().is_empty())
    {
        return Err(invalid(
            "lifecycle ready_path must not be blank".to_string(),
        ));
    }
    if record.lifecycle.ready_timeout_secs == Some(0)
        || record.lifecycle.shutdown_grace_secs == Some(0)
    {
        return Err(invalid(
            "lifecycle timeouts must be greater than 0".to_string(),
        ));
    }
    if let Some(target) = record.template_target.as_deref()
        && !is_safe_component(target)
    {
        return Err(invalid(format!("invalid template target {target}")));
    }
    let entrypoint = record
        .entrypoint
        .clone()
        .ok_or_else(|| invalid("entrypoint is missing".to_string()))?;
    let relative = safe_relative_path(&entrypoint)
        .map_err(|message| invalid(format!("invalid entrypoint `{entrypoint}`: {message}")))?;
    let files_root = dir.join("files");
    if !files_root.is_dir() {
        return Err(invalid("files directory is missing".to_string()));
    }
    if !files_root.join(&relative).is_file() {
        return Err(invalid(format!("entrypoint `{entrypoint}` is missing")));
    }
    let package_root = dir.to_path_buf();
    Ok(InstalledPackage {
        kind,
        name: record.name,
        version,
        variant: record.variant,
        provides: record.provides,
        protocol: record.protocol,
        wraps: record.wraps,
        entrypoint: record.entrypoint,
        args: record.args,
        env: record.env,
        lifecycle: record.lifecycle,
        template_target: record.template_target,
        digest: record.digest,
        files_root,
        package_root,
    })
}

fn is_valid_digest(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|digest| {
        digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

fn is_valid_env_name(value: &str) -> bool {
    let mut bytes = value.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn is_safe_component(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && !name.contains('/') && !name.contains('\\')
}

fn path_contains_symlink(base: &Path, relative: &Path) -> Result<bool, PackagesError> {
    let mut current = base.to_path_buf();
    for component in relative.components() {
        if let Component::Normal(part) = component {
            current.push(part);
            match fs::symlink_metadata(&current) {
                Ok(metadata) if metadata.file_type().is_symlink() => return Ok(true),
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                Err(error) => {
                    return Err(PackagesError::Io {
                        message: format!("failed to inspect installed package path: {error}"),
                    });
                }
            }
        }
    }
    Ok(false)
}

fn remove_path(path: &Path) -> Result<(), PackagesError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            let result = if metadata.is_dir() {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            };
            result.map_err(|error| PackagesError::Io {
                message: format!("failed to remove {}: {error}", path.display()),
            })
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(PackagesError::Io {
            message: format!("failed to access {}: {error}", path.display()),
        }),
    }
}

fn match_archive(
    kind: ArchiveKind,
    name: &str,
    artifact: &Path,
    files_root: &Path,
) -> Result<(), PackagesError> {
    match kind {
        ArchiveKind::Zip => extract_zip(name, artifact, files_root),
        ArchiveKind::Tar => {
            let file = fs::File::open(artifact).map_err(|error| PackagesError::Archive {
                name: name.to_string(),
                message: format!("failed to open archive: {error}"),
            })?;
            extract_tar(tar::Archive::new(file), name, files_root)
        }
        ArchiveKind::TarGz => {
            let file = fs::File::open(artifact).map_err(|error| PackagesError::Archive {
                name: name.to_string(),
                message: format!("failed to open archive: {error}"),
            })?;
            extract_tar(tar::Archive::new(GzDecoder::new(file)), name, files_root)
        }
        ArchiveKind::TarZst => {
            let file = fs::File::open(artifact).map_err(|error| PackagesError::Archive {
                name: name.to_string(),
                message: format!("failed to open archive: {error}"),
            })?;
            let decoder =
                zstd::stream::read::Decoder::new(file).map_err(|error| PackagesError::Archive {
                    name: name.to_string(),
                    message: format!("failed to read zstd archive: {error}"),
                })?;
            extract_tar(tar::Archive::new(decoder), name, files_root)
        }
    }
}

#[derive(Debug)]
enum LimitedCopyError {
    LimitExceeded,
    Io(std::io::Error),
}

fn copy_limited<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    limit: u64,
) -> Result<u64, LimitedCopyError> {
    let mut copied = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = reader.read(&mut buffer).map_err(LimitedCopyError::Io)?;
        if read == 0 {
            break;
        }
        let read = read as u64;
        if read > limit - copied {
            return Err(LimitedCopyError::LimitExceeded);
        }
        writer
            .write_all(&buffer[..read as usize])
            .map_err(LimitedCopyError::Io)?;
        copied += read;
    }
    Ok(copied)
}

fn limited_copy_error(
    name: &str,
    raw_name: &str,
    limit: u64,
    error: LimitedCopyError,
) -> PackagesError {
    match error {
        LimitedCopyError::LimitExceeded => PackagesError::Archive {
            name: name.to_string(),
            message: format!(
                "entry `{raw_name}` exceeds the remaining uncompressed size limit of {limit} bytes"
            ),
        },
        LimitedCopyError::Io(error) => PackagesError::Archive {
            name: name.to_string(),
            message: format!("failed to extract `{raw_name}`: {error}"),
        },
    }
}

fn extract_zip(name: &str, artifact: &Path, files_root: &Path) -> Result<(), PackagesError> {
    let file = fs::File::open(artifact).map_err(|error| PackagesError::Archive {
        name: name.to_string(),
        message: format!("failed to open zip archive: {error}"),
    })?;
    let mut archive = zip::ZipArchive::new(file).map_err(|error| PackagesError::Archive {
        name: name.to_string(),
        message: format!("failed to read zip archive: {error}"),
    })?;
    let entry_count = archive.len();
    if entry_count > MAX_ARCHIVE_ENTRIES {
        return Err(PackagesError::Archive {
            name: name.to_string(),
            message: format!(
                "zip archive has {entry_count} entries, exceeding the limit of {MAX_ARCHIVE_ENTRIES} entries"
            ),
        });
    }
    let mut declared_bytes = 0_u64;
    let mut extracted_bytes = 0_u64;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| PackagesError::Archive {
                name: name.to_string(),
                message: format!("failed to read zip entry: {error}"),
            })?;
        let raw_name = entry.name().to_string();
        let relative = match normalize_archive_member(&raw_name) {
            Ok(Some(relative)) => relative,
            Ok(None) => continue,
            Err(message) => {
                return Err(PackagesError::Archive {
                    name: name.to_string(),
                    message: format!("unsafe zip entry `{raw_name}`: {message}"),
                });
            }
        };
        if entry.is_symlink() {
            return Err(PackagesError::Archive {
                name: name.to_string(),
                message: format!("symlink entries are not allowed in zip archive: `{raw_name}`"),
            });
        }
        let unix_mode = entry.unix_mode();
        let kind_bits = unix_mode.map(|mode| mode & 0o170000).unwrap_or(0);
        if entry.is_dir() || kind_bits == 0o040000 {
            check_no_symlink_ancestors(files_root, &relative)
                .and_then(|()| check_destination_not_symlink(files_root, &relative))
                .map_err(|message| PackagesError::Archive {
                    name: name.to_string(),
                    message: format!("unsafe zip entry `{raw_name}`: {message}"),
                })?;
            fs::create_dir_all(files_root.join(&relative)).map_err(|error| {
                PackagesError::Archive {
                    name: name.to_string(),
                    message: format!("failed to create directory for `{raw_name}`: {error}"),
                }
            })?;
            continue;
        }
        if kind_bits != 0 && kind_bits != 0o100000 {
            return Err(PackagesError::Archive {
                name: name.to_string(),
                message: format!("unsupported zip entry type for `{raw_name}`"),
            });
        }
        check_no_symlink_ancestors(files_root, &relative)
            .and_then(|()| check_destination_not_symlink(files_root, &relative))
            .map_err(|message| PackagesError::Archive {
                name: name.to_string(),
                message: format!("unsafe zip entry `{raw_name}`: {message}"),
            })?;
        let declared = entry.size();
        if declared > MAX_ENTRY_BYTES {
            return Err(PackagesError::Archive {
                name: name.to_string(),
                message: format!(
                    "zip entry `{raw_name}` declares {declared} bytes, exceeding the per-entry limit of {MAX_ENTRY_BYTES} bytes"
                ),
            });
        }
        match declared_bytes.checked_add(declared) {
            Some(total) if total <= MAX_ARCHIVE_UNCOMPRESSED_BYTES => declared_bytes = total,
            _ => {
                return Err(PackagesError::Archive {
                    name: name.to_string(),
                    message: format!(
                        "zip archive declares uncompressed data exceeding the limit of {MAX_ARCHIVE_UNCOMPRESSED_BYTES} bytes"
                    ),
                });
            }
        }
        let dest = files_root.join(&relative);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|error| PackagesError::Archive {
                name: name.to_string(),
                message: format!("failed to create directory for `{raw_name}`: {error}"),
            })?;
        }
        let mut output = fs::File::create(&dest).map_err(|error| PackagesError::Archive {
            name: name.to_string(),
            message: format!("failed to create `{raw_name}`: {error}"),
        })?;
        let remaining = MAX_ARCHIVE_UNCOMPRESSED_BYTES - extracted_bytes;
        let entry_limit = remaining.min(MAX_ENTRY_BYTES);
        let copied = copy_limited(&mut entry, &mut output, entry_limit)
            .map_err(|error| limited_copy_error(name, &raw_name, entry_limit, error))?;
        extracted_bytes += copied;
        drop(output);
        let executable = unix_mode.is_some_and(|mode| mode & 0o111 != 0);
        set_file_permissions(&dest, executable).map_err(|error| PackagesError::Archive {
            name: name.to_string(),
            message: format!("failed to set permissions for `{raw_name}`: {error}"),
        })?;
    }
    Ok(())
}

fn extract_tar<R: Read>(
    mut archive: tar::Archive<R>,
    name: &str,
    files_root: &Path,
) -> Result<(), PackagesError> {
    let entries = archive.entries().map_err(|error| PackagesError::Archive {
        name: name.to_string(),
        message: format!("failed to read archive: {error}"),
    })?;
    let mut entry_count = 0_usize;
    let mut declared_bytes = 0_u64;
    let mut extracted_bytes = 0_u64;
    for entry in entries {
        let mut entry = entry.map_err(|error| PackagesError::Archive {
            name: name.to_string(),
            message: format!("failed to read archive entry: {error}"),
        })?;
        entry_count += 1;
        if entry_count > MAX_ARCHIVE_ENTRIES {
            return Err(PackagesError::Archive {
                name: name.to_string(),
                message: format!("tar archive exceeds the limit of {MAX_ARCHIVE_ENTRIES} entries"),
            });
        }
        let path_bytes = entry.path_bytes();
        let raw_path = String::from_utf8_lossy(&path_bytes).into_owned();
        let relative = match normalize_archive_member(&raw_path) {
            Ok(Some(relative)) => relative,
            Ok(None) => continue,
            Err(message) => {
                return Err(PackagesError::Archive {
                    name: name.to_string(),
                    message: format!("unsafe archive entry `{raw_path}`: {message}"),
                });
            }
        };
        let entry_type = entry.header().entry_type();
        let dest = files_root.join(&relative);
        match entry_type {
            tar::EntryType::Directory => {
                check_no_symlink_ancestors(files_root, &relative)
                    .and_then(|()| check_destination_not_symlink(files_root, &relative))
                    .map_err(|message| PackagesError::Archive {
                        name: name.to_string(),
                        message: format!("unsafe archive entry `{raw_path}`: {message}"),
                    })?;
                fs::create_dir_all(&dest).map_err(|error| PackagesError::Archive {
                    name: name.to_string(),
                    message: format!("failed to create directory for `{raw_path}`: {error}"),
                })?;
            }
            tar::EntryType::Regular | tar::EntryType::Continuous => {
                let mode = entry
                    .header()
                    .mode()
                    .map_err(|error| PackagesError::Archive {
                        name: name.to_string(),
                        message: format!("missing mode for `{raw_path}`: {error}"),
                    })?;
                let declared = entry.size();
                if declared > MAX_ENTRY_BYTES {
                    return Err(PackagesError::Archive {
                        name: name.to_string(),
                        message: format!(
                            "tar entry `{raw_path}` declares {declared} bytes, exceeding the per-entry limit of {MAX_ENTRY_BYTES} bytes"
                        ),
                    });
                }
                match declared_bytes.checked_add(declared) {
                    Some(total) if total <= MAX_ARCHIVE_UNCOMPRESSED_BYTES => {
                        declared_bytes = total
                    }
                    _ => {
                        return Err(PackagesError::Archive {
                            name: name.to_string(),
                            message: format!(
                                "tar archive declares uncompressed data exceeding the limit of {MAX_ARCHIVE_UNCOMPRESSED_BYTES} bytes"
                            ),
                        });
                    }
                }
                check_no_symlink_ancestors(files_root, &relative)
                    .and_then(|()| check_destination_not_symlink(files_root, &relative))
                    .map_err(|message| PackagesError::Archive {
                        name: name.to_string(),
                        message: format!("unsafe archive entry `{raw_path}`: {message}"),
                    })?;
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent).map_err(|error| PackagesError::Archive {
                        name: name.to_string(),
                        message: format!("failed to create directory for `{raw_path}`: {error}"),
                    })?;
                }
                let mut output =
                    fs::File::create(&dest).map_err(|error| PackagesError::Archive {
                        name: name.to_string(),
                        message: format!("failed to create `{raw_path}`: {error}"),
                    })?;
                let remaining = MAX_ARCHIVE_UNCOMPRESSED_BYTES - extracted_bytes;
                let entry_limit = remaining.min(MAX_ENTRY_BYTES);
                let copied = copy_limited(&mut entry, &mut output, entry_limit)
                    .map_err(|error| limited_copy_error(name, &raw_path, entry_limit, error))?;
                extracted_bytes += copied;
                drop(output);
                set_file_permissions(&dest, mode & 0o111 != 0).map_err(|error| {
                    PackagesError::Archive {
                        name: name.to_string(),
                        message: format!("failed to set permissions for `{raw_path}`: {error}"),
                    }
                })?;
            }
            tar::EntryType::Symlink => {
                let link_bytes = entry
                    .link_name_bytes()
                    .ok_or_else(|| PackagesError::Archive {
                        name: name.to_string(),
                        message: format!("symlink entry `{raw_path}` has no target"),
                    })?;
                let target = String::from_utf8_lossy(&link_bytes).into_owned();
                check_no_symlink_ancestors(files_root, &relative).map_err(|message| {
                    PackagesError::Archive {
                        name: name.to_string(),
                        message: format!("unsafe symlink `{raw_path}`: {message}"),
                    }
                })?;
                validate_symlink_target(files_root, &relative, &target).map_err(|message| {
                    PackagesError::Archive {
                        name: name.to_string(),
                        message: format!("unsafe symlink `{raw_path}` -> `{target}`: {message}"),
                    }
                })?;
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent).map_err(|error| PackagesError::Archive {
                        name: name.to_string(),
                        message: format!("failed to create directory for `{raw_path}`: {error}"),
                    })?;
                }
                remove_dest_for_link(&dest).map_err(|error| PackagesError::Archive {
                    name: name.to_string(),
                    message: format!("failed to prepare symlink `{raw_path}`: {error}"),
                })?;
                std::os::unix::fs::symlink(&target, &dest).map_err(|error| {
                    PackagesError::Archive {
                        name: name.to_string(),
                        message: format!("failed to create symlink `{raw_path}`: {error}"),
                    }
                })?;
            }
            tar::EntryType::Link => {
                let link_bytes = entry
                    .link_name_bytes()
                    .ok_or_else(|| PackagesError::Archive {
                        name: name.to_string(),
                        message: format!("hard link entry `{raw_path}` has no target"),
                    })?;
                let target = String::from_utf8_lossy(&link_bytes).into_owned();
                let target_relative = match normalize_archive_member(&target) {
                    Ok(Some(relative)) => relative,
                    Ok(None) => {
                        return Err(PackagesError::Archive {
                            name: name.to_string(),
                            message: format!(
                                "unsafe hard link `{raw_path}` -> `{target}`: empty target"
                            ),
                        });
                    }
                    Err(message) => {
                        return Err(PackagesError::Archive {
                            name: name.to_string(),
                            message: format!(
                                "unsafe hard link `{raw_path}` -> `{target}`: {message}"
                            ),
                        });
                    }
                };
                check_no_symlink_ancestors(files_root, &relative)
                    .and_then(|()| check_destination_not_symlink(files_root, &relative))
                    .map_err(|message| PackagesError::Archive {
                        name: name.to_string(),
                        message: format!("unsafe hard link `{raw_path}`: {message}"),
                    })?;
                check_no_symlink_ancestors(files_root, &target_relative).map_err(|message| {
                    PackagesError::Archive {
                        name: name.to_string(),
                        message: format!("unsafe hard link `{raw_path}` -> `{target}`: {message}"),
                    }
                })?;
                let source = files_root.join(&target_relative);
                match fs::symlink_metadata(&source) {
                    Ok(metadata) if metadata.is_file() => {}
                    Ok(_) => {
                        return Err(PackagesError::Archive {
                            name: name.to_string(),
                            message: format!(
                                "unsafe hard link `{raw_path}` -> `{target}`: target is not a regular file"
                            ),
                        });
                    }
                    Err(error) => {
                        return Err(PackagesError::Archive {
                            name: name.to_string(),
                            message: format!(
                                "failed to resolve hard link `{raw_path}` -> `{target}`: {error}"
                            ),
                        });
                    }
                }
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent).map_err(|error| PackagesError::Archive {
                        name: name.to_string(),
                        message: format!("failed to create directory for `{raw_path}`: {error}"),
                    })?;
                }
                remove_dest_for_link(&dest).map_err(|error| PackagesError::Archive {
                    name: name.to_string(),
                    message: format!("failed to prepare hard link `{raw_path}`: {error}"),
                })?;
                fs::hard_link(&source, &dest).map_err(|error| PackagesError::Archive {
                    name: name.to_string(),
                    message: format!(
                        "failed to create hard link `{raw_path}` -> `{target}`: {error}"
                    ),
                })?;
            }
            tar::EntryType::GNULongName
            | tar::EntryType::GNULongLink
            | tar::EntryType::XHeader
            | tar::EntryType::XGlobalHeader => {}
            _ => {
                return Err(PackagesError::Archive {
                    name: name.to_string(),
                    message: format!("unsupported archive entry type for `{raw_path}`"),
                });
            }
        }
    }
    Ok(())
}

fn extract_archive(
    kind: ArchiveKind,
    name: &str,
    artifact: &Path,
    files_root: &Path,
) -> Result<(), PackagesError> {
    match_archive(kind, name, artifact, files_root)?;
    validate_extracted_tree(files_root, name)
}

fn set_file_permissions(path: &Path, executable: bool) -> std::io::Result<()> {
    let mode = if executable { 0o755 } else { 0o644 };
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

fn remove_dest_for_link(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.is_dir() {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn check_no_symlink_ancestors(files_root: &Path, relative: &Path) -> Result<(), String> {
    let Some(parent) = relative.parent() else {
        return Ok(());
    };
    if parent.as_os_str().is_empty() {
        return Ok(());
    }
    let mut current = files_root.to_path_buf();
    for component in parent.components() {
        if let Component::Normal(part) = component {
            current.push(part);
            match fs::symlink_metadata(&current) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(format!(
                        "path `{}` traverses an existing symlink",
                        relative.display()
                    ));
                }
                Ok(metadata) if !metadata.is_dir() => {
                    return Err(format!(
                        "path `{}` has a non-directory ancestor",
                        relative.display()
                    ));
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(error) => {
                    return Err(format!(
                        "failed to inspect `{}`: {error}",
                        relative.display()
                    ));
                }
            }
        }
    }
    Ok(())
}

fn check_destination_not_symlink(files_root: &Path, relative: &Path) -> Result<(), String> {
    let destination = files_root.join(relative);
    match fs::symlink_metadata(&destination) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(format!(
            "path `{}` is an existing symlink",
            relative.display()
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "failed to inspect `{}`: {error}",
            relative.display()
        )),
    }
}

fn normalize_archive_member(raw: &str) -> Result<Option<PathBuf>, String> {
    if raw.is_empty() {
        return Err("entry path is empty".to_string());
    }
    if raw.contains('\0') {
        return Err("entry path contains a NUL byte".to_string());
    }
    if raw.contains('\\') {
        return Err("entry path must not contain backslashes".to_string());
    }
    if raw.starts_with('/') {
        return Err("entry path must not be absolute".to_string());
    }
    if has_windows_prefix(raw) {
        return Err("entry path must not have a drive prefix".to_string());
    }
    let mut normalized = PathBuf::new();
    for segment in raw.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return Err("entry path must not contain `..`".to_string());
        }
        if has_windows_prefix(segment) {
            return Err("entry path must not have a drive prefix".to_string());
        }
        normalized.push(segment);
    }
    if normalized.as_os_str().is_empty() {
        Ok(None)
    } else {
        Ok(Some(normalized))
    }
}

fn validate_symlink_target(files_root: &Path, member: &Path, target: &str) -> Result<(), String> {
    if target.is_empty() || target.contains('\0') {
        return Err("symlink target is empty or invalid".to_string());
    }
    if target.contains('\\') {
        return Err("symlink target must not contain backslashes".to_string());
    }
    if target.starts_with('/') {
        return Err("symlink target must not be absolute".to_string());
    }
    if has_windows_prefix(target) {
        return Err("symlink target must not have a drive prefix".to_string());
    }
    let mut stack: Vec<OsString> = Vec::new();
    if let Some(parent) = member.parent() {
        for component in parent.components() {
            if let Component::Normal(part) = component {
                stack.push(part.to_os_string());
            }
        }
    }
    let mut segments = target
        .split('/')
        .filter(|segment| !segment.is_empty())
        .peekable();
    while let Some(segment) = segments.next() {
        let last = segments.peek().is_none();
        match segment {
            "." => {}
            ".." => {
                if stack.pop().is_none() {
                    return Err("symlink target escapes archive root".to_string());
                }
            }
            other => {
                if has_windows_prefix(other) {
                    return Err("symlink target must not have a drive prefix".to_string());
                }
                stack.push(OsString::from(other));
                if !last {
                    let mut prefix = files_root.to_path_buf();
                    for part in &stack {
                        prefix.push(part.as_os_str());
                    }
                    match fs::symlink_metadata(&prefix) {
                        Ok(metadata) if metadata.file_type().is_symlink() => {
                            return Err(format!(
                                "symlink target `{target}` traverses an existing symlink"
                            ));
                        }
                        Ok(_) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => {
                            return Err(format!(
                                "failed to inspect symlink target `{target}`: {error}"
                            ));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

const MAX_SYMLINK_EXPANSIONS: usize = 32;

fn validate_extracted_tree(files_root: &Path, name: &str) -> Result<(), PackagesError> {
    check_directory_symlinks(files_root, files_root, name)
}

fn check_directory_symlinks(
    files_root: &Path,
    directory: &Path,
    name: &str,
) -> Result<(), PackagesError> {
    let entries = fs::read_dir(directory).map_err(|error| PackagesError::Archive {
        name: name.to_string(),
        message: format!("failed to inspect extracted files: {error}"),
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| PackagesError::Archive {
            name: name.to_string(),
            message: format!("failed to inspect extracted files: {error}"),
        })?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path).map_err(|error| PackagesError::Archive {
            name: name.to_string(),
            message: format!("failed to inspect extracted entry: {error}"),
        })?;
        if metadata.file_type().is_symlink() {
            let relative = path.strip_prefix(files_root).unwrap_or(&path);
            validate_symlink_resolution(files_root, &path).map_err(|message| {
                PackagesError::Archive {
                    name: name.to_string(),
                    message: format!("unsafe symlink `{}`: {message}", relative.display()),
                }
            })?;
        } else if metadata.is_dir() {
            check_directory_symlinks(files_root, &path, name)?;
        }
    }
    Ok(())
}

fn validate_symlink_resolution(files_root: &Path, link_path: &Path) -> Result<(), String> {
    let relative_link = link_path
        .strip_prefix(files_root)
        .map_err(|_| "symlink path is outside the extraction root".to_string())?;
    let mut stack: Vec<OsString> = Vec::new();
    if let Some(parent) = relative_link.parent() {
        for component in parent.components() {
            if let Component::Normal(part) = component {
                stack.push(part.to_os_string());
            }
        }
    }
    let link_target_path =
        fs::read_link(link_path).map_err(|error| format!("failed to read symlink: {error}"))?;
    let Some(link_target) = link_target_path.to_str() else {
        return Err("symlink target is not valid UTF-8".to_string());
    };
    check_link_target_syntax(link_target)?;
    let mut pending: VecDeque<String> = link_target
        .split('/')
        .filter(|segment| !segment.is_empty())
        .map(str::to_string)
        .collect();
    let mut expansions = 0usize;
    while let Some(segment) = pending.pop_front() {
        if segment == "." {
            continue;
        }
        if segment == ".." {
            if stack.pop().is_none() {
                return Err("symlink target escapes archive root".to_string());
            }
            continue;
        }
        if has_windows_prefix(&segment) {
            return Err(format!(
                "symlink target `{link_target}` traverses an invalid path component"
            ));
        }
        stack.push(OsString::from(segment));
        let mut candidate_relative = PathBuf::new();
        for part in &stack {
            candidate_relative.push(part.as_os_str());
        }
        let candidate = files_root.join(&candidate_relative);
        match fs::symlink_metadata(&candidate) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                expansions += 1;
                if expansions > MAX_SYMLINK_EXPANSIONS {
                    return Err("symlink expansion depth exceeds the limit".to_string());
                }
                stack.pop();
                let expanded_path = fs::read_link(&candidate).map_err(|error| {
                    format!(
                        "failed to read symlink `{}`: {error}",
                        candidate_relative.display()
                    )
                })?;
                let Some(expanded_target) = expanded_path.to_str() else {
                    return Err("symlink target is not valid UTF-8".to_string());
                };
                check_link_target_syntax(expanded_target)?;
                let mut merged: VecDeque<String> = expanded_target
                    .split('/')
                    .filter(|segment| !segment.is_empty())
                    .map(str::to_string)
                    .collect();
                merged.append(&mut pending);
                pending = merged;
            }
            Ok(_) => {}
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    || error.kind() == std::io::ErrorKind::NotADirectory => {}
            Err(error) => {
                return Err(format!(
                    "failed to inspect symlink target `{}`: {error}",
                    candidate_relative.display()
                ));
            }
        }
    }
    Ok(())
}

fn check_link_target_syntax(target: &str) -> Result<(), String> {
    if target.is_empty() || target.contains('\0') {
        return Err("symlink target is empty or invalid".to_string());
    }
    if target.contains('\\') {
        return Err("symlink target must not contain backslashes".to_string());
    }
    if target.starts_with('/') || Path::new(target).is_absolute() {
        return Err("symlink target must not be absolute".to_string());
    }
    if has_windows_prefix(target) {
        return Err("symlink target must not have a drive prefix".to_string());
    }
    Ok(())
}

fn safe_relative_path(raw: &str) -> Result<PathBuf, String> {
    if raw.trim().is_empty() {
        return Err("path is empty".to_string());
    }
    if raw.contains('\0') {
        return Err("path contains a NUL byte".to_string());
    }
    if raw.contains('\\') {
        return Err("path must not contain backslashes".to_string());
    }
    if has_windows_prefix(raw) {
        return Err("path must not have a drive prefix".to_string());
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return Err("path must be relative".to_string());
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            Component::ParentDir => return Err("path must not contain `..`".to_string()),
            Component::RootDir | Component::Prefix(_) => {
                return Err("path must be relative".to_string());
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err("path is empty".to_string());
    }
    Ok(normalized)
}

fn has_windows_prefix(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn archive_kind(name: &str) -> Option<ArchiveKind> {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        Some(ArchiveKind::TarGz)
    } else if lower.ends_with(".tar.zst") || lower.ends_with(".tzst") {
        Some(ArchiveKind::TarZst)
    } else if lower.ends_with(".tar") {
        Some(ArchiveKind::Tar)
    } else if lower.ends_with(".zip") {
        Some(ArchiveKind::Zip)
    } else {
        None
    }
}

fn load_template_source(
    package: &PackageManifest,
    registry_root: &Path,
) -> Result<Option<TemplateSource>, PackagesError> {
    let Some(template) = package.template.as_ref() else {
        return Ok(None);
    };
    if !is_safe_component(&template.target) {
        return Err(PackagesError::Source {
            message: format!(
                "invalid template target `{}` for package `{}`",
                template.target, package.name
            ),
        });
    }
    let relative = safe_relative_path(&template.file).map_err(|message| PackagesError::Source {
        message: format!(
            "invalid template file `{}` for package `{}`: {message}",
            template.file, package.name
        ),
    })?;
    let registry_canonical =
        fs::canonicalize(registry_root).map_err(|error| PackagesError::Source {
            message: format!("package registry root is not accessible: {error}"),
        })?;
    let definition_dir = registry_root
        .join("packages")
        .join(package.kind.as_str())
        .join(&package.name);
    let definition_canonical =
        fs::canonicalize(&definition_dir).map_err(|error| PackagesError::Source {
            message: format!(
                "package definition directory for `{}` is not accessible: {error}",
                package.name
            ),
        })?;
    if !definition_canonical.starts_with(&registry_canonical) {
        return Err(PackagesError::Source {
            message: format!(
                "package definition directory for `{}` escapes the registry root",
                package.name
            ),
        });
    }
    let definition_metadata =
        fs::metadata(&definition_canonical).map_err(|error| PackagesError::Source {
            message: format!(
                "package definition directory for `{}` is not accessible: {error}",
                package.name
            ),
        })?;
    if !definition_metadata.is_dir() {
        return Err(PackagesError::Source {
            message: format!(
                "package definition directory for `{}` is not a directory",
                package.name
            ),
        });
    }
    let source_path = definition_dir.join(&relative);
    let source_canonical =
        fs::canonicalize(&source_path).map_err(|error| PackagesError::Source {
            message: format!(
                "template file `{}` for package `{}` is not accessible: {error}",
                template.file, package.name
            ),
        })?;
    if !source_canonical.starts_with(&definition_canonical) {
        return Err(PackagesError::Source {
            message: format!(
                "template file `{}` for package `{}` escapes the package definition directory",
                template.file, package.name
            ),
        });
    }
    let metadata = fs::metadata(&source_canonical).map_err(|error| PackagesError::Source {
        message: format!(
            "template file `{}` for package `{}` is not accessible: {error}",
            template.file, package.name
        ),
    })?;
    if !metadata.is_file() {
        return Err(PackagesError::Source {
            message: format!(
                "template file `{}` for package `{}` is not a regular file",
                template.file, package.name
            ),
        });
    }
    let bytes = fs::read(&source_canonical).map_err(|error| PackagesError::Source {
        message: format!(
            "template file `{}` for package `{}` is not readable: {error}",
            template.file, package.name
        ),
    })?;
    let content = String::from_utf8(bytes).map_err(|error| PackagesError::Source {
        message: format!(
            "template file `{}` for package `{}` is not valid UTF-8: {error}",
            template.file, package.name
        ),
    })?;
    Ok(Some(TemplateSource {
        target: template.target.clone(),
        content,
    }))
}

fn template_file_matches(package_dir: &Path, expected: &str) -> bool {
    let path = package_dir.join("template");
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => fs::read(&path)
            .map(|bytes| bytes == expected.as_bytes())
            .unwrap_or(false),
        _ => false,
    }
}

fn localize_artifact(
    package: &PackageManifest,
    registry_root: &Path,
) -> Result<ArtifactLocation, PackagesError> {
    let source = &package.source;
    match source.kind {
        PackageSourceKind::Local => {
            let raw = required_source_field(source.path.as_deref(), "local", "path")?;
            let relative = safe_relative_path(raw).map_err(|message| PackagesError::Source {
                message: format!("invalid local package path `{raw}`: {message}"),
            })?;
            let root_canonical =
                fs::canonicalize(registry_root).map_err(|error| PackagesError::Source {
                    message: format!("local package registry root is not accessible: {error}"),
                })?;
            let joined = registry_root.join(&relative);
            let path = fs::canonicalize(&joined).map_err(|error| PackagesError::Source {
                message: format!("local package artifact `{raw}` is not accessible: {error}"),
            })?;
            if !path.starts_with(&root_canonical) {
                return Err(PackagesError::Source {
                    message: format!("local package artifact `{raw}` escapes the registry root"),
                });
            }
            let metadata = fs::metadata(&path).map_err(|error| PackagesError::Source {
                message: format!("local package artifact `{raw}` is not accessible: {error}"),
            })?;
            if !metadata.is_file() {
                return Err(PackagesError::Source {
                    message: format!("local package artifact `{raw}` is not a regular file"),
                });
            }
            let name = relative
                .file_name()
                .map(|value| value.to_string_lossy().into_owned())
                .filter(|value| !value.is_empty())
                .ok_or_else(|| PackagesError::Source {
                    message: format!("local package path `{raw}` has no file name"),
                })?;
            Ok(ArtifactLocation::Local {
                path,
                name,
                label: raw.to_string(),
            })
        }
        PackageSourceKind::Https => {
            let url = required_source_field(source.url.as_deref(), "https", "url")?;
            let name = https_artifact_name(url)?;
            Ok(ArtifactLocation::Remote {
                url: url.to_string(),
                name,
            })
        }
        PackageSourceKind::GithubRelease => {
            let repo = required_source_field(source.repo.as_deref(), "github-release", "repo")?;
            let tag = required_source_field(source.tag.as_deref(), "github-release", "tag")?;
            let asset = required_source_field(source.asset.as_deref(), "github-release", "asset")?;
            Ok(ArtifactLocation::Remote {
                url: github_release_url(repo, tag, asset)?,
                name: asset.to_string(),
            })
        }
        PackageSourceKind::ForgejoRelease => {
            let server =
                required_source_field(source.server.as_deref(), "forgejo-release", "server")?;
            let repo = required_source_field(source.repo.as_deref(), "forgejo-release", "repo")?;
            let tag = required_source_field(source.tag.as_deref(), "forgejo-release", "tag")?;
            let asset = required_source_field(source.asset.as_deref(), "forgejo-release", "asset")?;
            Ok(ArtifactLocation::Remote {
                url: forgejo_release_url(server, repo, tag, asset)?,
                name: asset.to_string(),
            })
        }
    }
}

fn required_source_field<'a>(
    value: Option<&'a str>,
    kind: &str,
    field: &str,
) -> Result<&'a str, PackagesError> {
    match value {
        Some(value) if !value.trim().is_empty() => Ok(value),
        _ => Err(PackagesError::Source {
            message: format!("{kind} package source is missing `{field}`"),
        }),
    }
}

fn release_path_segments<'a>(field: &str, value: &'a str) -> Result<Vec<&'a str>, PackagesError> {
    let segments: Vec<&str> = value.split('/').collect();
    if segments
        .iter()
        .any(|segment| segment.is_empty() || *segment == "." || *segment == "..")
    {
        return Err(PackagesError::Source {
            message: format!(
                "invalid release path `{value}` in `{field}`: must be a non-empty path segment list without empty, `.`, or `..` segments"
            ),
        });
    }
    Ok(segments)
}

fn github_release_url(repo: &str, tag: &str, asset: &str) -> Result<String, PackagesError> {
    let repo_segments = release_path_segments("repo", repo)?;
    let tag_segments = release_path_segments("tag", tag)?;
    let asset_segments = release_path_segments("asset", asset)?;
    let mut url =
        reqwest::Url::parse("https://github.com/").map_err(|error| PackagesError::Source {
            message: format!("invalid release path: invalid github release base URL: {error}"),
        })?;
    let Ok(mut path) = url.path_segments_mut() else {
        return Err(PackagesError::Source {
            message: "invalid release path: github release base URL cannot hold path segments"
                .to_string(),
        });
    };
    path.pop_if_empty();
    for segment in repo_segments {
        path.push(segment);
    }
    path.push("releases").push("download");
    for segment in tag_segments {
        path.push(segment);
    }
    for segment in asset_segments {
        path.push(segment);
    }
    drop(path);
    Ok(url.to_string())
}

fn forgejo_release_url(
    server: &str,
    repo: &str,
    tag: &str,
    asset: &str,
) -> Result<String, PackagesError> {
    let mut url = reqwest::Url::parse(server).map_err(|error| PackagesError::Source {
        message: format!("invalid forgejo release server `{server}`: {error}"),
    })?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(PackagesError::Source {
            message: format!(
                "invalid forgejo release server `{server}`: must be an http or https URL without credentials, query, or fragment"
            ),
        });
    }
    let repo_segments = release_path_segments("repo", repo)?;
    let tag_segments = release_path_segments("tag", tag)?;
    let asset_segments = release_path_segments("asset", asset)?;
    let Ok(mut path) = url.path_segments_mut() else {
        return Err(PackagesError::Source {
            message: format!(
                "invalid forgejo release server `{server}`: URL cannot hold path segments"
            ),
        });
    };
    path.pop_if_empty();
    for segment in repo_segments {
        path.push(segment);
    }
    path.push("releases").push("download");
    for segment in tag_segments {
        path.push(segment);
    }
    for segment in asset_segments {
        path.push(segment);
    }
    drop(path);
    Ok(url.to_string())
}

fn https_artifact_name(url: &str) -> Result<String, PackagesError> {
    let parsed = reqwest::Url::parse(url).map_err(|error| PackagesError::Source {
        message: format!("invalid package URL `{url}`: {error}"),
    })?;
    let name = parsed
        .path_segments()
        .and_then(|segments| segments.rev().find(|segment| !segment.is_empty()))
        .unwrap_or("download")
        .to_string();
    Ok(name)
}

fn verify_checksum(label: &str, expected: Option<&str>, actual: &str) -> Result<(), PackagesError> {
    if let Some(expected) = expected {
        let expected = expected.to_ascii_lowercase();
        if expected != actual {
            return Err(PackagesError::ChecksumMismatch {
                url: label.to_string(),
                expected,
                actual: actual.to_string(),
            });
        }
    }
    Ok(())
}

fn declared_digest(package: &PackageManifest) -> Option<String> {
    package
        .source
        .sha256
        .as_deref()
        .map(|value| format!("sha256:{}", value.to_ascii_lowercase()))
}

fn hash_local_file(path: &Path) -> Result<String, PackagesError> {
    let mut file = fs::File::open(path).map_err(|error| PackagesError::Io {
        message: format!("failed to open local package artifact: {error}"),
    })?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|error| PackagesError::Io {
            message: format!("failed to read local package artifact: {error}"),
        })?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

async fn download_artifact(url: &str, dest: &Path) -> Result<String, PackagesError> {
    let client = reqwest::Client::builder()
        .user_agent(concat!("modelcruise/", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() > 5 {
                attempt.error("too many redirects")
            } else if attempt.url().scheme() != "https" {
                attempt.error("redirect to non-https URL is not allowed")
            } else {
                attempt.follow()
            }
        }))
        .build()
        .map_err(|error| PackagesError::Download {
            url: url.to_string(),
            message: format!("failed to initialize http client: {error}"),
        })?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|error| PackagesError::Download {
            url: url.to_string(),
            message: reqwest_error_message(&error),
        })?;
    let status = response.status();
    if !status.is_success() {
        return Err(PackagesError::Download {
            url: url.to_string(),
            message: format!("unexpected HTTP status {status}"),
        });
    }
    if let Some(length) = response.content_length()
        && length > MAX_PACKAGE_DOWNLOAD_BYTES
    {
        return Err(PackagesError::Download {
            url: url.to_string(),
            message: format!(
                "response content length {length} exceeds the byte limit of {MAX_PACKAGE_DOWNLOAD_BYTES} bytes"
            ),
        });
    }
    let mut file = tokio::fs::File::create(dest)
        .await
        .map_err(|error| PackagesError::Io {
            message: format!("failed to create package download file: {error}"),
        })?;
    let result: Result<String, PackagesError> = async {
        let mut stream = response.bytes_stream();
        let mut hasher = Sha256::new();
        let mut downloaded = 0_u64;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|error| PackagesError::Download {
                url: url.to_string(),
                message: reqwest_error_message(&error),
            })?;
            if chunk.is_empty() {
                continue;
            }
            match downloaded.checked_add(chunk.len() as u64) {
                Some(total) if total <= MAX_PACKAGE_DOWNLOAD_BYTES => downloaded = total,
                _ => {
                    return Err(PackagesError::Download {
                        url: url.to_string(),
                        message: format!(
                            "package download exceeds the byte limit of {MAX_PACKAGE_DOWNLOAD_BYTES} bytes"
                        ),
                    });
                }
            }
            hasher.update(&chunk[..]);
            file.write_all(&chunk)
                .await
                .map_err(|error| PackagesError::Io {
                    message: format!("failed to write package download: {error}"),
                })?;
        }
        file.flush().await.map_err(|error| PackagesError::Io {
            message: format!("failed to flush package download: {error}"),
        })?;
        Ok(hex::encode(hasher.finalize()))
    }
    .await;
    if result.is_err() {
        drop(file);
        let _ = tokio::fs::remove_file(dest).await;
    }
    result
}

fn reqwest_error_message(error: &reqwest::Error) -> String {
    let mut message = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_urls_build_expected_strings() {
        assert_eq!(
            github_release_url("example/tiny-engine", "v1.0.0", "tiny-engine.tar.gz").unwrap(),
            "https://github.com/example/tiny-engine/releases/download/v1.0.0/tiny-engine.tar.gz"
        );
        assert_eq!(
            forgejo_release_url(
                "https://git.example.com/",
                "example/tiny-engine",
                "v1.0.0",
                "tiny-engine.zip"
            )
            .unwrap(),
            "https://git.example.com/example/tiny-engine/releases/download/v1.0.0/tiny-engine.zip"
        );
        assert_eq!(
            forgejo_release_url(
                "https://git.example.com/base",
                "example/tiny-engine",
                "v1",
                "tiny-engine.tar.gz"
            )
            .unwrap(),
            "https://git.example.com/base/example/tiny-engine/releases/download/v1/tiny-engine.tar.gz"
        );
    }

    #[test]
    fn release_urls_reject_invalid_paths_and_servers() {
        for (repo, tag, asset) in [
            ("", "v1", "asset"),
            ("example/", "v1", "asset"),
            ("example//repo", "v1", "asset"),
            ("example/./repo", "v1", "asset"),
            ("example/../repo", "v1", "asset"),
            ("example/repo", "", "asset"),
            ("example/repo", "v1", "a/./b"),
            ("example/repo", "v1", "a/../b"),
        ] {
            let error = github_release_url(repo, tag, asset).unwrap_err();
            let message = error.to_string();
            assert!(matches!(error, PackagesError::Source { .. }), "{message}");
            assert!(message.contains("invalid release path"), "{message}");
        }
        for server in [
            "not a url",
            "ftp://git.example.com",
            "https://user:secret@git.example.com",
            "https://git.example.com?token=1",
            "https://git.example.com/#fragment",
        ] {
            let error =
                forgejo_release_url(server, "example/repo", "v1", "asset.tar.gz").unwrap_err();
            let message = error.to_string();
            assert!(matches!(error, PackagesError::Source { .. }), "{message}");
            assert!(
                message.contains("invalid forgejo release server"),
                "{message}"
            );
        }
        let mut with_password = reqwest::Url::parse("https://git.example.com").unwrap();
        with_password.set_password(Some("secret")).unwrap();
        let error =
            forgejo_release_url(with_password.as_str(), "example/repo", "v1", "asset").unwrap_err();
        let message = error.to_string();
        assert!(matches!(error, PackagesError::Source { .. }), "{message}");
        assert!(
            message.contains("invalid forgejo release server"),
            "{message}"
        );
        assert_eq!(
            forgejo_release_url(
                "http://git.example.com:8080/",
                "example/repo",
                "v1",
                "asset.tar.gz"
            )
            .unwrap(),
            "http://git.example.com:8080/example/repo/releases/download/v1/asset.tar.gz"
        );
        for (repo, tag, asset) in [
            ("example/../repo", "v1", "asset"),
            ("example/repo", "v1", "asset/"),
            ("example/repo", ".", "asset"),
            ("example/repo", "v1", ".."),
        ] {
            let error =
                forgejo_release_url("https://git.example.com", repo, tag, asset).unwrap_err();
            let message = error.to_string();
            assert!(matches!(error, PackagesError::Source { .. }), "{message}");
            assert!(message.contains("invalid release path"), "{message}");
        }
    }

    #[test]
    fn copy_limited_enforces_tiny_limits() {
        let mut source = std::io::Cursor::new(b"0123456789".to_vec());
        let mut output = Vec::new();
        assert_eq!(copy_limited(&mut source, &mut output, 10).unwrap(), 10);
        assert_eq!(output, b"0123456789");

        let mut source = std::io::Cursor::new(b"0123456789".to_vec());
        let mut output = Vec::new();
        let error = copy_limited(&mut source, &mut output, 4).unwrap_err();
        assert!(matches!(error, LimitedCopyError::LimitExceeded));
        assert!(output.is_empty());

        let mut source = std::io::Cursor::new(Vec::new());
        let mut output = Vec::new();
        assert_eq!(copy_limited(&mut source, &mut output, 0).unwrap(), 0);
        assert!(output.is_empty());

        let mut source = std::io::Cursor::new(b"x".to_vec());
        let mut output = Vec::new();
        assert!(matches!(
            copy_limited(&mut source, &mut output, 0),
            Err(LimitedCopyError::LimitExceeded)
        ));

        let data = vec![b'a'; 100_000];
        let mut source = std::io::Cursor::new(data);
        let mut output = Vec::new();
        assert!(matches!(
            copy_limited(&mut source, &mut output, 99_999),
            Err(LimitedCopyError::LimitExceeded)
        ));
        assert!(output.len() <= 99_999);
    }

    #[test]
    fn https_artifact_name_uses_last_path_segment() {
        assert_eq!(
            https_artifact_name("https://example.com/files/tiny-engine.tar.gz?download=1").unwrap(),
            "tiny-engine.tar.gz"
        );
        assert_eq!(
            https_artifact_name("https://example.com/files/").unwrap(),
            "files"
        );
        assert_eq!(
            https_artifact_name("https://example.com").unwrap(),
            "download"
        );
        let error = https_artifact_name("not a url").unwrap_err();
        assert!(matches!(error, PackagesError::Source { .. }));
    }

    #[test]
    fn archive_kind_detects_supported_suffixes_case_insensitively() {
        assert_eq!(archive_kind("tiny.zip"), Some(ArchiveKind::Zip));
        assert_eq!(archive_kind("TINY.ZIP"), Some(ArchiveKind::Zip));
        assert_eq!(archive_kind("tiny.tar"), Some(ArchiveKind::Tar));
        assert_eq!(archive_kind("tiny.tar.gz"), Some(ArchiveKind::TarGz));
        assert_eq!(archive_kind("tiny.tgz"), Some(ArchiveKind::TarGz));
        assert_eq!(archive_kind("tiny.tar.zst"), Some(ArchiveKind::TarZst));
        assert_eq!(archive_kind("tiny.tzst"), Some(ArchiveKind::TarZst));
        assert_eq!(archive_kind("tiny.rar"), None);
        assert_eq!(archive_kind("tiny"), None);
    }

    #[test]
    fn archive_member_normalization_rejects_escapes() {
        assert_eq!(
            normalize_archive_member("./bin/engine").unwrap(),
            Some(PathBuf::from("bin/engine"))
        );
        assert_eq!(normalize_archive_member("./").unwrap(), None);
        for raw in [
            "../escape.txt",
            "a/../../escape.txt",
            "/absolute.txt",
            "C:/escape.txt",
            "bin\\escape.txt",
        ] {
            assert!(
                normalize_archive_member(raw).is_err(),
                "expected rejection: {raw}"
            );
        }
    }

    #[test]
    fn symlink_targets_must_stay_within_root() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        assert!(validate_symlink_target(root, Path::new("bin/link"), "tiny-engine").is_ok());
        assert!(validate_symlink_target(root, Path::new("bin/link"), "../share/data.txt").is_ok());
        assert!(validate_symlink_target(root, Path::new("bin/link"), "../../escape.txt").is_err());
        assert!(validate_symlink_target(root, Path::new("link"), "../escape.txt").is_err());
        assert!(validate_symlink_target(root, Path::new("link"), "/etc/passwd").is_err());
        assert!(validate_symlink_target(root, Path::new("link"), "C:/escape.txt").is_err());
        fs::create_dir_all(root.join("dir")).unwrap();
        fs::write(root.join("dir/file.txt"), b"x").unwrap();
        assert!(validate_symlink_target(root, Path::new("link"), "dir/file.txt").is_ok());
        std::os::unix::fs::symlink("dir", root.join("alias")).unwrap();
        assert!(validate_symlink_target(root, Path::new("link"), "alias").is_ok());
        assert!(validate_symlink_target(root, Path::new("link"), "alias/file.txt").is_err());
        assert!(validate_symlink_target(root, Path::new("link"), "alias/..").is_err());
    }

    #[test]
    fn symlink_ancestor_and_destination_checks_reject() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir_all(root.join("real")).unwrap();
        fs::write(root.join("real/file.txt"), b"x").unwrap();
        assert!(check_no_symlink_ancestors(root, Path::new("real/file.txt")).is_ok());
        assert!(check_no_symlink_ancestors(root, Path::new("new/file.txt")).is_ok());
        std::os::unix::fs::symlink("real", root.join("link")).unwrap();
        assert!(check_no_symlink_ancestors(root, Path::new("link/file.txt")).is_err());
        assert!(check_destination_not_symlink(root, Path::new("link")).is_err());
        assert!(check_destination_not_symlink(root, Path::new("real/file.txt")).is_ok());
    }

    #[test]
    fn extracted_symlink_validation_rejects_escapes_and_loops() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("files");
        fs::create_dir_all(&root).unwrap();
        std::os::unix::fs::symlink("missing/../ok", root.join("safe")).unwrap();
        assert!(validate_extracted_tree(&root, "test.tar").is_ok());
        fs::remove_file(root.join("safe")).unwrap();
        std::os::unix::fs::symlink("missing/../..", root.join("escape")).unwrap();
        assert!(matches!(
            validate_extracted_tree(&root, "test.tar"),
            Err(PackagesError::Archive { .. })
        ));
        fs::remove_file(root.join("escape")).unwrap();
        std::os::unix::fs::symlink("loop_b", root.join("loop_a")).unwrap();
        std::os::unix::fs::symlink("loop_a", root.join("loop_b")).unwrap();
        assert!(matches!(
            validate_extracted_tree(&root, "test.tar"),
            Err(PackagesError::Archive { .. })
        ));
    }
}
