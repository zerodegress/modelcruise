use thiserror::Error;

use crate::engine::VersionSchemeName;

/// A parsed engine version in the scheme that produced it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SchemeVersion {
    Semver(semver::Version),
    LlamaBuild(u64),
}

/// A parsed engine version constraint in the scheme that produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchemeRequirement {
    Semver(semver::VersionReq),
    LlamaBuild(LlamaBuildRequirement),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LlamaBuildRequirement {
    comparators: Vec<LlamaBuildComparator>,
}

impl LlamaBuildRequirement {
    pub fn matches(&self, version: u64) -> bool {
        self.comparators.iter().all(|item| item.matches(version))
    }
}

impl SchemeRequirement {
    pub fn matches(&self, version: &SchemeVersion) -> bool {
        match (self, version) {
            (Self::Semver(req), SchemeVersion::Semver(ver)) => req.matches(ver),
            (Self::LlamaBuild(req), SchemeVersion::LlamaBuild(build)) => req.matches(*build),
            _ => false,
        }
    }
}

impl VersionSchemeName {
    /// Parse a version literal under this scheme.
    pub fn parse_version(self, literal: &str) -> Result<SchemeVersion, VersionError> {
        match self {
            Self::Semver => {
                let parsed = semver::Version::parse(literal);
                match parsed {
                    Ok(version) => Ok(SchemeVersion::Semver(version)),
                    Err(error) => Err(VersionError::SemverVersion {
                        literal: literal.to_string(),
                        message: error.to_string(),
                    }),
                }
            }
            Self::LlamaBuild => {
                let version = parse_llama_build_version(literal)?;
                Ok(SchemeVersion::LlamaBuild(version))
            }
        }
    }

    /// Parse a version requirement under this scheme.
    pub fn parse_requirement(self, literal: &str) -> Result<SchemeRequirement, VersionError> {
        match self {
            Self::Semver => {
                let parsed = semver::VersionReq::parse(literal);
                match parsed {
                    Ok(requirement) => Ok(SchemeRequirement::Semver(requirement)),
                    Err(error) => Err(VersionError::SemverRequirement {
                        literal: literal.to_string(),
                        message: error.to_string(),
                    }),
                }
            }
            Self::LlamaBuild => {
                let requirement = parse_llama_build_requirement(literal)?;
                Ok(SchemeRequirement::LlamaBuild(requirement))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum VersionError {
    #[error("invalid semver version `{literal}`: {message}")]
    SemverVersion { literal: String, message: String },
    #[error("invalid semver requirement `{literal}`: {message}")]
    SemverRequirement { literal: String, message: String },
    #[error("invalid llama-build version `{literal}`: expected b followed by digits")]
    LlamaBuildVersion { literal: String },
    #[error("invalid llama-build requirement `{literal}`: {message}")]
    LlamaBuildRequirement { literal: String, message: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LlamaBuildComparator {
    op: LlamaBuildOp,
    bound: u64,
}

impl LlamaBuildComparator {
    fn matches(&self, version: u64) -> bool {
        match self.op {
            LlamaBuildOp::GreaterEqual => version >= self.bound,
            LlamaBuildOp::Greater => version > self.bound,
            LlamaBuildOp::LessEqual => version <= self.bound,
            LlamaBuildOp::Less => version < self.bound,
            LlamaBuildOp::Equal => version == self.bound,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LlamaBuildOp {
    GreaterEqual,
    Greater,
    LessEqual,
    Less,
    Equal,
}

fn build_error(literal: &str) -> VersionError {
    VersionError::LlamaBuildVersion {
        literal: literal.to_string(),
    }
}

fn requirement_error(literal: &str, message: &str) -> VersionError {
    VersionError::LlamaBuildRequirement {
        literal: literal.to_string(),
        message: message.to_string(),
    }
}

fn parse_llama_build_version(literal: &str) -> Result<u64, VersionError> {
    let Some(digits) = literal.strip_prefix('b') else {
        return Err(build_error(literal));
    };
    let valid = !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit());
    if !valid {
        return Err(build_error(literal));
    }
    digits.parse::<u64>().map_err(|_| build_error(literal))
}

fn parse_llama_build_requirement(literal: &str) -> Result<LlamaBuildRequirement, VersionError> {
    let trimmed = literal.trim();
    if trimmed.is_empty() {
        let message = "requirement must not be empty";
        return Err(requirement_error(literal, message));
    }
    let mut comparators = Vec::new();
    for clause in trimmed.split(',') {
        let comparator = parse_llama_build_clause(clause.trim())
            .map_err(|message| requirement_error(literal, &message))?;
        comparators.push(comparator);
    }
    Ok(LlamaBuildRequirement { comparators })
}

fn parse_llama_build_clause(clause: &str) -> Result<LlamaBuildComparator, String> {
    let (op, rest) = if let Some(rest) = clause.strip_prefix(">=") {
        (LlamaBuildOp::GreaterEqual, rest)
    } else if let Some(rest) = clause.strip_prefix("<=") {
        (LlamaBuildOp::LessEqual, rest)
    } else if let Some(rest) = clause.strip_prefix('>') {
        (LlamaBuildOp::Greater, rest)
    } else if let Some(rest) = clause.strip_prefix('<') {
        (LlamaBuildOp::Less, rest)
    } else if let Some(rest) = clause.strip_prefix('=') {
        (LlamaBuildOp::Equal, rest)
    } else {
        return Err(format!(
            "clause `{clause}` must start with >=, >, <=, <, or ="
        ));
    };
    let rest = rest.trim();
    let Some(digits) = rest.strip_prefix('b') else {
        return Err(format!("clause `{clause}` must use a bNNNN version"));
    };
    let valid = !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit());
    if !valid {
        return Err(format!("clause `{clause}` must use a bNNNN version"));
    }
    let Ok(bound) = digits.parse::<u64>() else {
        let message = format!("clause `{clause}` has an out-of-range build number");
        return Err(message);
    };
    Ok(LlamaBuildComparator { op, bound })
}
