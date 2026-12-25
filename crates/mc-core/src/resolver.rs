use std::cmp::Ordering;

use semver::Version;
use semver::VersionReq;
use thiserror::Error;

use crate::engine::DriverRequirement;
use crate::engine::EngineDefinition;
use crate::model::EngineRef;
use crate::package::PackageKind;
use crate::package::PackageManifest;
use crate::package::Provide;
use crate::package::Wrap;
use crate::version::SchemeRequirement;
use crate::version::SchemeVersion;
use crate::version::VersionError;

/// The model-side request passed to [`resolve`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolveRequest {
    pub engine: String,
    pub version: Option<String>,
    pub variant: Option<String>,
}

impl ResolveRequest {
    pub fn new(engine: impl Into<String>) -> Self {
        Self {
            engine: engine.into(),
            version: None,
            variant: None,
        }
    }
}

impl From<&EngineRef> for ResolveRequest {
    fn from(engine: &EngineRef) -> Self {
        Self {
            engine: engine.name.clone(),
            version: engine.version.clone(),
            variant: engine.variant.clone(),
        }
    }
}

/// The engine package and optional driver package chosen for a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution {
    pub engine_package: PackageManifest,
    pub engine_version: String,
    pub driver_package: Option<PackageManifest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ResolveError {
    #[error("requested engine `{requested}` does not match engine definition `{defined}`")]
    EngineNameMismatch { requested: String, defined: String },
    #[error("invalid version requirement for engine `{engine}`: {source}")]
    InvalidEngineRequirement {
        engine: String,
        source: VersionError,
    },
    #[error("invalid version requirement for driver `{driver}`: {source}")]
    InvalidDriverRequirement {
        driver: String,
        source: VersionError,
    },
    #[error("no engine package provides `{engine}` with a matching version and variant")]
    NoEnginePackage { engine: String },
    #[error("no compatible driver package `{driver}` is available for engine `{engine}`")]
    NoDriverPackage { engine: String, driver: String },
}

/// Resolve an engine package and its driver package for a model request.
pub fn resolve(
    engine: &EngineDefinition,
    request: &ResolveRequest,
    packages: &[PackageManifest],
) -> Result<Resolution, ResolveError> {
    if request.engine != engine.name {
        return Err(ResolveError::EngineNameMismatch {
            requested: request.engine.clone(),
            defined: engine.name.clone(),
        });
    }
    let requirement = parse_engine_requirement(engine, request)?;
    let selected = select_engine(engine, request, requirement.as_ref(), packages)?;
    let driver_package = match &engine.driver {
        Some(requirement) => {
            let package = select_driver(engine, requirement, &selected.version, packages)?;
            Some(package)
        }
        None => None,
    };
    Ok(Resolution {
        engine_package: selected.package.clone(),
        engine_version: selected.version_literal.to_string(),
        driver_package,
    })
}

fn engine_requirement_error(engine: &EngineDefinition, source: VersionError) -> ResolveError {
    ResolveError::InvalidEngineRequirement {
        engine: engine.name.clone(),
        source,
    }
}

fn parse_engine_requirement(
    engine: &EngineDefinition,
    request: &ResolveRequest,
) -> Result<Option<SchemeRequirement>, ResolveError> {
    let Some(literal) = &request.version else {
        return Ok(None);
    };
    match engine.version_scheme.parse_requirement(literal) {
        Ok(requirement) => Ok(Some(requirement)),
        Err(source) => Err(engine_requirement_error(engine, source)),
    }
}

struct EngineCandidate<'a> {
    package: &'a PackageManifest,
    version: SchemeVersion,
    version_literal: &'a str,
}

fn select_engine<'a>(
    engine: &EngineDefinition,
    request: &ResolveRequest,
    requirement: Option<&SchemeRequirement>,
    packages: &'a [PackageManifest],
) -> Result<EngineCandidate<'a>, ResolveError> {
    let name = engine.name.as_str();
    let mut best: Option<EngineCandidate<'a>> = None;
    for package in packages {
        if package.kind != PackageKind::Engine {
            continue;
        }
        let Some(provide) = find_provide(package, name) else {
            continue;
        };
        let Ok(version) = engine.version_scheme.parse_version(&provide.version) else {
            continue;
        };
        if requirement.is_some_and(|req| !req.matches(&version)) {
            continue;
        }
        if !variant_matches(package, request.variant.as_deref()) {
            continue;
        }
        let candidate = EngineCandidate {
            package,
            version,
            version_literal: provide.version.as_str(),
        };
        let better = match &best {
            Some(current) => is_better(&candidate, current, &engine.prefer),
            None => true,
        };
        if better {
            best = Some(candidate);
        }
    }
    match best {
        Some(selected) => Ok(selected),
        None => Err(ResolveError::NoEnginePackage {
            engine: engine.name.clone(),
        }),
    }
}

