use std::path::{Path, PathBuf};

use futures_util::StreamExt;
use globset::{Glob, GlobSet, GlobSetBuilder};
use modelcruise_core::lock::LockedFile;
use modelcruise_core::model::ModelSource;
use modelcruise_store::{BlobMeta, BlobStore, StoreError};
use reqwest::Url;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceEndpoints {
    pub hf: String,
    pub modelscope: String,
}

impl Default for SourceEndpoints {
    fn default() -> Self {
        Self {
            hf: "https://huggingface.co".to_string(),
            modelscope: "https://modelscope.cn".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelFile {
    pub path: String,
    pub size: Option<u64>,
    pub sha256: Option<String>,
    pub revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelPlan {
    pub revision: Option<String>,
    pub files: Vec<ModelFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum FetchEvent {
    FileStart {
        path: String,
        size: Option<u64>,
        sha256: Option<String>,
    },
    Progress {
        path: String,
        downloaded: u64,
        total: Option<u64>,
    },
    FileDone {
        path: String,
        sha256: String,
        size: u64,
        reused: bool,
    },
}

#[derive(Debug, Error)]
pub enum SourceError {
    #[error("invalid source: {0}")]
    InvalidSource(String),
    #[error("unsupported source scheme: {0}")]
    UnsupportedScheme(String),
    #[error("http error for {url}: {message}")]
    Http {
        url: String,
        status: Option<u16>,
        message: String,
    },
    #[error("invalid response from {url}: {message}")]
    InvalidResponse { url: String, message: String },
    #[error("i/o error at {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("blob store error: {0}")]
    Store(#[from] modelcruise_store::StoreError),
    #[error("failed to initialize http client: {0}")]
    Client(String),
    #[error("no files matched the source filters")]
    NoMatchingFiles,
    #[error("checksum mismatch for {path}: expected {expected}, actual {actual}")]
    ChecksumMismatch {
        path: String,
        expected: String,
        actual: String,
    },
    #[error("progress event channel closed")]
    ProgressClosed,
}

pub struct ModelSourceClient {
    http: reqwest::Client,
    hf: String,
    modelscope: String,
}

impl ModelSourceClient {
    pub fn new(endpoints: SourceEndpoints) -> Result<Self, SourceError> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("modelcruise/", env!("CARGO_PKG_VERSION")))
            .redirect(redirect_policy())
            .build()
            .map_err(|error| SourceError::Client(error.to_string()))?;
        Ok(Self {
            http,
            hf: endpoints.hf.trim_end_matches('/').to_string(),
            modelscope: endpoints.modelscope.trim_end_matches('/').to_string(),
        })
    }

    pub async fn resolve(&self, source: &ModelSource) -> Result<ModelPlan, SourceError> {
        match parse_source(source)? {
            ParsedSource::HuggingFace(repo) => self.resolve_hf(source, repo).await,
            ParsedSource::ModelScope(repo) => self.resolve_ms(source, repo).await,
            ParsedSource::Https(url) => self.resolve_https(source, &url),
            ParsedSource::File(path) => self.resolve_file(source, &path),
        }
    }

    pub async fn fetch(
        &self,
        source: &ModelSource,
        plan: &ModelPlan,
        blobs: &BlobStore,
        events: &mpsc::Sender<FetchEvent>,
    ) -> Result<Vec<LockedFile>, SourceError> {
        let parsed = parse_source(source)?;
        let mut locked = Vec::with_capacity(plan.files.len());
        for file in &plan.files {
            let expected = file
                .sha256
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .map(|value| normalize_source_sha(value, &source.uri))
                .transpose()?;
            send_event(
                events,
                FetchEvent::FileStart {
                    path: file.path.clone(),
                    size: file.size,
                    sha256: expected.clone(),
                },
            )
            .await?;
            if let Some(sha256) = expected.as_deref() {
                match blobs.verify(sha256) {
                    Ok(Some(meta)) => {
                        send_event(
                            events,
                            FetchEvent::FileDone {
                                path: file.path.clone(),
                                sha256: sha256.to_string(),
                                size: meta.size,
                                reused: true,
                            },
                        )
                        .await?;
                        locked.push(LockedFile {
                            path: file.path.clone(),
                            digest: format!("sha256:{sha256}"),
                            size: meta.size,
                        });
                        continue;
                    }
                    Ok(None) => {}
                    Err(StoreError::DigestMismatch {
                        expected, actual, ..
                    }) => {
                        return Err(SourceError::ChecksumMismatch {
                            path: file.path.clone(),
                            expected,
                            actual,
                        });
                    }
                    Err(error) => return Err(SourceError::Store(error)),
                }
            }
            let meta = match &parsed {
                ParsedSource::HuggingFace(repo) => {
                    let url = self.hf_download_url(repo, plan, source, file)?;
                    self.download(url, file, blobs, events).await?
                }
                ParsedSource::ModelScope(repo) => {
                    let url = self.ms_download_url(repo, source, file)?;
                    self.download(url, file, blobs, events).await?
                }
                ParsedSource::Https(url) => self.download(url.clone(), file, blobs, events).await?,
                ParsedSource::File(path) => blobs.put_file(path)?,
            };
            let BlobMeta {
                sha256: actual_sha,
                size: actual_size,
            } = meta;
            if let Some(sha256) = expected.as_deref()
                && actual_sha != sha256
            {
                return Err(SourceError::ChecksumMismatch {
                    path: file.path.clone(),
                    expected: sha256.to_string(),
                    actual: actual_sha.clone(),
                });
            }
            send_event(
                events,
                FetchEvent::FileDone {
                    path: file.path.clone(),
                    sha256: actual_sha.clone(),
                    size: actual_size,
                    reused: false,
                },
            )
            .await?;
            locked.push(LockedFile {
                path: file.path.clone(),
                digest: format!("sha256:{actual_sha}"),
                size: actual_size,
            });
        }
        Ok(locked)
    }

    async fn resolve_hf(&self, source: &ModelSource, repo: &str) -> Result<ModelPlan, SourceError> {
        let filters = Filters::new(&source.include, &source.exclude)?;
        let revision = revision_or(source.revision.as_deref(), "main")?;
        let url = self.hf_metadata_url(repo, revision)?;
        let url_text = url.to_string();
        let info: HfModelInfo = self.get_json(&url).await?;
        let commit = match info.sha {
            Some(sha) if !sha.trim().is_empty() => sha,
            _ => {
                return Err(SourceError::InvalidResponse {
                    url: url_text,
                    message: "missing model commit sha".to_string(),
                });
            }
        };
        let mut files = Vec::new();
        for sibling in info.siblings.unwrap_or_default() {
            if sibling.is_directory() {
                continue;
            }
            let sha256 = match sibling.lfs.and_then(|lfs| lfs.sha256) {
                Some(value) if value.trim().is_empty() => None,
                Some(value) => Some(normalize_response_sha(&value, &url_text)?),
                None => None,
            };
            files.push(ModelFile {
                path: sibling.rfilename,
                size: sibling.size,
                sha256,
                revision: Some(commit.clone()),
            });
        }
        let files = select_files(files, &filters)?;
        Ok(ModelPlan {
            revision: Some(commit),
            files,
        })
    }

    async fn resolve_ms(&self, source: &ModelSource, repo: &str) -> Result<ModelPlan, SourceError> {
        let filters = Filters::new(&source.include, &source.exclude)?;
        let revision = revision_or(source.revision.as_deref(), "master")?;
        let url = self.ms_metadata_url(repo, revision)?;
        let url_text = url.to_string();
        let response: MsResponse = self.get_json(&url).await?;
        let code = response.code;
        if code != Some(200) {
            return Err(SourceError::InvalidResponse {
                url: url_text.clone(),
                message: format!("unexpected response Code {code:?}"),
            });
        }
        let success = response.success;
        if success != Some(true) {
            return Err(SourceError::InvalidResponse {
                url: url_text.clone(),
                message: format!("unexpected response Success {success:?}"),
            });
        }
        let data = response.data.ok_or_else(|| SourceError::InvalidResponse {
            url: url_text.clone(),
            message: "missing response Data".to_string(),
        })?;
        let mut files = Vec::new();
        for entry in data.files.unwrap_or_default() {
            if entry.kind.as_deref() != Some("blob") {
                continue;
            }
            if entry.path.is_empty() || entry.path.ends_with('/') {
                continue;
            }
            let sha256 = match entry.sha256 {
                Some(value) if value.trim().is_empty() => None,
                Some(value) => Some(normalize_response_sha(&value, &url_text)?),
                None => None,
            };
            let revision = entry.revision.filter(|value| !value.trim().is_empty());
            files.push(ModelFile {
                path: entry.path,
                size: entry.size,
                sha256,
                revision,
            });
        }
        let files = select_files(files, &filters)?;
        Ok(ModelPlan {
            revision: None,
            files,
        })
    }

    fn resolve_https(&self, source: &ModelSource, url: &Url) -> Result<ModelPlan, SourceError> {
        let path = url
            .path_segments()
            .and_then(|segments| segments.rev().find(|segment| !segment.is_empty()))
            .unwrap_or("download")
            .to_string();
        let sha256 = source
            .sha256
            .as_deref()
            .map(|value| normalize_source_sha(value, &source.uri))
            .transpose()?;
        Ok(ModelPlan {
            revision: None,
            files: vec![ModelFile {
                path,
                size: None,
                sha256,
                revision: None,
            }],
        })
    }

    fn resolve_file(&self, source: &ModelSource, path: &Path) -> Result<ModelPlan, SourceError> {
        let metadata = std::fs::metadata(path).map_err(|error| io_error(path, error))?;
        if !metadata.is_file() {
            return Err(SourceError::InvalidSource(format!(
                "local source {} is not a regular file",
                path.display()
            )));
        }
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .ok_or_else(|| {
                SourceError::InvalidSource(format!(
                    "local source {} has no file name",
                    path.display()
                ))
            })?;
        let sha256 = source
            .sha256
            .as_deref()
            .map(|value| normalize_source_sha(value, &source.uri))
            .transpose()?;
        Ok(ModelPlan {
            revision: None,
            files: vec![ModelFile {
                path: file_name.to_string(),
                size: Some(metadata.len()),
                sha256,
                revision: None,
            }],
        })
    }

    fn hf_metadata_url(&self, repo: &str, revision: &str) -> Result<Url, SourceError> {
        let mut url = endpoint_url(&self.hf)?;
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| invalid_endpoint(&self.hf))?;
            segments.push("api").push("models");
            for segment in repo.split('/') {
                segments.push(segment);
            }
            segments.push("revision").push(revision);
        }
        url.query_pairs_mut().append_pair("blobs", "true");
        Ok(url)
    }

    fn hf_download_url(
        &self,
        repo: &str,
        plan: &ModelPlan,
        source: &ModelSource,
        file: &ModelFile,
    ) -> Result<Url, SourceError> {
        let revision = match plan.revision.as_deref() {
            Some(value) => revision_or(Some(value), "main")?,
            None => revision_or(source.revision.as_deref(), "main")?,
        };
        let mut url = endpoint_url(&self.hf)?;
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| invalid_endpoint(&self.hf))?;
            for segment in repo.split('/') {
                segments.push(segment);
            }
            segments.push("resolve").push(revision);
            for segment in file.path.split('/') {
                segments.push(segment);
            }
        }
        Ok(url)
    }

