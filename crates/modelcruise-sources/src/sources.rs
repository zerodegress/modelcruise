use std::fs;
use std::path::{Component, Path, PathBuf};

use modelcruise_core::config::Validate;
use modelcruise_core::sources_config::{SourceEntry, SourcesFile};
use modelcruise_store::Store;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::process::Command;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSummary {
    pub id: String,
    pub git: String,
    #[serde(rename = "ref")]
    pub r#ref: Option<String>,
    pub root: Option<String>,
    pub cached: bool,
    pub commit: Option<String>,
}

#[derive(Debug, Error)]
pub enum SourcesError {
    #[error("failed to read sources file: {message}")]
    Read { message: String },
    #[error("invalid sources file: {message}")]
    Invalid { message: String },
    #[error("source `{id}` already exists")]
    AlreadyExists { id: String },
    #[error("source `{id}` not found")]
    NotFound { id: String },
    #[error("git {operation} failed for `{id}`: {message}")]
    Git {
        id: String,
        operation: String,
        message: String,
    },
    #[error("source cache error for `{id}`: {message}")]
    Cache { id: String, message: String },
}

pub fn read_sources(store: &Store) -> Result<SourcesFile, SourcesError> {
    let path = store.root().join("sources.toml");
    let content = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SourcesFile {
                schema: 1,
                sources: Vec::new(),
            });
        }
        Err(error) => {
            return Err(SourcesError::Read {
                message: format!("failed to read {}: {error}", path.display()),
            });
        }
    };
    modelcruise_core::config::parse_toml::<SourcesFile>(&content).map_err(|error| {
        SourcesError::Invalid {
            message: error.to_string(),
        }
    })
}

pub fn write_sources(store: &Store, file: &SourcesFile) -> Result<(), SourcesError> {
    validate_sources_file(file)?;
    let mut table = toml::Table::new();
    table.insert(
        "schema".to_string(),
        toml::Value::Integer(i64::from(file.schema)),
    );
    let mut sources = Vec::with_capacity(file.sources.len());
    for entry in &file.sources {
        let mut item = toml::Table::new();
        item.insert("id".to_string(), toml::Value::String(entry.id.clone()));
        item.insert("git".to_string(), toml::Value::String(entry.git.clone()));
        if let Some(reference) = &entry.r#ref {
            item.insert("ref".to_string(), toml::Value::String(reference.clone()));
        }
        if let Some(root) = &entry.root {
            item.insert("root".to_string(), toml::Value::String(root.clone()));
        }
        sources.push(toml::Value::Table(item));
    }
    table.insert("sources".to_string(), toml::Value::Array(sources));
    let content =
        toml::to_string(&toml::Value::Table(table)).map_err(|error| SourcesError::Invalid {
            message: format!("failed to serialize sources file: {error}"),
        })?;
    let path = store.root().join("sources.toml");
    modelcruise_store::write_atomic(&path, content.as_bytes()).map_err(|error| {
        SourcesError::Cache {
            id: "sources.toml".to_string(),
            message: format!("failed to write sources file: {error}"),
        }
    })
}

pub async fn add_source(store: &Store, entry: SourceEntry) -> Result<SourceSummary, SourcesError> {
    validate_entry(&entry)?;
    let mut file = read_sources(store)?;
    if file.sources.iter().any(|existing| existing.id == entry.id) {
        return Err(SourcesError::AlreadyExists {
            id: entry.id.clone(),
        });
    }
    let sources_dir = store.sources_dir().to_path_buf();
    fs::create_dir_all(&sources_dir).map_err(|error| SourcesError::Cache {
        id: entry.id.clone(),
        message: format!("failed to create sources directory: {error}"),
    })?;
    let staging = tempfile::Builder::new()
        .prefix(".staging-")
        .tempdir_in(&sources_dir)
        .map_err(|error| SourcesError::Cache {
            id: entry.id.clone(),
            message: format!("failed to create staging directory: {error}"),
        })?;
    clone_into(&entry, staging.path()).await?;
    let final_dir = sources_dir.join(&entry.id);
    remove_path(&final_dir).map_err(|message| SourcesError::Cache {
        id: entry.id.clone(),
        message,
    })?;
    let staging_path = staging.keep();
    if let Err(error) = fs::rename(&staging_path, &final_dir) {
        let _ = fs::remove_dir_all(&staging_path);
        return Err(SourcesError::Cache {
            id: entry.id.clone(),
            message: format!("failed to move cloned source into cache: {error}"),
        });
    }
    file.sources.push(entry.clone());
    if let Err(error) = write_sources(store, &file) {
        let _ = fs::remove_dir_all(&final_dir);
        return Err(error);
    }
    Ok(summarize(store, &entry).await)
}

