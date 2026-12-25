use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::config::Validate;
use crate::config::ValidationIssue;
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineRef {
    pub name: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub variant: Option<String>,
}

impl Validate for EngineRef {
    fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        push_identifier("name", &self.name, &mut issues);
        push_optional_non_blank("version", &self.version, &mut issues);
        push_optional_identifier("variant", &self.variant, &mut issues);
        issues
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModelSourceKind {
    Huggingface,
    Modelscope,
    Local,
    Url,
}

impl ModelSourceKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Huggingface => "huggingface",
            Self::Modelscope => "modelscope",
            Self::Local => "local",
            Self::Url => "url",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSource {
    pub kind: ModelSourceKind,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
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

fn check_string_list(issues: &mut Vec<ValidationIssue>, path: &str, items: &[String]) {
    for (index, item) in items.iter().enumerate() {
        let item_path = format!("{path}[{index}]");
        push_non_blank(&item_path, item, issues);
    }
}

impl Validate for ModelSource {
    fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        let kind = self.kind.as_str();
        match self.kind {
            ModelSourceKind::Huggingface | ModelSourceKind::Modelscope => {
                check_required(&mut issues, "repo", self.repo.is_some(), kind);
                push_optional_non_blank("repo", &self.repo, &mut issues);
                push_optional_non_blank("revision", &self.revision, &mut issues);
                push_optional_non_blank("endpoint", &self.endpoint, &mut issues);
                check_string_list(&mut issues, "include", &self.include);
                check_string_list(&mut issues, "exclude", &self.exclude);
                check_allowed(&mut issues, "path", self.path.is_some(), kind);
                check_allowed(&mut issues, "url", self.url.is_some(), kind);
                check_allowed(&mut issues, "sha256", self.sha256.is_some(), kind);
            }
            ModelSourceKind::Local => {
                check_required(&mut issues, "path", self.path.is_some(), kind);
                push_optional_non_blank("path", &self.path, &mut issues);
                check_allowed(&mut issues, "repo", self.repo.is_some(), kind);
                check_allowed(&mut issues, "revision", self.revision.is_some(), kind);
                check_allowed(&mut issues, "endpoint", self.endpoint.is_some(), kind);
                check_allowed(&mut issues, "include", !self.include.is_empty(), kind);
                check_allowed(&mut issues, "exclude", !self.exclude.is_empty(), kind);
                check_allowed(&mut issues, "url", self.url.is_some(), kind);
                check_allowed(&mut issues, "sha256", self.sha256.is_some(), kind);
            }
            ModelSourceKind::Url => {
                check_required(&mut issues, "url", self.url.is_some(), kind);
                push_optional_non_blank("url", &self.url, &mut issues);
                if let Some(sha256) = &self.sha256 {
                    push_sha256("sha256", sha256, &mut issues);
                }
                check_allowed(&mut issues, "repo", self.repo.is_some(), kind);
                check_allowed(&mut issues, "revision", self.revision.is_some(), kind);
                check_allowed(&mut issues, "endpoint", self.endpoint.is_some(), kind);
                check_allowed(&mut issues, "include", !self.include.is_empty(), kind);
                check_allowed(&mut issues, "exclude", !self.exclude.is_empty(), kind);
                check_allowed(&mut issues, "path", self.path.is_some(), kind);
            }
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
