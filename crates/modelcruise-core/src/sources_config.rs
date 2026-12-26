use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::config::Validate;
use crate::config::ValidationIssue;
use crate::config::push_identifier;
use crate::config::push_nested;
use crate::config::push_non_blank;
use crate::config::push_optional_non_blank;
use crate::config::push_schema;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourcesFile {
    pub schema: u32,
    #[serde(default)]
    pub sources: Vec<SourceEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceEntry {
    pub id: String,
    pub git: String,
    #[serde(default, rename = "ref")]
    pub r#ref: Option<String>,
    #[serde(default)]
    pub root: Option<String>,
}

impl Validate for SourceEntry {
    fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        push_identifier("id", &self.id, &mut issues);
        push_non_blank("git", &self.git, &mut issues);
        push_optional_non_blank("ref", &self.r#ref, &mut issues);
        push_optional_non_blank("root", &self.root, &mut issues);
        issues
    }
}

impl Validate for SourcesFile {
    fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        push_schema(self.schema, &mut issues);
        let mut seen_ids = HashSet::new();
        for (index, source) in self.sources.iter().enumerate() {
            let prefix = format!("sources[{index}]");
            push_nested(&mut issues, &prefix, source.validate());
            if !seen_ids.insert(source.id.as_str()) {
                let message = format!("duplicate source id `{}`", source.id);
                let path = format!("sources[{index}].id");
                issues.push(ValidationIssue::new(path, message));
            }
        }
        issues
    }
}
