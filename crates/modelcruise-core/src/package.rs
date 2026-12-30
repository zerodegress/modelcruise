use std::collections::{BTreeMap, HashSet};

use semver::Version;
use serde::{Deserialize, Serialize};

use crate::config::Validate;
use crate::config::ValidationIssue;
use crate::config::push_env;
use crate::config::push_identifier;
use crate::config::push_nested;
use crate::config::push_non_blank;
use crate::config::push_optional_identifier;
use crate::config::push_optional_non_blank;
use crate::config::push_schema;
use crate::config::push_sha256;
use crate::engine::ConfigTemplate;
use crate::engine::DriverLifecycle;
use crate::engine::Protocol;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PackageKind {
    Engine,
    Driver,
}

impl PackageKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Engine => "engine",
            Self::Driver => "driver",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PackageSourceKind {
    GithubRelease,
    ForgejoRelease,
    Https,
    Local,
}

impl PackageSourceKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::GithubRelease => "github-release",
            Self::ForgejoRelease => "forgejo-release",
            Self::Https => "https",
            Self::Local => "local",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provide {
    pub engine: String,
    pub version: String,
}

impl Validate for Provide {
    fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        push_identifier("engine", &self.engine, &mut issues);
        push_non_blank("version", &self.version, &mut issues);
        issues
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wrap {
    pub engine: String,
    pub version: String,
}

impl Validate for Wrap {
    fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        push_identifier("engine", &self.engine, &mut issues);
        push_non_blank("version", &self.version, &mut issues);
        issues
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requires {
    #[serde(default)]
    pub platform: Vec<String>,
    #[serde(default)]
    pub runtime: Vec<String>,
}

impl Validate for Requires {
    fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        for (index, item) in self.platform.iter().enumerate() {
            let path = format!("platform[{index}]");
            push_non_blank(&path, item, &mut issues);
        }
        for (index, item) in self.runtime.iter().enumerate() {
            let path = format!("runtime[{index}]");
            push_non_blank(&path, item, &mut issues);
        }
        issues
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageSource {
    pub kind: PackageSourceKind,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub asset: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub server: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
}

fn check_required(issues: &mut Vec<ValidationIssue>, path: &str, present: bool, kind: &str) {
    if !present {
        let message = format!("is required for {kind} sources");
        issues.push(ValidationIssue::new(path, message));
    }
}

fn check_allowed(issues: &mut Vec<ValidationIssue>, path: &str, present: bool, kind: &str) {
    if present {
        let message = format!("is not allowed for {kind} sources");
        issues.push(ValidationIssue::new(path, message));
    }
}

fn push_repo(path: &str, value: &str, issues: &mut Vec<ValidationIssue>) {
    let parts: Vec<&str> = value.split('/').collect();
    let valid = parts.len() == 2
        && parts
            .iter()
            .all(|segment| !segment.is_empty() && *segment != "." && *segment != "..")
        && !value.chars().any(|character| {
            character.is_whitespace()
                || character.is_control()
                || matches!(character, '?' | '#' | '@' | '\\')
        });
    if !valid {
        issues.push(ValidationIssue::new(path, "must have the form owner/name"));
    }
}

const FORGEJO_SERVER_MESSAGE: &str =
    "must be an absolute https:// URL without credentials, query, or fragment";

fn is_valid_forgejo_server(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("https://") else {
        return false;
    };
    let authority = rest
        .split_once('/')
        .map_or(rest, |(authority, _)| authority);
    !authority.is_empty()
        && !authority.starts_with(':')
        && !authority.ends_with(':')
        && !value.bytes().any(|byte| {
            byte.is_ascii_whitespace()
                || byte.is_ascii_control()
                || matches!(byte, b'@' | b'?' | b'#' | b'\\')
        })
}

fn push_optional_forgejo_server(
    path: &str,
    value: &Option<String>,
    issues: &mut Vec<ValidationIssue>,
) {
    let Some(value) = value else {
        return;
    };
    if value.trim().is_empty() {
        issues.push(ValidationIssue::new(path, "must not be blank"));
        return;
    }
    if !is_valid_forgejo_server(value) {
        issues.push(ValidationIssue::new(path, FORGEJO_SERVER_MESSAGE));
    }
}

const RELEASE_PATH_MESSAGE: &str = "must be a non-empty path segment list without `.`, `..`, `?`, `#`, backslashes, or control characters";

fn is_valid_release_segment_list(value: &str) -> bool {
    !value
        .chars()
        .any(|character| character.is_control() || matches!(character, '\\' | '?' | '#'))
        && value
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

fn push_optional_release_segment_list(
    path: &str,
    value: &Option<String>,
    issues: &mut Vec<ValidationIssue>,
) {
    let Some(value) = value else {
        return;
    };
    if value.trim().is_empty() {
        issues.push(ValidationIssue::new(path, "must not be blank"));
        return;
    }
    if !is_valid_release_segment_list(value) {
        issues.push(ValidationIssue::new(path, RELEASE_PATH_MESSAGE));
    }
}

impl Validate for PackageSource {
    fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        let kind = self.kind.as_str();
        match self.kind {
            PackageSourceKind::GithubRelease => {
                check_required(&mut issues, "repo", self.repo.is_some(), kind);
                check_required(&mut issues, "tag", self.tag.is_some(), kind);
                check_required(&mut issues, "asset", self.asset.is_some(), kind);
                check_required(&mut issues, "sha256", self.sha256.is_some(), kind);
                if let Some(repo) = &self.repo {
                    push_repo("repo", repo, &mut issues);
                }
                push_optional_release_segment_list("tag", &self.tag, &mut issues);
                push_optional_release_segment_list("asset", &self.asset, &mut issues);
                if let Some(sha256) = &self.sha256 {
                    push_sha256("sha256", sha256, &mut issues);
                }
                check_allowed(&mut issues, "server", self.server.is_some(), kind);
                check_allowed(&mut issues, "url", self.url.is_some(), kind);
                check_allowed(&mut issues, "path", self.path.is_some(), kind);
            }
            PackageSourceKind::ForgejoRelease => {
                check_required(&mut issues, "server", self.server.is_some(), kind);
                check_required(&mut issues, "repo", self.repo.is_some(), kind);
                check_required(&mut issues, "tag", self.tag.is_some(), kind);
                check_required(&mut issues, "asset", self.asset.is_some(), kind);
                check_required(&mut issues, "sha256", self.sha256.is_some(), kind);
                push_optional_forgejo_server("server", &self.server, &mut issues);
                if let Some(repo) = &self.repo {
                    push_repo("repo", repo, &mut issues);
                }
                push_optional_release_segment_list("tag", &self.tag, &mut issues);
                push_optional_release_segment_list("asset", &self.asset, &mut issues);
                if let Some(sha256) = &self.sha256 {
                    push_sha256("sha256", sha256, &mut issues);
                }
                check_allowed(&mut issues, "url", self.url.is_some(), kind);
                check_allowed(&mut issues, "path", self.path.is_some(), kind);
            }
            PackageSourceKind::Https => {
                check_required(&mut issues, "url", self.url.is_some(), kind);
                check_required(&mut issues, "sha256", self.sha256.is_some(), kind);
                match self.url.as_deref() {
                    Some(url) if url.trim().is_empty() => {
                        issues.push(ValidationIssue::new("url", "must not be blank"));
                    }
                    Some(url) if !url.starts_with("https://") => {
                        issues.push(ValidationIssue::new("url", "must start with https://"));
                    }
                    _ => {}
                }
                if let Some(sha256) = &self.sha256 {
                    push_sha256("sha256", sha256, &mut issues);
                }
                check_allowed(&mut issues, "repo", self.repo.is_some(), kind);
                check_allowed(&mut issues, "tag", self.tag.is_some(), kind);
                check_allowed(&mut issues, "asset", self.asset.is_some(), kind);
                check_allowed(&mut issues, "server", self.server.is_some(), kind);
                check_allowed(&mut issues, "path", self.path.is_some(), kind);
            }
            PackageSourceKind::Local => {
                check_required(&mut issues, "path", self.path.is_some(), kind);
                push_optional_non_blank("path", &self.path, &mut issues);
                if let Some(sha256) = &self.sha256 {
                    push_sha256("sha256", sha256, &mut issues);
                }
                check_allowed(&mut issues, "repo", self.repo.is_some(), kind);
                check_allowed(&mut issues, "tag", self.tag.is_some(), kind);
                check_allowed(&mut issues, "asset", self.asset.is_some(), kind);
                check_allowed(&mut issues, "server", self.server.is_some(), kind);
                check_allowed(&mut issues, "url", self.url.is_some(), kind);
            }
        }
        issues
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageManifest {
    pub schema: u32,
    pub kind: PackageKind,
    pub name: String,
    pub version: Version,
    #[serde(default)]
    pub entrypoint: Option<String>,
    #[serde(default)]
    pub variant: Option<String>,
    #[serde(default)]
    pub provides: Vec<Provide>,
    #[serde(default)]
    pub protocol: Option<Protocol>,
    #[serde(default)]
    pub wraps: Vec<Wrap>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub lifecycle: DriverLifecycle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<ConfigTemplate>,
    #[serde(default)]
    pub requires: Requires,
    pub source: PackageSource,
}

impl Validate for PackageManifest {
    fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        push_schema(self.schema, &mut issues);
        push_identifier("name", &self.name, &mut issues);
        push_optional_non_blank("entrypoint", &self.entrypoint, &mut issues);
        for (index, item) in self.args.iter().enumerate() {
            let path = format!("args[{index}]");
            push_non_blank(&path, item, &mut issues);
        }
        if let Some(template) = &self.template {
            push_nested(&mut issues, "template", template.validate());
        }
        let mut seen_provides = HashSet::new();
        for (index, provide) in self.provides.iter().enumerate() {
            let prefix = format!("provides[{index}]");
            push_nested(&mut issues, &prefix, provide.validate());
            if !seen_provides.insert(provide.engine.as_str()) {
                let message = format!("duplicate engine `{}`", provide.engine);
                let path = format!("provides[{index}].engine");
                issues.push(ValidationIssue::new(path, message));
            }
        }
        let mut seen_wraps = HashSet::new();
        for (index, wrap) in self.wraps.iter().enumerate() {
            let prefix = format!("wraps[{index}]");
            push_nested(&mut issues, &prefix, wrap.validate());
            if !seen_wraps.insert(wrap.engine.as_str()) {
                let message = format!("duplicate engine `{}`", wrap.engine);
                let path = format!("wraps[{index}].engine");
                issues.push(ValidationIssue::new(path, message));
            }
        }
        match self.kind {
            PackageKind::Engine => {
                if !self.args.is_empty() {
                    let message = "is not allowed for engine packages";
                    issues.push(ValidationIssue::new("args", message));
                }
                if !self.env.is_empty() {
                    let message = "is not allowed for engine packages";
                    issues.push(ValidationIssue::new("env", message));
                }
                if self.lifecycle != DriverLifecycle::default() {
                    let message = "is not allowed for engine packages";
                    issues.push(ValidationIssue::new("lifecycle", message));
                }
                if self.template.is_some() {
                    let message = "is not allowed for engine packages";
                    issues.push(ValidationIssue::new("template", message));
                }
                push_optional_identifier("variant", &self.variant, &mut issues);
                if self.variant.is_none() {
                    let message = "is required for engine packages";
                    issues.push(ValidationIssue::new("variant", message));
                }
                if self.provides.is_empty() {
                    let message = "must not be empty for engine packages";
                    issues.push(ValidationIssue::new("provides", message));
                }
                if self.protocol.is_some() {
                    let message = "is not allowed for engine packages";
                    issues.push(ValidationIssue::new("protocol", message));
                }
                if !self.wraps.is_empty() {
                    let message = "must be empty for engine packages";
                    issues.push(ValidationIssue::new("wraps", message));
                }
            }
            PackageKind::Driver => {
                push_env("env", &self.env, &mut issues);
                push_nested(&mut issues, "lifecycle", self.lifecycle.validate());
                if self.protocol.is_none() {
                    let message = "is required for driver packages";
                    issues.push(ValidationIssue::new("protocol", message));
                }
                if self.wraps.is_empty() {
                    let message = "must not be empty for driver packages";
                    issues.push(ValidationIssue::new("wraps", message));
                }
                if self.variant.is_some() {
                    let message = "is not allowed for driver packages";
                    issues.push(ValidationIssue::new("variant", message));
                }
                if !self.provides.is_empty() {
                    let message = "must be empty for driver packages";
                    issues.push(ValidationIssue::new("provides", message));
                }
            }
        }
        push_nested(&mut issues, "requires", self.requires.validate());
        push_nested(&mut issues, "source", self.source.validate());
        issues
    }
}
