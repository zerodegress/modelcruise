use std::collections::BTreeMap;

use modelcruise_core::config::parse_toml;
use modelcruise_core::engine::EngineDefinition;
use modelcruise_core::model::EngineRef;
use modelcruise_core::package::PackageManifest;
use modelcruise_core::resolver::ResolveError;
use modelcruise_core::resolver::ResolveRequest;
use modelcruise_core::resolver::resolve;

fn simple_engine(name: &str, scheme: &str, prefer: &str, driver: &str) -> EngineDefinition {
    let input = format!(
        r#"schema = 1
name = "{name}"
tasks = ["chat"]
protocol = "openai-http"
version_scheme = "{scheme}"
prefer = {prefer}
{driver}
[exec]
command = ["engine-bin"]
"#
    );
    parse_toml(&input).expect("valid engine fixture")
}

fn engine_package(
    engine_name: &str,
    name: &str,
    package_version: &str,
    variant: &str,
    engine_version: &str,
) -> PackageManifest {
    let input = format!(
        r#"schema = 1
kind = "engine"
name = "{name}"
version = "{package_version}"
variant = "{variant}"
provides = [{{ engine = "{engine_name}", version = "{engine_version}" }}]

[source]
kind = "local"
path = "packages/{name}-{package_version}.tar.gz"
"#
    );
    parse_toml(&input).expect("valid engine package fixture")
}

fn driver_package(
    engine_name: &str,
    name: &str,
    version: &str,
    protocol: &str,
    wrap_version: &str,
) -> PackageManifest {
    let input = format!(
        r#"schema = 1
kind = "driver"
name = "{name}"
version = "{version}"
protocol = "{protocol}"
wraps = [{{ engine = "{engine_name}", version = "{wrap_version}" }}]

[source]
kind = "local"
path = "packages/{name}-{version}.tar.gz"
"#
    );
    parse_toml(&input).expect("valid driver package fixture")
}

fn build_request(engine: &str, version: Option<&str>, variant: Option<&str>) -> ResolveRequest {
    ResolveRequest {
        engine: engine.to_string(),
        version: version.map(str::to_owned),
        variant: variant.map(str::to_owned),
    }
}

fn llama_engine(prefer: &str) -> EngineDefinition {
    simple_engine("llama.cpp", "llama-build", prefer, "")
}

fn llama_packages() -> [PackageManifest; 2] {
    [
        engine_package("llama.cpp", "llama.cpp-cuda", "2026.12.0", "cuda", "b5140"),
        engine_package("llama.cpp", "llama.cpp-cpu", "2026.12.0", "cpu", "b5200"),
    ]
}

#[test]
fn variant_preference_beats_newer_engine_version() {
    let engine = llama_engine("[\"cuda\", \"cpu\"]");
    let packages = llama_packages();
    let request = build_request("llama.cpp", Some(">=b4500, <b6000"), None);
    let resolution = resolve(&engine, &request, &packages).unwrap();
    assert_eq!(resolution.engine_package.name, "llama.cpp-cuda");
    assert_eq!(resolution.engine_version, "b5140");
    assert_eq!(resolution.driver_package, None);
}

#[test]
fn version_constraint_excludes_preferred_variant() {
    let engine = llama_engine("[\"cuda\", \"cpu\"]");
    let packages = llama_packages();
    let request = build_request("llama.cpp", Some(">=b5200, <b6000"), None);
    let resolution = resolve(&engine, &request, &packages).unwrap();
    assert_eq!(resolution.engine_package.name, "llama.cpp-cpu");
    assert_eq!(resolution.engine_version, "b5200");
}

#[test]
fn explicit_variant_pin_restricts_candidates() {
    let engine = llama_engine("[\"cuda\", \"cpu\"]");
    let packages = [
        engine_package("llama.cpp", "llama.cpp-cuda", "2026.12.0", "cuda", "b5900"),
        engine_package("llama.cpp", "llama.cpp-cpu", "2026.12.0", "cpu", "b5200"),
    ];
    let request = build_request("llama.cpp", Some(">=b4500, <b6000"), Some("cpu"));
    let resolution = resolve(&engine, &request, &packages).unwrap();
    assert_eq!(resolution.engine_package.name, "llama.cpp-cpu");
    assert_eq!(resolution.engine_version, "b5200");
}