    fn ms_metadata_url(&self, repo: &str, revision: &str) -> Result<Url, SourceError> {
        let mut url = endpoint_url(&self.modelscope)?;
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| invalid_endpoint(&self.modelscope))?;
            segments.push("api").push("v1").push("models");
            for segment in repo.split('/') {
                segments.push(segment);
            }
            segments.push("repo").push("files");
        }
        url.query_pairs_mut()
            .append_pair("Revision", revision)
            .append_pair("Root", "")
            .append_pair("Recursive", "true");
        Ok(url)
    }

    fn ms_download_url(
        &self,
        repo: &str,
        source: &ModelSource,
        file: &ModelFile,
    ) -> Result<Url, SourceError> {
        let revision = match file
            .revision
            .as_deref()
            .filter(|value| !value.trim().is_empty())
        {
            Some(value) => value,
            None => revision_or(source.revision.as_deref(), "master")?,
        };
        let mut url = endpoint_url(&self.modelscope)?;
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| invalid_endpoint(&self.modelscope))?;
            segments.push("models");
            for segment in repo.split('/') {
                segments.push(segment);
            }
            segments.push("resolve").push(revision);
            for segment in file.path.split('/') {
                segments.push(segment);
            }
        }
        Ok(url)
    }

    async fn download(
        &self,
        url: Url,
        file: &ModelFile,
        blobs: &BlobStore,
        events: &mpsc::Sender<FetchEvent>,
    ) -> Result<BlobMeta, SourceError> {
        let url_text = url.to_string();
        let response = self.get(url).await?;
        let temp = tempfile::Builder::new()
            .prefix(".download-")
            .tempfile_in(blobs.root())
            .map_err(|error| io_error(blobs.root(), error))?;
        let temp_path = temp.path().to_path_buf();
        let reopened = temp.reopen().map_err(|error| io_error(&temp_path, error))?;
        let mut sink = tokio::fs::File::from_std(reopened);
        let mut stream = response.bytes_stream();
        let mut downloaded: u64 = 0;
        let mut reported = false;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|error| SourceError::Http {
                url: error
                    .url()
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| url_text.clone()),
                status: error.status().map(|status| status.as_u16()),
                message: error.to_string(),
            })?;
            if chunk.is_empty() {
                continue;
            }
            sink.write_all(&chunk)
                .await
                .map_err(|error| io_error(&temp_path, error))?;
            downloaded += chunk.len() as u64;
            send_event(
                events,
                FetchEvent::Progress {
                    path: file.path.clone(),
                    downloaded,
                    total: file.size,
                },
            )
            .await?;
            reported = true;
        }
        if !reported {
            send_event(
                events,
                FetchEvent::Progress {
                    path: file.path.clone(),
                    downloaded,
                    total: file.size,
                },
            )
            .await?;
        }
        sink.flush()
            .await
            .map_err(|error| io_error(&temp_path, error))?;
        drop(sink);
        let meta = blobs.put_file(&temp_path)?;
        Ok(meta)
    }

    async fn get(&self, url: Url) -> Result<reqwest::Response, SourceError> {
        let url_text = url.to_string();
        let response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|error| reqwest_http_error(&url_text, error))?;
        let status = response.status();
        if !status.is_success() {
            return Err(SourceError::Http {
                url: response.url().to_string(),
                status: Some(status.as_u16()),
                message: format!("unexpected HTTP status {status}"),
            });
        }
        Ok(response)
    }

    async fn get_json<T: DeserializeOwned>(&self, url: &Url) -> Result<T, SourceError> {
        let url_text = url.to_string();
        let response = self.get(url.clone()).await?;
        let body = response.bytes().await.map_err(|error| SourceError::Http {
            url: error
                .url()
                .map(|value| value.to_string())
                .unwrap_or_else(|| url_text.clone()),
            status: error.status().map(|status| status.as_u16()),
            message: error.to_string(),
        })?;
        serde_json::from_slice(&body).map_err(|error| SourceError::InvalidResponse {
            url: url_text,
            message: format!("failed to parse response JSON: {error}"),
        })
    }
}

