use std::collections::{BTreeMap, HashSet};

use semver::VersionReq;
use serde::{Deserialize, Serialize};
use toml::Value;

use crate::config::Validate;
use crate::config::ValidationIssue;
use crate::config::is_identifier;
use crate::config::push_identifier;
use crate::config::push_nested;
use crate::config::push_non_blank;
use crate::config::push_optional_non_blank;
use crate::config::push_schema;
use crate::model::ResourcesConfig;
use crate::model::Task;
use crate::model::validate_tasks;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Protocol {
    OpenaiHttp,
    SystemoneHttp,
    ComfyuiHttp,
    Cli,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VersionSchemeName {
    #[default]
    Semver,
    LlamaBuild,
}

impl VersionSchemeName {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Semver => "semver",
            Self::LlamaBuild => "llama-build",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DriverRequirement {
    pub name: String,
    #[serde(default)]
    pub version: Option<String>,
}

impl Validate for DriverRequirement {
    fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        push_identifier("name", &self.name, &mut issues);
        if let Some(Err(error)) = self.version.as_deref().map(VersionReq::parse) {
            let message = format!("invalid semver requirement: {error}");
            issues.push(ValidationIssue::new("version", message));
        }
        issues
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecConfig {
    pub command: Vec<String>,
    #[serde(default)]
    pub args: Vec<String>,
}

impl Validate for ExecConfig {
    fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        if self.command.is_empty() {
            issues.push(ValidationIssue::new("command", "must not be empty"));
        }
        for (index, item) in self.command.iter().enumerate() {
            let path = format!("command[{index}]");
            push_non_blank(&path, item, &mut issues);
        }
        for (index, item) in self.args.iter().enumerate() {
            let path = format!("args[{index}]");
            push_non_blank(&path, item, &mut issues);
        }
        issues
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ParamType {
    Integer,
    String,
    Boolean,
    Enum,
    Path,
    List,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParamSpec {
    #[serde(rename = "type")]
    pub r#type: ParamType,
    #[serde(default)]
    pub default: Option<Value>,
    #[serde(default)]
    pub min: Option<i64>,
    #[serde(default)]
    pub max: Option<i64>,
    #[serde(default)]
    pub values: Option<Vec<String>>,
    #[serde(default)]
    pub flag: Option<String>,
}

fn enum_value_listed(values: &Option<Vec<String>>, value: &str) -> bool {
    values
        .as_ref()
        .is_some_and(|values| values.iter().any(|item| item.as_str() == value))
}

impl ParamSpec {
    fn default_matches_type(&self) -> bool {
        match (&self.default, self.r#type) {
            (None, _) => true,
            (Some(Value::Integer(_)), ParamType::Integer) => true,
            (Some(Value::String(_)), ParamType::String | ParamType::Path) => true,
            (Some(Value::Boolean(_)), ParamType::Boolean) => true,
            (Some(Value::String(value)), ParamType::Enum) => enum_value_listed(&self.values, value),
            (Some(Value::Array(_)), ParamType::List) => true,
            _ => false,
        }
    }
}

impl Validate for ParamSpec {
    fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        if self.r#type == ParamType::Enum {
            match &self.values {
                Some(values) if !values.is_empty() => {
                    let mut seen = HashSet::new();
                    for (index, value) in values.iter().enumerate() {
                        let path = format!("values[{index}]");
                        push_non_blank(&path, value, &mut issues);
                        if !seen.insert(value.as_str()) {
                            let message = format!("duplicate value `{value}`");
                            issues.push(ValidationIssue::new(path, message));
                        }
                    }
                }
                _ => {
                    let message = "must be a non-empty list for enum parameters";
                    issues.push(ValidationIssue::new("values", message));
                }
            }
        } else if self.values.is_some() {
            let message = "is only allowed for enum parameters";
            issues.push(ValidationIssue::new("values", message));
        }
        if self.r#type != ParamType::Integer && self.min.is_some() {
            let message = "is only allowed for integer parameters";
            issues.push(ValidationIssue::new("min", message));
        }
        if self.r#type != ParamType::Integer && self.max.is_some() {
            let message = "is only allowed for integer parameters";
            issues.push(ValidationIssue::new("max", message));
        }
        let reversed_bounds = match (self.r#type, self.min, self.max) {
            (ParamType::Integer, Some(min), Some(max)) if min > max => Some(max),
            _ => None,
        };
        if let Some(max) = reversed_bounds {
            let message = format!("must be less than or equal to max ({max})");
            issues.push(ValidationIssue::new("min", message));
        }
        if !self.default_matches_type() {
            let message = match self.r#type {
                ParamType::Integer => "must be an integer for integer parameters",
                ParamType::String => "must be a string for string parameters",
                ParamType::Path => "must be a string for path parameters",
                ParamType::Boolean => "must be a boolean for boolean parameters",
                ParamType::Enum => "must be a string listed in values for enum parameters",
                ParamType::List => "must be an array for list parameters",
            };
            issues.push(ValidationIssue::new("default", message));
        }
        if let Some(flag) = &self.flag {
            push_non_blank("flag", flag, &mut issues);
        }
        issues
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LifecycleConfig {
    #[serde(default)]
    pub ready_path: Option<String>,
    #[serde(default)]
    pub ready_timeout_secs: Option<u64>,
    #[serde(default)]
    pub shutdown_grace_secs: Option<u64>,
    #[serde(default)]
    pub max_in_flight: Option<u32>,
}

impl Validate for LifecycleConfig {
    fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        push_optional_non_blank("ready_path", &self.ready_path, &mut issues);
        if self.ready_timeout_secs == Some(0) {
            let message = "must be greater than 0";
            issues.push(ValidationIssue::new("ready_timeout_secs", message));
        }
        if self.shutdown_grace_secs == Some(0) {
            let message = "must be greater than 0";
            issues.push(ValidationIssue::new("shutdown_grace_secs", message));
        }
        if self.max_in_flight == Some(0) {
            let message = "must be greater than 0";
            issues.push(ValidationIssue::new("max_in_flight", message));
        }
        issues
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineDefinition {
    pub schema: u32,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub tasks: Vec<Task>,
    pub protocol: Protocol,
    #[serde(default)]
    pub version_scheme: VersionSchemeName,
    #[serde(default)]
    pub prefer: Vec<String>,
    #[serde(default)]
    pub driver: Option<DriverRequirement>,
    pub exec: ExecConfig,
    #[serde(default)]
    pub params: BTreeMap<String, ParamSpec>,
    #[serde(default)]
    pub lifecycle: LifecycleConfig,
    #[serde(default)]
    pub resources: ResourcesConfig,
}

impl Validate for EngineDefinition {
    fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        push_schema(self.schema, &mut issues);
        push_identifier("name", &self.name, &mut issues);
        push_optional_non_blank("description", &self.description, &mut issues);
        validate_tasks(&self.tasks, &mut issues);
        let mut seen_prefer = HashSet::new();
        for (index, variant) in self.prefer.iter().enumerate() {
            let path = format!("prefer[{index}]");
            push_identifier(&path, variant, &mut issues);
            if !seen_prefer.insert(variant.as_str()) {
                let message = format!("duplicate variant `{variant}`");
                issues.push(ValidationIssue::new(path, message));
            }
        }
        if let Some(driver) = &self.driver {
            push_nested(&mut issues, "driver", driver.validate());
        }
        push_nested(&mut issues, "exec", self.exec.validate());
        for (name, spec) in &self.params {
            if !is_identifier(name) {
                let message = "parameter name must be a valid identifier";
                issues.push(ValidationIssue::new(format!("params.{name}"), message));
            }
            push_nested(&mut issues, &format!("params.{name}"), spec.validate());
        }
        push_nested(&mut issues, "lifecycle", self.lifecycle.validate());
        push_nested(&mut issues, "resources", self.resources.validate());
        issues
    }
}