#[test]
fn highest_engine_version_within_variant_wins() {
    let engine = llama_engine("[\"cuda\", \"cpu\"]");
    let packages = [
        engine_package("llama.cpp", "llama.cpp-cuda", "2026.12.0", "cuda", "b5140"),
        engine_package(
            "llama.cpp",
            "llama.cpp-cuda-next",
            "2026.12.0",
            "cuda",
            "b5180",
        ),
    ];
    let request = build_request("llama.cpp", None, None);
    let resolution = resolve(&engine, &request, &packages).unwrap();
    assert_eq!(resolution.engine_package.name, "llama.cpp-cuda-next");
    assert_eq!(resolution.engine_version, "b5180");
}

#[test]
fn package_version_then_name_break_ties_within_variant() {
    let engine = llama_engine("[\"cuda\", \"cpu\"]");
    let packages = [
        engine_package("llama.cpp", "aaa-cuda", "2026.11.0", "cuda", "b5140"),
        engine_package("llama.cpp", "zzz-cuda", "2026.12.0", "cuda", "b5140"),
    ];
    let request = build_request("llama.cpp", None, None);
    let resolution = resolve(&engine, &request, &packages).unwrap();
    assert_eq!(resolution.engine_package.name, "zzz-cuda");
    let packages = [
        engine_package(
            "llama.cpp",
            "llama.cpp-cuda-b",
            "2026.12.0",
            "cuda",
            "b5140",
        ),
        engine_package(
            "llama.cpp",
            "llama.cpp-cuda-a",
            "2026.12.0",
            "cuda",
            "b5140",
        ),
    ];
    let resolution = resolve(&engine, &request, &packages).unwrap();
    assert_eq!(resolution.engine_package.name, "llama.cpp-cuda-a");
    let packages = [
        engine_package("llama.cpp", "aaa-cuda", "2027.1.0", "cuda", "b5140"),
        engine_package("llama.cpp", "zzz-cuda", "2026.1.0", "cuda", "b5180"),
    ];
    let resolution = resolve(&engine, &request, &packages).unwrap();
    assert_eq!(resolution.engine_package.name, "zzz-cuda");
    assert_eq!(resolution.engine_version, "b5180");
}

#[test]
fn unlisted_variants_follow_preferred_and_sort_lexicographically() {
    let engine = llama_engine("[\"cuda\"]");
    let packages = [
        engine_package("llama.cpp", "llama.cpp-cuda", "2026.12.0", "cuda", "b5000"),
        engine_package("llama.cpp", "llama.cpp-cpu", "2026.12.0", "cpu", "b5200"),
        engine_package("llama.cpp", "llama.cpp-rocm", "2026.12.0", "rocm", "b6000"),
    ];
    let request = build_request("llama.cpp", None, None);
    let resolution = resolve(&engine, &request, &packages).unwrap();
    assert_eq!(resolution.engine_package.name, "llama.cpp-cuda");
    assert_eq!(resolution.engine_version, "b5000");
    let packages = [
        engine_package("llama.cpp", "llama.cpp-rocm", "2026.12.0", "rocm", "b6000"),
        engine_package("llama.cpp", "llama.cpp-cpu", "2026.12.0", "cpu", "b5100"),
    ];
    let resolution = resolve(&engine, &request, &packages).unwrap();
    assert_eq!(resolution.engine_package.name, "llama.cpp-cpu");
    assert_eq!(resolution.engine_version, "b5100");
    let engine = llama_engine("[]");
    let resolution = resolve(&engine, &request, &packages).unwrap();
    assert_eq!(resolution.engine_package.name, "llama.cpp-cpu");
}

#[test]
fn no_satisfying_engine_package_returns_error() {
    let engine = llama_engine("[\"cuda\", \"cpu\"]");
    let packages = llama_packages();
    let request = build_request("llama.cpp", Some(">=b7000, <b8000"), None);
    let error = resolve(&engine, &request, &packages).unwrap_err();
    assert!(
        matches!(&error, ResolveError::NoEnginePackage { .. }),
        "unexpected error: {error}"
    );
    let request = build_request("llama.cpp", None, Some("metal"));
    let error = resolve(&engine, &request, &packages).unwrap_err();
    assert!(
        matches!(&error, ResolveError::NoEnginePackage { .. }),
        "unexpected error: {error}"
    );
    let request = build_request("llama.cpp", None, None);
    let error = resolve(&engine, &request, &[]).unwrap_err();
    assert!(
        matches!(&error, ResolveError::NoEnginePackage { .. }),
        "unexpected error: {error}"
    );
}

