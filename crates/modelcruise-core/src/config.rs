use std::fmt;

use serde::de::DeserializeOwned;

/// One validation failure anchored at a configuration path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationIssue {
    pub path: String,
    pub message: String,
}

impl ValidationIssue {
    pub fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
        }
    }
}

/// Implemented by every configuration type checked by [`parse_toml`].
pub trait Validate {
    fn validate(&self) -> Vec<ValidationIssue>;
}

#[derive(Debug)]
pub enum ConfigError {
    Parse(toml::de::Error),
    Validation(Vec<ValidationIssue>),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse(error) => write!(f, "invalid TOML: {error}"),
            Self::Validation(issues) => {
                write!(f, "configuration is invalid")?;
                for issue in issues {
                    write!(f, "; {}: {}", issue.path, issue.message)?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Parse(error) => Some(error),
            Self::Validation(_) => None,
        }
    }
}

impl From<toml::de::Error> for ConfigError {
    fn from(error: toml::de::Error) -> Self {
        Self::Parse(error)
    }
}

pub fn parse_toml<T>(input: &str) -> Result<T, ConfigError>
where
    T: DeserializeOwned + Validate,
{
    let value: T = toml::from_str(input)?;
    let issues = value.validate();
    if issues.is_empty() {
        Ok(value)
    } else {
        Err(ConfigError::Validation(issues))
    }
}

pub(crate) fn push_schema(schema: u32, issues: &mut Vec<ValidationIssue>) {
    if schema != 1 {
        let message = format!("must be 1, found {schema}");
        issues.push(ValidationIssue::new("schema", message));
    }
}

pub(crate) fn is_identifier(value: &str) -> bool {
    let mut bytes = value.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if value.len() > 100 || !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes.all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
    })
}

pub(crate) fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) fn is_env_var_name(value: &str) -> bool {
    let mut bytes = value.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub(crate) fn push_env(
    prefix: &str,
    env: &std::collections::BTreeMap<String, String>,
    issues: &mut Vec<ValidationIssue>,
) {
    for (key, value) in env {
        let path = format!("{prefix}.{key}");
        if !is_env_var_name(key) {
            issues.push(ValidationIssue::new(
                path.clone(),
                "must be a valid environment variable name",
            ));
        }
        if value.contains('\0') {
            issues.push(ValidationIssue::new(
                path,
                "must not contain NUL characters",
            ));
        }
    }
}

pub(crate) fn push_identifier(path: &str, value: &str, issues: &mut Vec<ValidationIssue>) {
    if !is_identifier(value) {
        issues.push(ValidationIssue::new(path, "must be a valid identifier"));
    }
}

pub(crate) fn push_optional_identifier(
    path: &str,
    value: &Option<String>,
    issues: &mut Vec<ValidationIssue>,
) {
    if let Some(value) = value {
        push_identifier(path, value, issues);
    }
}

pub(crate) fn push_non_blank(path: &str, value: &str, issues: &mut Vec<ValidationIssue>) {
    if value.trim().is_empty() {
        issues.push(ValidationIssue::new(path, "must not be blank"));
    }
}

pub(crate) fn push_optional_non_blank(
    path: &str,
    value: &Option<String>,
    issues: &mut Vec<ValidationIssue>,
) {
    if let Some(value) = value {
        push_non_blank(path, value, issues);
    }
}

pub(crate) fn push_sha256(path: &str, value: &str, issues: &mut Vec<ValidationIssue>) {
    if !is_sha256_hex(value) {
        issues.push(ValidationIssue::new(
            path,
            "must be 64 hexadecimal characters",
        ));
    }
}

pub(crate) fn push_nested(
    issues: &mut Vec<ValidationIssue>,
    prefix: &str,
    nested: Vec<ValidationIssue>,
) {
    for issue in nested {
        issues.push(ValidationIssue {
            path: format!("{prefix}.{}", issue.path),
            message: issue.message,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::is_identifier;
    use super::is_sha256_hex;

    #[test]
    fn identifier_accepts_contract_pattern() {
        assert!(is_identifier("a"));
        assert!(is_identifier("qwen2.5-7b_instruct"));
        assert!(is_identifier("0start"));
        assert!(is_identifier(&"a".repeat(100)));
    }

    #[test]
    fn identifier_rejects_invalid_values() {
        assert!(!is_identifier(""));
        assert!(!is_identifier(&"a".repeat(101)));
        assert!(!is_identifier("Upper"));
        assert!(!is_identifier("-leading"));
        assert!(!is_identifier(".leading"));
        assert!(!is_identifier("_leading"));
        assert!(!is_identifier("has space"));
        assert!(!is_identifier("has/slash"));
        assert!(!is_identifier("模型"));
    }

    #[test]
    fn sha256_accepts_64_hex_characters() {
        assert!(is_sha256_hex(&"0".repeat(64)));
        assert!(is_sha256_hex(&"aB".repeat(32)));
    }

    #[test]
    fn sha256_rejects_wrong_length_and_non_hex() {
        let mut value = "0".repeat(63);
        value.push('g');
        assert!(!is_sha256_hex(""));
        assert!(!is_sha256_hex(&"0".repeat(63)));
        assert!(!is_sha256_hex(&"0".repeat(65)));
        assert!(!is_sha256_hex(&value));
        assert!(!is_sha256_hex(&"é".repeat(32)));
    }
}