enum ParsedSource<'a> {
    HuggingFace(&'a str),
    ModelScope(&'a str),
    Https(Url),
    File(PathBuf),
}

fn parse_source(source: &ModelSource) -> Result<ParsedSource<'_>, SourceError> {
    let uri = source.uri.as_str();
    if let Some(repo) = uri.strip_prefix("hf://") {
        validate_repo(repo)?;
        return Ok(ParsedSource::HuggingFace(repo));
    }
    if let Some(repo) = uri.strip_prefix("ms://") {
        validate_repo(repo)?;
        return Ok(ParsedSource::ModelScope(repo));
    }
    if uri.starts_with("https://") {
        return Ok(ParsedSource::Https(parse_https_url(uri)?));
    }
    if uri.starts_with("file://") {
        return Ok(ParsedSource::File(local_path(uri)?));
    }
    Err(SourceError::UnsupportedScheme(uri.to_string()))
}

fn validate_repo(repo: &str) -> Result<(), SourceError> {
    if repo.is_empty() || repo.starts_with('/') || repo.ends_with('/') {
        return Err(SourceError::InvalidSource(format!(
            "invalid repository id `{repo}`"
        )));
    }
    for segment in repo.split('/') {
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.chars().any(|character| {
                character == '?'
                    || character == '#'
                    || character.is_whitespace()
                    || character.is_control()
            })
        {
            return Err(SourceError::InvalidSource(format!(
                "invalid repository id `{repo}`"
            )));
        }
    }
    Ok(())
}