#[test]
fn invalid_llama_build_request_constraint_returns_error() {
    let engine = llama_engine("[\"cuda\", \"cpu\"]");
    let packages = llama_packages();
    let invalid = ["^b4500", ">=5000", "b4500", "~b5140", "*", "", ">=b1, >="];
    for bad in invalid {
        let request = build_request("llama.cpp", Some(bad), None);
        let error = resolve(&engine, &request, &packages).unwrap_err();
        assert!(
            matches!(&error, ResolveError::InvalidEngineRequirement { .. }),
            "constraint `{bad}` returned {error}"
        );
    }
}
#[test]
fn invalid_semver_request_constraint_returns_error() {
    let engine = simple_engine("polystrata", "semver", "[\"cpu\"]", "");
    let packages = [engine_package(
        "polystrata",
        "polystrata-native",
        "1.0.0",
        "cpu",
        "0.2.20-poly.14",
    )];
    for bad in ["", "nonsense", ">=0.2.0, <", "^"] {
        let request = build_request("polystrata", Some(bad), None);
        let error = resolve(&engine, &request, &packages).unwrap_err();
        assert!(
            matches!(&error, ResolveError::InvalidEngineRequirement { .. }),
            "constraint `{bad}` returned {error}"
        );
    }
}

#[test]
fn invalid_provided_version_candidates_are_ignored() {
    let engine = llama_engine("[\"cuda\", \"cpu\"]");
    let packages = [
        engine_package("llama.cpp", "llama.cpp-cuda", "2026.12.0", "cuda", "b5000x"),
        engine_package("llama.cpp", "llama.cpp-cpu", "2026.12.0", "cpu", "b5200"),
    ];
    let request = build_request("llama.cpp", None, None);
    let resolution = resolve(&engine, &request, &packages).unwrap();
    assert_eq!(resolution.engine_package.name, "llama.cpp-cpu");
    assert_eq!(resolution.engine_version, "b5200");
    let engine = simple_engine("polystrata", "semver", "[\"cpu\"]", "");
    let packages = [
        engine_package(
            "polystrata",
            "polystrata-native-bad",
            "1.0.0",
            "cpu",
            "not-semver",
        ),
        engine_package(
            "polystrata",
            "polystrata-native",
            "1.0.0",
            "cpu",
            "0.2.20-poly.14",
        ),
    ];
    let request = build_request("polystrata", None, None);
    let resolution = resolve(&engine, &request, &packages).unwrap();
    assert_eq!(resolution.engine_package.name, "polystrata-native");
}

#[test]
fn engine_package_matching_uses_provides_for_requested_engine() {
    let input = r#"schema = 1
kind = "engine"
name = "multi-engine-pkg"
version = "1.0.0"
variant = "cpu"
provides = [{ engine = "other-engine", version = "1.0.0" }, { engine = "llama.cpp", version = "b5300" }]

[source]
kind = "local"
path = "packages/multi.tar.gz"
"#;
    let multi = parse_toml::<PackageManifest>(input).expect("valid multi package fixture");
    let engine = simple_engine("llama.cpp", "llama-build", "[\"cpu\"]", "");
    let packages = [multi];
    let request = build_request("llama.cpp", None, None);
    let resolution = resolve(&engine, &request, &packages).unwrap();
    assert_eq!(resolution.engine_package.name, "multi-engine-pkg");
    assert_eq!(resolution.engine_version, "b5300");
}

#[test]
fn semver_engine_resolution_uses_semver_constraints() {
    let engine = simple_engine("example-engine", "semver", "[\"cpu\"]", "");
    let packages = [
        engine_package(
            "example-engine",
            "example-engine-cpu",
            "1.0.0",
            "cpu",
            "1.2.3",
        ),
        engine_package(
            "example-engine",
            "example-engine-cpu-next",
            "2.0.0",
            "cpu",
            "1.9.0",
        ),
        engine_package("other-engine", "other-engine-cpu", "3.0.0", "cpu", "9.9.9"),
    ];
    let request = build_request("example-engine", Some(">=1.0.0, <2.0.0"), None);
    let resolution = resolve(&engine, &request, &packages).unwrap();
    assert_eq!(resolution.engine_package.name, "example-engine-cpu-next");
    assert_eq!(resolution.engine_version, "1.9.0");
    let request = build_request("example-engine", Some(">=2.0.0"), None);
    let error = resolve(&engine, &request, &packages).unwrap_err();
    assert!(
        matches!(&error, ResolveError::NoEnginePackage { .. }),
        "unexpected error: {error}"
    );
}

