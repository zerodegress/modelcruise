use serde::{Deserialize, Serialize};

use crate::config::Validate;
use crate::config::ValidationIssue;
use crate::config::push_optional_identifier;
use crate::config::push_optional_non_blank;
use crate::config::push_schema;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryFile {
    pub schema: u32,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

impl Validate for RegistryFile {
    fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        push_schema(self.schema, &mut issues);
        push_optional_identifier("name", &self.name, &mut issues);
        push_optional_non_blank("description", &self.description, &mut issues);
        issues
    }
}