fn local_path(uri: &str) -> Result<PathBuf, SourceError> {
    let path = uri
        .strip_prefix("file://")
        .ok_or_else(|| SourceError::InvalidSource(format!("invalid file source uri `{uri}`")))?;
    if !path.starts_with('/') || path.len() <= 1 {
        return Err(SourceError::InvalidSource(format!(
            "invalid file source uri `{uri}`"
        )));
    }
    Ok(PathBuf::from(path))
}

fn parse_https_url(uri: &str) -> Result<Url, SourceError> {
    Url::parse(uri).map_err(|error| {
        SourceError::InvalidSource(format!("invalid https source uri `{uri}`: {error}"))
    })
}

fn endpoint_url(base: &str) -> Result<Url, SourceError> {
    Url::parse(base.trim_end_matches('/')).map_err(|error| {
        SourceError::InvalidSource(format!("invalid endpoint url `{base}`: {error}"))
    })
}

fn invalid_endpoint(base: &str) -> SourceError {
    SourceError::InvalidSource(format!("invalid endpoint url `{base}`"))
}

fn revision_or<'a>(revision: Option<&'a str>, fallback: &'a str) -> Result<&'a str, SourceError> {
    match revision {
        Some(value) if value.trim().is_empty() => Err(SourceError::InvalidSource(
            "revision must not be blank".to_string(),
        )),
        Some(value) => Ok(value),
        None => Ok(fallback),
    }
}