fn polystrata_engine_with_driver() -> EngineDefinition {
    simple_engine(
        "polystrata",
        "semver",
        "[\"cpu\"]",
        "[driver]\nname = \"polystrata-go\"\nversion = \">=0.4, <0.6\"\n",
    )
}

fn polystrata_native() -> PackageManifest {
    engine_package(
        "polystrata",
        "polystrata-native",
        "1.0.0",
        "cpu",
        "0.2.20-poly.14",
    )
}

#[test]
fn polystrata_driver_selection_filters_every_requirement() {
    let engine = polystrata_engine_with_driver();
    let mut packages = vec![polystrata_native()];
    packages.push(driver_package(
        "polystrata",
        "polystrata-go",
        "0.3.9",
        "openai-http",
        ">=0.2.20-poly.14, <0.3",
    ));
    packages.push(driver_package(
        "polystrata",
        "polystrata-go",
        "0.4.0",
        "openai-http",
        "<=0.2.0",
    ));
    packages.push(driver_package(
        "polystrata",
        "polystrata-go",
        "0.5.0",
        "openai-http",
        ">=0.2.20-poly.14, <0.3",
    ));
    packages.push(driver_package(
        "polystrata",
        "polystrata-go",
        "0.5.1",
        "cli",
        ">=0.2.20-poly.14, <0.3",
    ));
    packages.push(driver_package(
        "polystrata",
        "polystrata-go",
        "0.6.0",
        "openai-http",
        ">=0.2.20-poly.14, <0.3",
    ));
    packages.push(driver_package(
        "polystrata",
        "polystrata-go",
        "0.5.3",
        "openai-http",
        "not-a-requirement",
    ));
    packages.push(driver_package(
        "polystrata",
        "other-driver",
        "0.5.4",
        "openai-http",
        ">=0.2.20-poly.14, <0.3",
    ));
    let request = build_request("polystrata", None, None);
    let resolution = resolve(&engine, &request, &packages).unwrap();
    assert_eq!(resolution.engine_package.name, "polystrata-native");
    assert_eq!(resolution.engine_version, "0.2.20-poly.14");
    let driver = resolution.driver_package.expect("driver must be selected");
    assert_eq!(driver.name, "polystrata-go");
    assert_eq!(driver.version.to_string(), "0.5.0");
}

#[test]
fn driver_selection_prefers_highest_package_version() {
    let engine = polystrata_engine_with_driver();
    let mut packages = vec![polystrata_native()];
    for version in ["0.5.2", "0.5.9", "0.5.5"] {
        packages.push(driver_package(
            "polystrata",
            "polystrata-go",
            version,
            "openai-http",
            ">=0.2.20-poly.14, <0.3",
        ));
    }
    let request = build_request("polystrata", None, None);
    let resolution = resolve(&engine, &request, &packages).unwrap();
    let driver = resolution.driver_package.expect("driver must be selected");
    assert_eq!(driver.version.to_string(), "0.5.9");
}

#[test]
fn driver_requirement_without_version_accepts_any_semver() {
    let engine = simple_engine(
        "polystrata",
        "semver",
        "[\"cpu\"]",
        "[driver]\nname = \"polystrata-go\"\n",
    );
    let packages = [
        polystrata_native(),
        driver_package(
            "polystrata",
            "polystrata-go",
            "0.9.0",
            "openai-http",
            ">=0.2.20-poly.14, <0.3",
        ),
        driver_package(
            "polystrata",
            "polystrata-go",
            "1.2.3",
            "openai-http",
            ">=0.2.20-poly.14, <0.3",
        ),
    ];
    let request = build_request("polystrata", None, None);
    let resolution = resolve(&engine, &request, &packages).unwrap();
    let driver = resolution.driver_package.expect("driver must be selected");
    assert_eq!(driver.version.to_string(), "1.2.3");
}