pub async fn update_source(store: &Store, id: &str) -> Result<SourceSummary, SourcesError> {
    let file = read_sources(store)?;
    let entry = file
        .sources
        .iter()
        .find(|entry| entry.id == id)
        .cloned()
        .ok_or_else(|| SourcesError::NotFound { id: id.to_string() })?;
    if let Some(reference) = entry.r#ref.as_deref() {
        validate_reference(reference)?;
    }
    let cache_dir = store.sources_dir().join(&entry.id);
    if !cache_dir.is_dir() || !cache_dir.join(".git").is_dir() {
        return Err(SourcesError::Cache {
            id: id.to_string(),
            message: "source has not been cloned".to_string(),
        });
    }
    let git_error = |operation: &str, message: String| SourcesError::Git {
        id: id.to_string(),
        operation: operation.to_string(),
        message,
    };
    let mut fetch = git_command();
    fetch
        .arg("-C")
        .arg(&cache_dir)
        .args(["fetch", "--depth", "1", "origin"]);
    if let Some(reference) = entry.r#ref.as_deref() {
        fetch.arg(reference);
    }
    run_git_command(fetch)
        .await
        .map_err(|message| git_error("fetch", message))?;
    let mut reset = git_command();
    reset
        .arg("-C")
        .arg(&cache_dir)
        .args(["reset", "--hard", "FETCH_HEAD"]);
    run_git_command(reset)
        .await
        .map_err(|message| git_error("reset", message))?;
    Ok(summarize(store, &entry).await)
}

pub async fn remove_source(store: &Store, id: &str) -> Result<SourceSummary, SourcesError> {
    let mut file = read_sources(store)?;
    let position = file
        .sources
        .iter()
        .position(|entry| entry.id == id)
        .ok_or_else(|| SourcesError::NotFound { id: id.to_string() })?;
    let entry = file.sources[position].clone();
    let summary = summarize(store, &entry).await;
    let cache_dir = store.sources_dir().join(&entry.id);
    remove_path(&cache_dir).map_err(|message| SourcesError::Cache {
        id: id.to_string(),
        message,
    })?;
    file.sources.remove(position);
    write_sources(store, &file)?;
    Ok(summary)
}

pub async fn list_sources(store: &Store) -> Result<Vec<SourceSummary>, SourcesError> {
    let file = read_sources(store)?;
    let mut summaries = Vec::with_capacity(file.sources.len());
    for entry in &file.sources {
        summaries.push(summarize(store, entry).await);
    }
    Ok(summaries)
}

pub fn registry_root(store: &Store, entry: &SourceEntry) -> Result<PathBuf, SourcesError> {
    let cache_dir = store.sources_dir().join(&entry.id);
    let Some(root) = entry.root.as_deref() else {
        return Ok(cache_dir);
    };
    let normalized = normalize_root(root).map_err(|message| SourcesError::Cache {
        id: entry.id.clone(),
        message,
    })?;
    Ok(match normalized {
        Some(relative) => cache_dir.join(relative),
        None => cache_dir,
    })
}

fn validate_entry(entry: &SourceEntry) -> Result<(), SourcesError> {
    if let Some(message) = issue_message(&entry.validate()) {
        return Err(SourcesError::Invalid { message });
    }
    if let Some(reference) = entry.r#ref.as_deref() {
        validate_reference(reference)?;
    }
    Ok(())
}

fn validate_reference(reference: &str) -> Result<(), SourcesError> {
    if reference.trim_start().starts_with('-') {
        return Err(SourcesError::Invalid {
            message: "ref must not start with '-'".to_string(),
        });
    }
    Ok(())
}

fn validate_sources_file(file: &SourcesFile) -> Result<(), SourcesError> {
    match issue_message(&file.validate()) {
        Some(message) => Err(SourcesError::Invalid { message }),
        None => Ok(()),
    }
}

fn issue_message(issues: &[modelcruise_core::config::ValidationIssue]) -> Option<String> {
    if issues.is_empty() {
        return None;
    }
    Some(
        issues
            .iter()
            .map(|issue| format!("{}: {}", issue.path, issue.message))
            .collect::<Vec<_>>()
            .join("; "),
    )
}

async fn summarize(store: &Store, entry: &SourceEntry) -> SourceSummary {
    let cache_dir = store.sources_dir().join(&entry.id);
    let cached = cache_dir.is_dir() && cache_dir.join(".git").is_dir();
    let commit = if cached {
        head_commit(&cache_dir).await
    } else {
        None
    };
    SourceSummary {
        id: entry.id.clone(),
        git: entry.git.clone(),
        r#ref: entry.r#ref.clone(),
        root: entry.root.clone(),
        cached,
        commit,
    }
}