fn normalize_source_sha(value: &str, uri: &str) -> Result<String, SourceError> {
    let trimmed = value.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(trimmed.to_ascii_lowercase())
    } else {
        Err(SourceError::InvalidSource(format!(
            "invalid sha256 `{value}` for source {uri}"
        )))
    }
}

fn normalize_response_sha(value: &str, url: &str) -> Result<String, SourceError> {
    let trimmed = value.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(trimmed.to_ascii_lowercase())
    } else {
        Err(SourceError::InvalidResponse {
            url: url.to_string(),
            message: format!("invalid sha256 value `{value}`"),
        })
    }
}

fn io_error(path: impl AsRef<Path>, source: std::io::Error) -> SourceError {
    SourceError::Io {
        path: path.as_ref().display().to_string(),
        source,
    }
}

async fn send_event(
    events: &mpsc::Sender<FetchEvent>,
    event: FetchEvent,
) -> Result<(), SourceError> {
    events
        .send(event)
        .await
        .map_err(|_| SourceError::ProgressClosed)
}

fn redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 5 {
            attempt.error("too many redirects")
        } else if attempt.url().scheme() == "https" {
            attempt.follow()
        } else {
            attempt.error("redirect to non-https URL is not allowed")
        }
    })
}

fn reqwest_http_error(url: &str, error: reqwest::Error) -> SourceError {
    let message = if error.is_redirect() {
        let mut message = error.to_string();
        let mut source = std::error::Error::source(&error);
        while let Some(cause) = source {
            message.push_str(": ");
            message.push_str(&cause.to_string());
            source = cause.source();
        }
        message
    } else {
        error.to_string()
    };
    SourceError::Http {
        url: error
            .url()
            .map(|value| value.to_string())
            .unwrap_or_else(|| url.to_string()),
        status: error.status().map(|status| status.as_u16()),
        message,
    }
}

#[derive(Debug)]
struct Filters {
    include: Option<GlobSet>,
    exclude: Option<GlobSet>,
}