#[test]
fn no_compatible_driver_returns_error() {
    let engine = polystrata_engine_with_driver();
    let mut packages = vec![polystrata_native()];
    packages.push(driver_package(
        "polystrata",
        "polystrata-go",
        "0.5.0",
        "cli",
        ">=0.2.20-poly.14, <0.3",
    ));
    packages.push(driver_package(
        "polystrata",
        "polystrata-go",
        "0.6.0",
        "openai-http",
        ">=0.2.20-poly.14, <0.3",
    ));
    packages.push(driver_package(
        "polystrata",
        "polystrata-go",
        "0.5.1",
        "openai-http",
        ">=0.3.0, <0.4",
    ));
    let request = build_request("polystrata", None, None);
    let error = resolve(&engine, &request, &packages).unwrap_err();
    assert!(
        matches!(&error, ResolveError::NoDriverPackage { .. }),
        "unexpected error: {error}"
    );
    let packages = [polystrata_native()];
    let error = resolve(&engine, &request, &packages).unwrap_err();
    assert!(
        matches!(&error, ResolveError::NoDriverPackage { .. }),
        "unexpected error: {error}"
    );
}

#[test]
fn engine_without_driver_requirement_selects_none() {
    let engine = llama_engine("[\"cuda\", \"cpu\"]");
    let packages = [
        engine_package("llama.cpp", "llama.cpp-cuda", "2026.12.0", "cuda", "b5140"),
        driver_package(
            "llama.cpp",
            "polystrata-go",
            "0.5.0",
            "openai-http",
            ">=b5000, <b6000",
        ),
    ];
    let request = build_request("llama.cpp", None, None);
    let resolution = resolve(&engine, &request, &packages).unwrap();
    assert_eq!(resolution.driver_package, None);
}

#[test]
fn driver_wraps_use_engine_version_scheme() {
    let engine = simple_engine(
        "llama.cpp",
        "llama-build",
        "[\"cuda\", \"cpu\"]",
        "[driver]\nname = \"llama-driver\"\nversion = \">=0.1.0\"\n",
    );
    let packages = [
        engine_package("llama.cpp", "llama.cpp-cuda", "2026.12.0", "cuda", "b5140"),
        driver_package(
            "llama.cpp",
            "llama-driver",
            "0.2.0",
            "openai-http",
            ">=b5000, <b6000",
        ),
        driver_package(
            "llama.cpp",
            "llama-driver",
            "0.9.0",
            "openai-http",
            ">=b6000, <b7000",
        ),
    ];
    let request = build_request("llama.cpp", None, None);
    let resolution = resolve(&engine, &request, &packages).unwrap();
    let driver = resolution.driver_package.expect("driver must be selected");
    assert_eq!(driver.version.to_string(), "0.2.0");
}

#[test]
fn engine_name_mismatch_returns_error() {
    let engine = llama_engine("[]");
    let request = build_request("other-engine", None, None);
    let error = resolve(&engine, &request, &[]).unwrap_err();
    match error {
        ResolveError::EngineNameMismatch { requested, defined } => {
            assert_eq!(requested, "other-engine");
            assert_eq!(defined, "llama.cpp");
        }
        other => panic!("unexpected error: {other}"),
    }
}

#[test]
fn request_converts_from_engine_ref() {
    let engine_ref = EngineRef {
        name: "llama.cpp".to_string(),
        version: Some(">=b4500, <b6000".to_string()),
        variant: Some("cpu".to_string()),
        config: BTreeMap::new(),
    };
    let request = ResolveRequest::from(&engine_ref);
    assert_eq!(request.engine, "llama.cpp");
    assert_eq!(request.version.as_deref(), Some(">=b4500, <b6000"));
    assert_eq!(request.variant.as_deref(), Some("cpu"));
    let request = ResolveRequest::new("llama.cpp");
    assert_eq!(request.engine, "llama.cpp");
    assert_eq!(request.version, None);
    assert_eq!(request.variant, None);
    let engine = llama_engine("[\"cuda\", \"cpu\"]");
    let packages = llama_packages();
    let request = ResolveRequest::from(&engine_ref);
    let resolution = resolve(&engine, &request, &packages).unwrap();
    assert_eq!(resolution.engine_package.name, "llama.cpp-cpu");
    assert_eq!(resolution.engine_version, "b5200");
}
