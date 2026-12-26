use modelcruise_core::engine::VersionSchemeName;
use modelcruise_core::version::SchemeVersion;

#[test]
fn llama_build_versions_compare_numerically() {
    let scheme = VersionSchemeName::LlamaBuild;
    let older = scheme.parse_version("b4500").unwrap();
    let newer = scheme.parse_version("b5140").unwrap();
    assert!(older < newer);
    assert_eq!(
        scheme.parse_version("b0").unwrap(),
        SchemeVersion::LlamaBuild(0)
    );
    assert_eq!(
        scheme.parse_version("b0010").unwrap(),
        scheme.parse_version("b10").unwrap()
    );
    assert_eq!(
        scheme.parse_version("b5140").unwrap(),
        SchemeVersion::LlamaBuild(5140)
    );
}

#[test]
fn llama_build_versions_reject_invalid_literals() {
    let scheme = VersionSchemeName::LlamaBuild;
    let invalid = [
        "",
        "b",
        "B4500",
        "b4500x",
        "4500",
        "b-1",
        "b 4500",
        " b10",
        "b1.2",
        "b18446744073709551616",
    ];
    for literal in invalid {
        let error = scheme.parse_version(literal).unwrap_err();
        assert!(
            error.to_string().contains(literal) || literal.is_empty(),
            "unexpected message: {error}"
        );
    }
}

#[test]
fn llama_build_requirements_match_bounds() {
    let scheme = VersionSchemeName::LlamaBuild;
    let requirement = scheme.parse_requirement(">=b4500, <b6000").unwrap();
    assert!(requirement.matches(&SchemeVersion::LlamaBuild(4500)));
    assert!(requirement.matches(&SchemeVersion::LlamaBuild(5999)));
    assert!(!requirement.matches(&SchemeVersion::LlamaBuild(4499)));
    assert!(!requirement.matches(&SchemeVersion::LlamaBuild(6000)));
    let requirement = scheme.parse_requirement(" > b5140 ").unwrap();
    assert!(requirement.matches(&SchemeVersion::LlamaBuild(5141)));
    assert!(!requirement.matches(&SchemeVersion::LlamaBuild(5140)));
    let requirement = scheme.parse_requirement(">= b4500 , <= b5200 ").unwrap();
    assert!(requirement.matches(&SchemeVersion::LlamaBuild(4500)));
    assert!(requirement.matches(&SchemeVersion::LlamaBuild(5200)));
    assert!(!requirement.matches(&SchemeVersion::LlamaBuild(5201)));
    let requirement = scheme.parse_requirement("<b10").unwrap();
    assert!(requirement.matches(&SchemeVersion::LlamaBuild(9)));
    assert!(!requirement.matches(&SchemeVersion::LlamaBuild(10)));
    let requirement = scheme.parse_requirement("=b10").unwrap();
    assert!(requirement.matches(&SchemeVersion::LlamaBuild(10)));
    assert!(!requirement.matches(&SchemeVersion::LlamaBuild(11)));
}

#[test]
fn llama_build_requirements_reject_invalid_syntax() {
    let scheme = VersionSchemeName::LlamaBuild;
    let invalid = [
        "",
        "   ",
        "b4500",
        "*",
        "^b4500",
        "~b4500",
        ">=4500",
        "==b4500",
        ">=b4500,",
        ",>=b4500",
        ">=b4500 <b6000",
        ">=b",
        ">=b1x",
        ">=b1, >=",
        "> =b10",
        ">=b999999999999999999999999",
    ];
    for literal in invalid {
        assert!(
            scheme.parse_requirement(literal).is_err(),
            "`{literal}` should be rejected"
        );
    }
}

#[test]
fn semver_scheme_parses_versions_and_requirements() {
    let scheme = VersionSchemeName::Semver;
    assert_eq!(VersionSchemeName::default(), VersionSchemeName::Semver);
    let version = scheme.parse_version("1.2.3").unwrap();
    assert!(version < scheme.parse_version("1.2.4").unwrap());
    assert!(version > scheme.parse_version("1.2.2").unwrap());
    assert!(scheme.parse_version("1.0.0-alpha").unwrap() < scheme.parse_version("1.0.0").unwrap());
    for literal in ["", "v1.2.3", "1.2", "not-a-version"] {
        assert!(
            scheme.parse_version(literal).is_err(),
            "`{literal}` should be rejected"
        );
    }
    let requirement = scheme.parse_requirement(">=1.2.0, <2.0.0").unwrap();
    assert!(requirement.matches(&scheme.parse_version("1.5.0").unwrap()));
    assert!(!requirement.matches(&scheme.parse_version("2.0.0").unwrap()));
    assert!(!requirement.matches(&scheme.parse_version("1.1.9").unwrap()));
    let requirement = scheme.parse_requirement("*").unwrap();
    assert!(requirement.matches(&scheme.parse_version("0.0.1").unwrap()));
    for literal in ["", "not-a-requirement"] {
        assert!(
            scheme.parse_requirement(literal).is_err(),
            "`{literal}` should be rejected"
        );
    }
}

#[test]
fn semver_prerelease_fixture_matches_wraps_range() {
    let scheme = VersionSchemeName::Semver;
    let requirement = scheme.parse_requirement(">=0.2.20-poly.14, <0.3").unwrap();
    assert!(requirement.matches(&scheme.parse_version("0.2.20-poly.14").unwrap()));
    assert!(requirement.matches(&scheme.parse_version("0.2.20-poly.15").unwrap()));
    assert!(!requirement.matches(&scheme.parse_version("0.2.20-poly.13").unwrap()));
    assert!(requirement.matches(&scheme.parse_version("0.2.21").unwrap()));
    assert!(!requirement.matches(&scheme.parse_version("0.3.0").unwrap()));
}

#[test]
fn requirements_do_not_match_other_scheme_versions() {
    let llama = VersionSchemeName::LlamaBuild;
    let semver = VersionSchemeName::Semver;
    let llama_requirement = llama.parse_requirement(">=b10").unwrap();
    let semver_requirement = semver.parse_requirement(">=1.0.0").unwrap();
    assert!(!llama_requirement.matches(&semver.parse_version("1.2.3").unwrap()));
    assert!(!semver_requirement.matches(&llama.parse_version("b10").unwrap()));
}

#[test]
fn version_errors_include_the_literal() {
    let llama = VersionSchemeName::LlamaBuild;
    let error = llama.parse_requirement("^b4500").unwrap_err();
    assert!(
        error.to_string().contains("^b4500"),
        "unexpected message: {error}"
    );
    let error = llama.parse_version("b45x0").unwrap_err();
    assert!(
        error.to_string().contains("b45x0"),
        "unexpected message: {error}"
    );
    let semver = VersionSchemeName::Semver;
    let error = semver.parse_requirement("nonsense").unwrap_err();
    assert!(
        error.to_string().contains("nonsense"),
        "unexpected message: {error}"
    );
    let error = semver.parse_version("nonsense").unwrap_err();
    assert!(
        error.to_string().contains("nonsense"),
        "unexpected message: {error}"
    );
}