impl Filters {
    fn new(include: &[String], exclude: &[String]) -> Result<Self, SourceError> {
        Ok(Self {
            include: build_globset(include)?,
            exclude: build_globset(exclude)?,
        })
    }

    fn matches(&self, path: &str) -> bool {
        let included = self.include.as_ref().is_none_or(|set| set.is_match(path));
        let excluded = self.exclude.as_ref().is_some_and(|set| set.is_match(path));
        included && !excluded
    }
}

fn build_globset(patterns: &[String]) -> Result<Option<GlobSet>, SourceError> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        let glob = Glob::new(pattern).map_err(|error| {
            SourceError::InvalidSource(format!("invalid glob pattern `{pattern}`: {error}"))
        })?;
        builder.add(glob);
    }
    let set = builder
        .build()
        .map_err(|error| SourceError::InvalidSource(format!("invalid glob patterns: {error}")))?;
    Ok(Some(set))
}

fn select_files(files: Vec<ModelFile>, filters: &Filters) -> Result<Vec<ModelFile>, SourceError> {
    let mut selected: Vec<ModelFile> = files
        .into_iter()
        .filter(|file| filters.matches(&file.path))
        .collect();
    selected.sort_by_key(|file| file.path.clone());
    if selected.is_empty() {
        return Err(SourceError::NoMatchingFiles);
    }
    Ok(selected)
}

#[derive(Deserialize)]
struct HfModelInfo {
    #[serde(default)]
    sha: Option<String>,
    #[serde(default)]
    siblings: Option<Vec<HfSibling>>,
}

#[derive(Deserialize)]
struct HfSibling {
    rfilename: String,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    lfs: Option<HfLfs>,
    #[serde(rename = "type", default)]
    kind: Option<String>,
}

impl HfSibling {
    fn is_directory(&self) -> bool {
        self.rfilename.is_empty()
            || self.rfilename.ends_with('/')
            || self
                .kind
                .as_deref()
                .is_some_and(|kind| kind != "file" && kind != "blob")
    }
}

#[derive(Deserialize)]
struct HfLfs {
    #[serde(default)]
    sha256: Option<String>,
}

#[derive(Deserialize)]
struct MsResponse {
    #[serde(rename = "Code", default)]
    code: Option<i64>,
    #[serde(rename = "Success", default)]
    success: Option<bool>,
    #[serde(rename = "Data", default)]
    data: Option<MsData>,
}

#[derive(Deserialize)]
struct MsData {
    #[serde(rename = "Files", default)]
    files: Option<Vec<MsFile>>,
}

#[derive(Deserialize)]
struct MsFile {
    #[serde(rename = "Path")]
    path: String,
    #[serde(rename = "Type", default)]
    kind: Option<String>,
    #[serde(rename = "Size", default)]
    size: Option<u64>,
    #[serde(rename = "Sha256", default)]
    sha256: Option<String>,
    #[serde(rename = "Revision", default)]
    revision: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model_file(path: &str) -> ModelFile {
        ModelFile {
            path: path.to_string(),
            size: None,
            sha256: None,
            revision: None,
        }
    }

    fn test_source(uri: &str) -> ModelSource {
        ModelSource {
            uri: uri.to_string(),
            revision: None,
            include: Vec::new(),
            exclude: Vec::new(),
            sha256: None,
        }
    }

    fn test_client(hf: &str, modelscope: &str) -> ModelSourceClient {
        ModelSourceClient::new(SourceEndpoints {
            hf: hf.to_string(),
            modelscope: modelscope.to_string(),
        })
        .unwrap()
    }

    #[test]
    fn default_endpoints_match_contract() {
        let endpoints = SourceEndpoints::default();
        assert_eq!(endpoints.hf, "https://huggingface.co");
        assert_eq!(endpoints.modelscope, "https://modelscope.cn");
    }