async fn head_commit(cache_dir: &Path) -> Option<String> {
    let mut command = git_command();
    command.arg("-C").arg(cache_dir).args(["rev-parse", "HEAD"]);
    match run_git_command(command).await {
        Ok(output) if !output.is_empty() => Some(output),
        _ => None,
    }
}

async fn clone_into(entry: &SourceEntry, staging: &Path) -> Result<(), SourcesError> {
    let git_error = |operation: &str, message: String| SourcesError::Git {
        id: entry.id.clone(),
        operation: operation.to_string(),
        message,
    };
    let mut clone = git_command();
    clone.args(["clone", "--depth", "1"]);
    if let Some(reference) = entry.r#ref.as_deref() {
        clone.arg("--branch").arg(reference);
    }
    clone.arg("--").arg(&entry.git).arg(staging);
    let Err(message) = run_git_command(clone).await else {
        return Ok(());
    };
    let Some(reference) = entry.r#ref.as_deref() else {
        return Err(git_error("clone", message));
    };
    match fs::remove_dir_all(staging) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(git_error(
                "clone",
                format!("{message}; failed to clean staging directory: {error}"),
            ));
        }
    }
    if let Err(error) = fs::create_dir_all(staging) {
        return Err(git_error(
            "clone",
            format!("{message}; failed to recreate staging directory: {error}"),
        ));
    }
    let mut fallback = git_command();
    fallback
        .args(["clone", "--depth", "1", "--"])
        .arg(&entry.git)
        .arg(staging);
    run_git_command(fallback).await.map_err(|fallback_error| {
        git_error(
            "clone",
            format!("{message}; fallback clone failed: {fallback_error}"),
        )
    })?;
    let mut fetch = git_command();
    fetch
        .arg("-C")
        .arg(staging)
        .args(["fetch", "--depth", "1", "origin", reference]);
    run_git_command(fetch)
        .await
        .map_err(|fetch_error| git_error("fetch", fetch_error))?;
    let mut checkout = git_command();
    checkout
        .arg("-C")
        .arg(staging)
        .args(["checkout", "--detach", "FETCH_HEAD"]);
    run_git_command(checkout)
        .await
        .map_err(|checkout_error| git_error("checkout", checkout_error))?;
    Ok(())
}

fn git_command() -> Command {
    let mut command = Command::new("git");
    command.env("GIT_TERMINAL_PROMPT", "0");
    command.env("GIT_ALLOW_PROTOCOL", "file:git:http:https:ssh");
    command
}

async fn run_git_command(mut command: Command) -> Result<String, String> {
    let output = command
        .output()
        .await
        .map_err(|error| format!("failed to execute git: {error}"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim().to_string());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let detail = if !stderr.trim().is_empty() {
        stderr.trim().to_string()
    } else if !stdout.trim().is_empty() {
        stdout.trim().to_string()
    } else {
        format!("git exited with status {}", output.status)
    };
    Err(detail)
}

fn normalize_root(root: &str) -> Result<Option<PathBuf>, String> {
    if root.trim().is_empty() {
        return Err("registry root must not be empty".to_string());
    }
    if root.contains('\\') {
        return Err("registry root must not contain backslashes".to_string());
    }
    if has_windows_prefix(root) {
        return Err("registry root must not have a drive prefix".to_string());
    }
    let path = Path::new(root);
    if path.is_absolute() {
        return Err("registry root must be relative".to_string());
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err("registry root must not contain `..`".to_string());
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err("registry root must be relative".to_string());
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        Ok(None)
    } else {
        Ok(Some(normalized))
    }
}

fn has_windows_prefix(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn remove_path(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            let result = if metadata.is_dir() {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            };
            result.map_err(|error| format!("failed to remove {}: {error}", path.display()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("failed to access {}: {error}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::git_command;

    #[test]
    fn git_command_restricts_allowed_protocols() {
        let command = git_command();
        let envs: Vec<_> = command.as_std().get_envs().collect();
        let allowed = envs
            .iter()
            .find(|(key, _)| *key == OsStr::new("GIT_ALLOW_PROTOCOL"))
            .and_then(|(_, value)| *value);
        assert_eq!(allowed, Some(OsStr::new("file:git:http:https:ssh")));
        let prompt = envs
            .iter()
            .find(|(key, _)| *key == OsStr::new("GIT_TERMINAL_PROMPT"))
            .and_then(|(_, value)| *value);
        assert_eq!(prompt, Some(OsStr::new("0")));
    }
}
