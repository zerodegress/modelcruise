use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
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
    #[error("failed to read file {path}: {source}")]
    ReadFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("blob {path} does not match expected sha256 {expected} (actual {actual})")]
    DigestMismatch {
        path: PathBuf,
        expected: String,
        actual: String,
    },
    #[error("store root {path} is not a directory")]
    NotADirectory { path: PathBuf },
    #[error("default home directory could not be determined")]
    HomeUnavailable,
}

#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
    sources: PathBuf,
    models: PathBuf,
    packages: PathBuf,
    blobs: PathBuf,
    definitions: PathBuf,
    jobs: PathBuf,
    logs: PathBuf,
    run: PathBuf,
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
        let run = root.join("run");
        for directory in [
            &sources,
            &models,
            &packages,
            &blobs,
            &definitions,
            &jobs,
            &logs,
            &run,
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
            run,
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

    pub fn run_dir(&self) -> &Path {
        &self.run
    }
}

const BLOB_CHUNK_SIZE: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobMeta {
    pub sha256: String,
    pub size: u64,
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(Debug)]
pub struct BlobStore {
    root: PathBuf,
}

impl BlobStore {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let root = root.into();
        if root.exists() && !root.is_dir() {
            return Err(StoreError::NotADirectory { path: root });
        }
        create_dir(&root)?;
        create_dir(&root.join("sha256"))?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn path_for(&self, sha256: &str) -> PathBuf {
        self.root.join("sha256").join(sha256)
    }

    pub fn contains(&self, sha256: &str) -> bool {
        self.size_of(sha256).is_some()
    }

    pub fn size_of(&self, sha256: &str) -> Option<u64> {
        if !is_sha256_hex(sha256) {
            return None;
        }
        let metadata = fs::symlink_metadata(self.path_for(sha256)).ok()?;
        metadata.is_file().then_some(metadata.len())
    }

    pub fn verify(&self, sha256: &str) -> Result<Option<BlobMeta>, StoreError> {
        if !is_sha256_hex(sha256) {
            return Ok(None);
        }
        let path = self.path_for(sha256);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(read_error(&path, error)),
        };
        if !metadata.is_file() {
            return Err(digest_mismatch(&path, sha256, "not a regular file"));
        }
        let mut file = fs::File::open(&path).map_err(|error| read_error(&path, error))?;
        let mut hasher = Sha256::new();
        let mut buffer = [0_u8; BLOB_CHUNK_SIZE];
        loop {
            let read = file
                .read(&mut buffer)
                .map_err(|error| read_error(&path, error))?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
        }
        let actual = hex::encode(hasher.finalize());
        if actual != sha256 {
            return Err(digest_mismatch(&path, sha256, actual));
        }
        Ok(Some(BlobMeta {
            sha256: sha256.to_string(),
            size: metadata.len(),
        }))
    }

    pub fn put_bytes(&self, bytes: &[u8]) -> Result<BlobMeta, StoreError> {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        let sha256 = hex::encode(hasher.finalize());
        let directory = self.blob_directory()?;
        let mut temp =
            NamedTempFile::new_in(&directory).map_err(|source| write_error(&directory, source))?;
        let temp_path = temp.path().to_path_buf();
        temp.write_all(bytes)
            .map_err(|source| write_error(&temp_path, source))?;
        temp.flush()
            .map_err(|source| write_error(&temp_path, source))?;
        self.publish(temp, sha256)
    }

    pub fn put_file(&self, source: &Path) -> Result<BlobMeta, StoreError> {
        let metadata = fs::metadata(source).map_err(|error| read_error(source, error))?;
        if !metadata.is_file() {
            let error = std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "source is not a regular file",
            );
            return Err(read_error(source, error));
        }
        let mut file = fs::File::open(source).map_err(|error| read_error(source, error))?;
        let directory = self.blob_directory()?;
        let mut temp = NamedTempFile::new_in(&directory)
            .map_err(|source_error| write_error(&directory, source_error))?;
        let temp_path = temp.path().to_path_buf();
        let mut hasher = Sha256::new();
        let mut buffer = [0_u8; BLOB_CHUNK_SIZE];
        loop {
            let read = file
                .read(&mut buffer)
                .map_err(|error| read_error(source, error))?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            temp.write_all(&buffer[..read])
                .map_err(|error| write_error(&temp_path, error))?;
        }
        temp.flush()
            .map_err(|error| write_error(&temp_path, error))?;
        let sha256 = hex::encode(hasher.finalize());
        self.publish(temp, sha256)
    }

    fn blob_directory(&self) -> Result<PathBuf, StoreError> {
        let directory = self.root.join("sha256");
        create_dir(&directory)?;
        Ok(directory)
    }

    fn publish(&self, temp: NamedTempFile, sha256: String) -> Result<BlobMeta, StoreError> {
        let target = self.path_for(&sha256);
        match temp.persist_noclobber(&target) {
            Ok(file) => {
                let size = file
                    .metadata()
                    .map_err(|source| write_error(&target, source))?
                    .len();
                Ok(BlobMeta { sha256, size })
            }
            Err(error) => {
                let tempfile::PersistError { error, file } = error;
                drop(file);
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    return match self.verify(&sha256)? {
                        Some(meta) => Ok(meta),
                        None => Err(write_error(
                            &target,
                            std::io::Error::new(
                                std::io::ErrorKind::NotFound,
                                "missing blob target",
                            ),
                        )),
                    };
                }
                Err(write_error(&target, error))
            }
        }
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

fn read_error(path: &Path, source: std::io::Error) -> StoreError {
    StoreError::ReadFile {
        path: path.to_path_buf(),
        source,
    }
}

fn digest_mismatch(path: &Path, expected: &str, actual: impl Into<String>) -> StoreError {
    StoreError::DigestMismatch {
        path: path.to_path_buf(),
        expected: expected.to_string(),
        actual: actual.into(),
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