fn find_provide<'a>(package: &'a PackageManifest, engine: &str) -> Option<&'a Provide> {
    package.provides.iter().find(|p| p.engine == engine)
}

fn variant_matches(package: &PackageManifest, variant: Option<&str>) -> bool {
    let Some(variant) = variant else {
        return true;
    };
    package.variant.as_deref() == Some(variant)
}

fn is_better(a: &EngineCandidate<'_>, b: &EngineCandidate<'_>, prefer: &[String]) -> bool {
    engine_candidate_order(a, b, prefer) == Ordering::Less
}

fn engine_candidate_order(
    a: &EngineCandidate<'_>,
    b: &EngineCandidate<'_>,
    prefer: &[String],
) -> Ordering {
    let a_rank = variant_rank(prefer, a.package.variant.as_deref());
    let b_rank = variant_rank(prefer, b.package.variant.as_deref());
    let variant_order = compare_variant_rank(a_rank, b_rank);
    variant_order
        .then_with(|| b.version.cmp(&a.version))
        .then_with(|| b.package.version.cmp(&a.package.version))
        .then_with(|| a.package.name.cmp(&b.package.name))
}

enum VariantRank<'a> {
    Listed(usize),
    Unlisted(&'a str),
}

fn variant_rank<'a>(prefer: &[String], variant: Option<&'a str>) -> VariantRank<'a> {
    let Some(name) = variant else {
        return VariantRank::Unlisted("");
    };
    match prefer.iter().position(|item| item.as_str() == name) {
        Some(index) => VariantRank::Listed(index),
        None => VariantRank::Unlisted(name),
    }
}

fn compare_variant_rank(a: VariantRank<'_>, b: VariantRank<'_>) -> Ordering {
    match (a, b) {
        (VariantRank::Listed(a), VariantRank::Listed(b)) => a.cmp(&b),
        (VariantRank::Listed(_), VariantRank::Unlisted(_)) => Ordering::Less,
        (VariantRank::Unlisted(_), VariantRank::Listed(_)) => Ordering::Greater,
        (VariantRank::Unlisted(a), VariantRank::Unlisted(b)) => a.cmp(b),
    }
}

fn parse_driver_version_req(
    requirement: &DriverRequirement,
) -> Result<Option<VersionReq>, ResolveError> {
    let Some(literal) = &requirement.version else {
        return Ok(None);
    };
    match VersionReq::parse(literal) {
        Ok(version_req) => Ok(Some(version_req)),
        Err(error) => {
            let source = VersionError::SemverRequirement {
                literal: literal.clone(),
                message: error.to_string(),
            };
            Err(ResolveError::InvalidDriverRequirement {
                driver: requirement.name.clone(),
                source,
            })
        }
    }
}

fn driver_version_matches(requirement: Option<&VersionReq>, version: &Version) -> bool {
    requirement.is_none_or(|req| req.matches(version))
}

fn select_driver(
    engine: &EngineDefinition,
    requirement: &DriverRequirement,
    engine_version: &SchemeVersion,
    packages: &[PackageManifest],
) -> Result<PackageManifest, ResolveError> {
    let version_req = parse_driver_version_req(requirement)?;
    let mut best: Option<&PackageManifest> = None;
    for package in packages {
        if package.kind != PackageKind::Driver || package.name != requirement.name {
            continue;
        }
        if !driver_version_matches(version_req.as_ref(), &package.version) {
            continue;
        }
        if package.protocol.as_ref() != Some(&engine.protocol) {
            continue;
        }
        if !wrap_accepts(engine, package, engine_version) {
            continue;
        }
        let better = match best {
            Some(current) => driver_package_order(package, current) == Ordering::Less,
            None => true,
        };
        if better {
            best = Some(package);
        }
    }
    match best {
        Some(package) => Ok(package.clone()),
        None => Err(ResolveError::NoDriverPackage {
            engine: engine.name.clone(),
            driver: requirement.name.clone(),
        }),
    }
}

fn driver_package_order(a: &PackageManifest, b: &PackageManifest) -> Ordering {
    b.version.cmp(&a.version).then_with(|| a.name.cmp(&b.name))
}

fn wrap_accepts(engine: &EngineDefinition, pkg: &PackageManifest, version: &SchemeVersion) -> bool {
    pkg.wraps.iter().any(|w| wrap_matches(engine, w, version))
}

fn wrap_matches(engine: &EngineDefinition, wrap: &Wrap, version: &SchemeVersion) -> bool {
    if wrap.engine.as_str() != engine.name.as_str() {
        return false;
    }
    match engine.version_scheme.parse_requirement(&wrap.version) {
        Ok(requirement) => requirement.matches(version),
        Err(_) => false,
    }
}
