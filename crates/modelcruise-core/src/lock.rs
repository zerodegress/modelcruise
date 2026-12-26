use semver::Version;
use serde::{Deserialize, Serialize};

use crate::config::Validate;
use crate::config::ValidationIssue;
use crate::config::push_schema;
use crate::model::ModelSource;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelLock {
    pub schema: u32,
    pub model: String,
    pub definition: LockedDefinition,
    pub model_sources: Vec<LockedModelSource>,
    pub engine: LockedEngineSelection,
}

impl Validate for ModelLock {
    fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        push_schema(self.schema, &mut issues);
        issues
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockedDefinition {
    pub source: String,
    #[serde(default)]
    pub commit: Option<String>,
    pub digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockedModelSource {
    pub source: ModelSource,
    #[serde(default)]
    pub revision: Option<String>,
    pub files: Vec<LockedFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockedFile {
    pub path: String,
    pub digest: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockedEngineSelection {
    pub engine: String,
    pub engine_version: String,
    pub variant: String,
    pub package: LockedPackage,
    #[serde(default)]
    pub driver: Option<LockedPackage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockedPackage {
    pub name: String,
    pub version: Version,
    pub digest: String,
}