    #[test]
    fn fetch_events_serialize_with_tag_and_snake_case() {
        let start = serde_json::to_value(FetchEvent::FileStart {
            path: "a.gguf".to_string(),
            size: Some(3),
            sha256: Some("ab".to_string()),
        })
        .unwrap();
        assert_eq!(start["event"], "file_start");
        assert_eq!(start["path"], "a.gguf");
        assert_eq!(start["size"], 3);
        assert_eq!(start["sha256"], "ab");

        let progress = serde_json::to_value(FetchEvent::Progress {
            path: "a.gguf".to_string(),
            downloaded: 2,
            total: Some(3),
        })
        .unwrap();
        assert_eq!(progress["event"], "progress");
        assert_eq!(progress["downloaded"], 2);
        assert_eq!(progress["total"], 3);

        let done = serde_json::to_value(FetchEvent::FileDone {
            path: "a.gguf".to_string(),
            sha256: "ab".to_string(),
            size: 3,
            reused: true,
        })
        .unwrap();
        assert_eq!(done["event"], "file_done");
        assert_eq!(done["sha256"], "ab");
        assert_eq!(done["size"], 3);
        assert_eq!(done["reused"], serde_json::json!(true));
    }

    #[test]
    fn filters_apply_include_exclude_and_sort() {
        let filters = Filters::new(&["*.gguf".to_string()], &["skip*".to_string()]).unwrap();
        let selected = select_files(
            vec![
                model_file("z-last.gguf"),
                model_file("skip.tmp.gguf"),
                model_file("a-first.gguf"),
                model_file("README.md"),
            ],
            &filters,
        )
        .unwrap();
        let paths: Vec<&str> = selected.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, vec!["a-first.gguf", "z-last.gguf"]);

        let exclude_only = Filters::new(&[], &["*.md".to_string()]).unwrap();
        let selected = select_files(
            vec![model_file("model.gguf"), model_file("README.md")],
            &exclude_only,
        )
        .unwrap();
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].path, "model.gguf");
    }

    #[test]
    fn filters_reject_invalid_glob_and_empty_selection() {
        let error = match Filters::new(&["[".to_string()], &[]) {
            Ok(_) => panic!("expected invalid glob error"),
            Err(error) => error,
        };
        assert!(matches!(error, SourceError::InvalidSource(_)));

        let filters = Filters::new(&[], &["*".to_string()]).unwrap();
        let error = select_files(vec![model_file("model.gguf")], &filters).unwrap_err();
        assert!(matches!(error, SourceError::NoMatchingFiles));
    }

    #[test]
    fn url_builders_encode_segments_and_query() {
        let client = test_client("https://example.com/hf/", "https://example.com/ms/");

        let hf = client.hf_metadata_url("example/model", "rev/one").unwrap();
        assert_eq!(
            hf.as_str(),
            "https://example.com/hf/api/models/example/model/revision/rev%2Fone?blobs=true"
        );

        let source = test_source("hf://example/model");
        let plan = ModelPlan {
            revision: Some("abc123".to_string()),
            files: vec![model_file("nested/my model.gguf")],
        };
        let hf_download = client
            .hf_download_url(
                "example/model",
                &plan,
                &source,
                &model_file("nested/my model.gguf"),
            )
            .unwrap();
        assert_eq!(
            hf_download.as_str(),
            "https://example.com/hf/example/model/resolve/abc123/nested/my%20model.gguf"
        );

        let ms = client.ms_metadata_url("example/model", "v1").unwrap();
        assert_eq!(
            ms.as_str(),
            "https://example.com/ms/api/v1/models/example/model/repo/files?Revision=v1&Root=&Recursive=true"
        );

        let source = test_source("ms://example/model");
        let file = ModelFile {
            path: "nested/my model.gguf".to_string(),
            size: None,
            sha256: None,
            revision: Some("rev-a".to_string()),
        };
        let ms_download = client
            .ms_download_url("example/model", &source, &file)
            .unwrap();
        assert_eq!(
            ms_download.as_str(),
            "https://example.com/ms/models/example/model/resolve/rev-a/nested/my%20model.gguf"
        );

        let fallback = model_file("nested/my model.gguf");
        let ms_download = client
            .ms_download_url("example/model", &source, &fallback)
            .unwrap();
        assert_eq!(
            ms_download.as_str(),
            "https://example.com/ms/models/example/model/resolve/master/nested/my%20model.gguf"
        );
    }
}
