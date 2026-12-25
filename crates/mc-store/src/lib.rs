use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("failed to create directory {path}: {source}")]
    CreateDirectory {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to write file {path}: {source}")]
    WriteFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("store root {path} is not a directory")]
    NotADirectory { path: PathBuf },
    #[error("default home directory could not be determined")]
    HomeUnavailable,
}

#[derive(Debug)]
pub struct Store {
    root: PathBuf,
    sources: PathBuf,
    models: PathBuf,
    packages: PathBuf,
    blobs: PathBuf,
    definitions: PathBuf,
    jobs: PathBuf,
    logs: PathBuf,
}

impl Store {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let root = root.into();
        if root.exists() && !root.is_dir() {
            return Err(StoreError::NotADirectory { path: root });
        }
        create_dir(&root)?;
        let sources = root.join("sources");
        let models = root.join("models");
        let packages = root.join("packages");
        let blobs = root.join("blobs");
        let definitions = root.join("definitions");
        let jobs = root.join("jobs");
        let logs = root.join("logs");
        for directory in [
            &sources,
            &models,
            &packages,
            &blobs,
            &definitions,
            &jobs,
            &logs,
        ] {
            create_dir(directory)?;
        }
        Ok(Self {
            root,
            sources,
            models,
            packages,
            blobs,
            definitions,
            jobs,
            logs,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn sources_dir(&self) -> &Path {
        &self.sources
    }

    pub fn models_dir(&self) -> &Path {
        &self.models
    }

    pub fn packages_dir(&self) -> &Path {
        &self.packages
    }

    pub fn blobs_dir(&self) -> &Path {
        &self.blobs
    }

    pub fn definitions_dir(&self) -> &Path {
        &self.definitions
    }

    pub fn jobs_dir(&self) -> &Path {
        &self.jobs
    }

    pub fn logs_dir(&self) -> &Path {
        &self.logs
    }
}

pub fn default_home() -> Result<PathBuf, StoreError> {
    resolve_default_home(std::env::var_os("MC_HOME"), || {
        directories::ProjectDirs::from("", "", "modelcruise")
            .map(|project| project.data_dir().to_path_buf())
    })
}

fn resolve_default_home<F>(mc_home: Option<OsString>, data_dir: F) -> Result<PathBuf, StoreError>
where
    F: FnOnce() -> Option<PathBuf>,
{
    if let Some(value) = mc_home.filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(value));
    }
    data_dir()
        .map(|directory| directory.join("modelcruise"))
        .ok_or(StoreError::HomeUnavailable)
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    create_dir(parent)?;
    let mut temp =
        tempfile::NamedTempFile::new_in(parent).map_err(|source| write_error(path, source))?;
    temp.write_all(bytes)
        .map_err(|source| write_error(path, source))?;
    temp.flush().map_err(|source| write_error(path, source))?;
    temp.as_file()
        .sync_all()
        .map_err(|source| write_error(path, source))?;
    if let Err(error) = temp.persist(path) {
        let tempfile::PersistError { error, file } = error;
        drop(file);
        return Err(write_error(path, error));
    }
    Ok(())
}

fn create_dir(path: &Path) -> Result<(), StoreError> {
    fs::create_dir_all(path).map_err(|source| StoreError::CreateDirectory {
        path: path.to_path_buf(),
        source,
    })
}

fn write_error(path: &Path, source: std::io::Error) -> StoreError {
    StoreError::WriteFile {
        path: path.to_path_buf(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_prefers_non_empty_override() {
        let temp = tempfile::tempdir().unwrap();
        let override_home = temp.path().join("override");
        let fallback = temp.path().join("fallback");
        let result = resolve_default_home(Some(override_home.clone().into_os_string()), || {
            Some(fallback)
        });
        assert_eq!(result.unwrap(), override_home);
    }

    #[test]
    fn resolve_uses_fallback_when_override_missing() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("data");
        let result = resolve_default_home(None, || Some(data_dir.clone()));
        assert_eq!(result.unwrap(), data_dir.join("modelcruise"));
    }

    #[test]
    fn resolve_uses_fallback_when_override_empty() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("data");
        let result = resolve_default_home(Some(OsString::new()), || Some(data_dir.clone()));
        assert_eq!(result.unwrap(), data_dir.join("modelcruise"));
    }

    #[test]
    fn resolve_errors_without_data_dir() {
        let result = resolve_default_home(None, || None);
        assert!(matches!(result, Err(StoreError::HomeUnavailable)));
    }
}
