use std::collections::BTreeMap;
use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use toml::Value;

use crate::config::Validate;
use crate::config::ValidationIssue;
use crate::config::is_identifier;
use crate::config::push_identifier;
use crate::config::push_nested;
use crate::config::push_non_blank;
use crate::config::push_optional_identifier;
use crate::config::push_optional_non_blank;
use crate::config::push_schema;
use crate::config::push_sha256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Task {
    Chat,
    Embedding,
    Rerank,
    Tts,
    Asr,
    ImageGeneration,
    VideoGeneration,
    Decision,
}

impl Task {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Embedding => "embedding",
            Self::Rerank => "rerank",
            Self::Tts => "tts",
            Self::Asr => "asr",
            Self::ImageGeneration => "image_generation",
            Self::VideoGeneration => "video_generation",
            Self::Decision => "decision",
        }
    }
}

pub(crate) fn validate_tasks(tasks: &[Task], issues: &mut Vec<ValidationIssue>) {
    if tasks.is_empty() {
        issues.push(ValidationIssue::new("tasks", "must not be empty"));
    }
    let mut seen = HashSet::new();
    for (index, task) in tasks.iter().enumerate() {
        if !seen.insert(*task) {
            let value = task.as_str();
            let message = format!("duplicate task `{value}`");
            issues.push(ValidationIssue::new(format!("tasks[{index}]"), message));
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineRef {
    pub name: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub variant: Option<String>,
    #[serde(default)]
    pub config: BTreeMap<String, Value>,
}

impl Validate for EngineRef {
    fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        push_identifier("name", &self.name, &mut issues);
        push_optional_non_blank("version", &self.version, &mut issues);
        push_optional_identifier("variant", &self.variant, &mut issues);
        for key in self.config.keys() {
            if !is_identifier(key) {
                let message = "config key must be a valid identifier";
                let path = format!("config.{key}");
                issues.push(ValidationIssue::new(path, message));
            }
        }
        issues
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSource {
    pub uri: String,
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub sha256: Option<String>,
}

fn has_control_char(value: &str) -> bool {
    value.chars().any(char::is_control)
}

fn has_whitespace_or_control(value: &str) -> bool {
    value
        .chars()
        .any(|character| character.is_whitespace() || character.is_control())
}

fn is_valid_repository_id(repo: &str) -> bool {
    if repo.contains('?') || repo.contains('#') || has_whitespace_or_control(repo) {
        return false;
    }
    repo.split('/')
        .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

fn check_patterns(issues: &mut Vec<ValidationIssue>, path: &str, items: &[String]) {
    for (index, item) in items.iter().enumerate() {
        let item_path = format!("{path}[{index}]");
        push_non_blank(&item_path, item, issues);
    }
}

fn check_empty(issues: &mut Vec<ValidationIssue>, path: &str, items: &[String], scheme: &str) {
    if !items.is_empty() {
        let message = format!("must be empty for {scheme} sources");
        issues.push(ValidationIssue::new(path, message));
    }
}

impl ModelSource {
    fn validate_repository(&self, scheme: &str, repo: &str, issues: &mut Vec<ValidationIssue>) {
        if !is_valid_repository_id(repo) {
            let message = format!("must contain a valid repository id after {scheme}");
            issues.push(ValidationIssue::new("uri", message));
        }
        push_optional_non_blank("revision", &self.revision, issues);
        check_patterns(issues, "include", &self.include);
        check_patterns(issues, "exclude", &self.exclude);
        if self.sha256.is_some() {
            let message = format!("is not allowed for {scheme} sources");
            issues.push(ValidationIssue::new("sha256", message));
        }
    }

    fn validate_https(&self, rest: &str, issues: &mut Vec<ValidationIssue>) {
        if rest.is_empty() {
            let message = "must include a URL after https://";
            issues.push(ValidationIssue::new("uri", message));
        }
        if rest.chars().any(char::is_whitespace) {
            let message = "must not contain whitespace";
            issues.push(ValidationIssue::new("uri", message));
        }
        if self.revision.is_some() {
            let message = "is not allowed for https:// sources";
            issues.push(ValidationIssue::new("revision", message));
        }
        check_empty(issues, "include", &self.include, "https://");
        check_empty(issues, "exclude", &self.exclude, "https://");
        if let Some(sha256) = &self.sha256 {
            push_sha256("sha256", sha256, issues);
        }
    }

    fn validate_file(&self, path: &str, issues: &mut Vec<ValidationIssue>) {
        if path.is_empty() {
            let message = "must include a path after file:///";
            issues.push(ValidationIssue::new("uri", message));
        }
        if self.revision.is_some() {
            let message = "is not allowed for file:/// sources";
            issues.push(ValidationIssue::new("revision", message));
        }
        check_empty(issues, "include", &self.include, "file:///");
        check_empty(issues, "exclude", &self.exclude, "file:///");
        if let Some(sha256) = &self.sha256 {
            push_sha256("sha256", sha256, issues);
        }
    }
}

impl Validate for ModelSource {
    fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        let uri = self.uri.as_str();
        if uri.trim().is_empty() {
            issues.push(ValidationIssue::new("uri", "must not be empty"));
            return issues;
        }
        if uri.trim() != uri {
            let message = "must not have leading or trailing whitespace";
            issues.push(ValidationIssue::new("uri", message));
            return issues;
        }
        if has_control_char(uri) {
            let message = "must not contain control characters";
            issues.push(ValidationIssue::new("uri", message));
            return issues;
        }
        if let Some(repo) = uri.strip_prefix("hf://") {
            self.validate_repository("hf://", repo, &mut issues);
        } else if let Some(repo) = uri.strip_prefix("ms://") {
            self.validate_repository("ms://", repo, &mut issues);
        } else if let Some(rest) = uri.strip_prefix("https://") {
            self.validate_https(rest, &mut issues);
        } else if let Some(path) = uri.strip_prefix("file:///") {
            self.validate_file(path, &mut issues);
        } else {
            let message = "must use a supported URI scheme: hf://, ms://, https://, or file:///";
            issues.push(ValidationIssue::new("uri", message));
        }
        issues
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Defaults {
    #[serde(default)]
    pub temperature: Option<f64>,
    #[serde(default)]
    pub top_p: Option<f64>,
    #[serde(default)]
    pub top_k: Option<u32>,
    #[serde(default)]
    pub repeat_penalty: Option<f64>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub stop: Vec<String>,
}

impl Validate for Defaults {
    fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        if self
            .temperature
            .is_some_and(|temperature| !temperature.is_finite() || temperature < 0.0)
        {
            let message = "must be finite and greater than or equal to 0";
            issues.push(ValidationIssue::new("temperature", message));
        }
        if self
            .top_p
            .is_some_and(|top_p| !(0.0..=1.0).contains(&top_p))
        {
            issues.push(ValidationIssue::new("top_p", "must be between 0 and 1"));
        }
        if self.top_k == Some(0) {
            issues.push(ValidationIssue::new("top_k", "must be greater than 0"));
        }
        if self
            .repeat_penalty
            .is_some_and(|repeat_penalty| !(0.0..).contains(&repeat_penalty))
        {
            let message = "must be greater than or equal to 0";
            issues.push(ValidationIssue::new("repeat_penalty", message));
        }
        if self.max_tokens == Some(0) {
            issues.push(ValidationIssue::new("max_tokens", "must be greater than 0"));
        }
        for (index, item) in self.stop.iter().enumerate() {
            let path = format!("stop[{index}]");
            push_non_blank(&path, item, &mut issues);
        }
        issues
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PromptConfig {
    #[serde(default)]
    pub system: Option<String>,
    #[serde(default)]
    pub template_file: Option<String>,
}

impl Validate for PromptConfig {
    fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        push_optional_non_blank("system", &self.system, &mut issues);
        push_optional_non_blank("template_file", &self.template_file, &mut issues);
        issues
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GpuRequirement {
    Auto,
    Required,
    Off,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourcesConfig {
    #[serde(default)]
    pub gpu: Option<GpuRequirement>,
    #[serde(default)]
    pub min_vram: Option<String>,
}

impl Validate for ResourcesConfig {
    fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        push_optional_non_blank("min_vram", &self.min_vram, &mut issues);
        issues
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelManifest {
    pub schema: u32,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub tasks: Vec<Task>,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub engine: EngineRef,
    pub source: ModelSource,
    #[serde(default)]
    pub defaults: Defaults,
    #[serde(default)]
    pub prompt: PromptConfig,
    #[serde(default)]
    pub resources: ResourcesConfig,
}

impl Validate for ModelManifest {
    fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        push_schema(self.schema, &mut issues);
        push_identifier("name", &self.name, &mut issues);
        push_optional_non_blank("description", &self.description, &mut issues);
        validate_tasks(&self.tasks, &mut issues);
        let mut seen_aliases: HashSet<&str> = HashSet::new();
        for (index, alias) in self.aliases.iter().enumerate() {
            let path = format!("aliases[{index}]");
            push_identifier(&path, alias, &mut issues);
            if alias.as_str() == self.name.as_str() {
                let message = "must not equal the model name";
                issues.push(ValidationIssue::new(path.clone(), message));
            }
            if !seen_aliases.insert(alias.as_str()) {
                let message = format!("duplicate alias `{alias}`");
                issues.push(ValidationIssue::new(path, message));
            }
        }
        push_nested(&mut issues, "engine", self.engine.validate());
        push_nested(&mut issues, "source", self.source.validate());
        push_nested(&mut issues, "defaults", self.defaults.validate());
        push_nested(&mut issues, "prompt", self.prompt.validate());
        push_nested(&mut issues, "resources", self.resources.validate());
        issues
    }
}
