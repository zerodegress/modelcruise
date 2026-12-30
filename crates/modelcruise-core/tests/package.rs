use modelcruise_core::config::ConfigError;
use modelcruise_core::config::ValidationIssue;
use modelcruise_core::config::parse_toml;
use modelcruise_core::engine::ConfigTemplate;
use modelcruise_core::engine::DriverLifecycle;
use modelcruise_core::engine::Protocol;
use modelcruise_core::package::PackageKind;
use modelcruise_core::package::PackageManifest;
use modelcruise_core::package::PackageSourceKind;

const VALID_ENGINE_PACKAGE: &str = r#"
schema = 1
kind = "engine"
name = "llama.cpp-cuda"
version = "2026.12.0"
entrypoint = "llama-server"
variant = "cuda"
provides = [{ engine = "llama.cpp", version = "b5140" }]

[requires]
platform = ["linux-x86_64"]
runtime = ["cuda>=13"]

[source]
kind = "github-release"
repo = "example/llama.cpp"
tag = "b5140"
asset = "llama-b5140-bin-ubuntu-cuda-x64.zip"
sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
"#;

const VALID_DRIVER_PACKAGE: &str = r#"
schema = 1
kind = "driver"
name = "polystrata-go"
version = "0.5.0"
entrypoint = "polystrata-go"
protocol = "openai-http"
wraps = [{ engine = "polystrata", version = ">=0.2.20-poly.14, <0.3" }]

[source]
kind = "forgejo-release"
server = "https://git.example.com"
repo = "example/polystrata-go"
tag = "v0.5.0"
asset = "polystrata-go-linux-x86_64.tar.gz"
sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
"#;

const READY_PATH_MESSAGE: &str = "must be an absolute HTTP path starting with a single `/` without backslashes or control characters";
const FORGEJO_SERVER_MESSAGE: &str =
    "must be an absolute https:// URL without credentials, query, or fragment";
const RELEASE_PATH_MESSAGE: &str = "must be a non-empty path segment list without `.`, `..`, `?`, `#`, backslashes, or control characters";
const REPO_MESSAGE: &str = "must have the form owner/name";

fn engine_package(fields: &str) -> Result<PackageManifest, ConfigError> {
    let input = format!(
        "schema = 1\nkind = \"engine\"\nname = \"example-engine-cpu\"\nversion = \"1.0.0\"\nvariant = \"cpu\"\nprovides = [{{ engine = \"example-engine\", version = \"1.0.0\" }}]\n{fields}\n[source]\nkind = \"local\"\npath = \"packages/example-engine-cpu-1.0.0.tar.gz\"\n"
    );
    parse_toml(&input)
}

fn driver_package(fields: &str) -> Result<PackageManifest, ConfigError> {
    let input = format!(
        "schema = 1\nkind = \"driver\"\nname = \"example-driver\"\nversion = \"0.5.0\"\nprotocol = \"openai-http\"\nwraps = [{{ engine = \"example-engine\", version = \">=1.0.0, <2.0.0\" }}]\n{fields}\n[source]\nkind = \"local\"\npath = \"packages/example-driver-0.5.0.tar.gz\"\n"
    );
    parse_toml(&input)
}

fn engine_with_provides(provides: &str) -> Result<PackageManifest, ConfigError> {
    let input = format!(
        "schema = 1\nkind = \"engine\"\nname = \"example-engine-cpu\"\nversion = \"1.0.0\"\nvariant = \"cpu\"\nprovides = {provides}\n\n[source]\nkind = \"local\"\npath = \"packages/example.tar.gz\"\n"
    );
    parse_toml(&input)
}

fn driver_with_wraps(wraps: &str) -> Result<PackageManifest, ConfigError> {
    let input = format!(
        "schema = 1\nkind = \"driver\"\nname = \"example-driver\"\nversion = \"0.5.0\"\nprotocol = \"openai-http\"\nwraps = {wraps}\n\n[source]\nkind = \"local\"\npath = \"packages/example.tar.gz\"\n"
    );
    parse_toml(&input)
}

fn engine_package_with_source(source_body: &str) -> Result<PackageManifest, ConfigError> {
    let input = format!(
        "schema = 1\nkind = \"engine\"\nname = \"example-engine-cpu\"\nversion = \"1.0.0\"\nvariant = \"cpu\"\nprovides = [{{ engine = \"example-engine\", version = \"1.0.0\" }}]\n\n[source]\n{source_body}\n"
    );
    parse_toml(&input)
}

fn forgejo_package_with_server(server_literal: &str) -> Result<PackageManifest, ConfigError> {
    let sha = "0".repeat(64);
    let body = format!(
        "kind = \"forgejo-release\"\nserver = {server_literal}\nrepo = \"example/repo\"\ntag = \"v1.0.0\"\nasset = \"asset.tar.gz\"\nsha256 = \"{sha}\"\n"
    );
    engine_package_with_source(&body)
}

fn release_package_with_fields(
    forgejo: bool,
    tag_literal: &str,
    asset_literal: &str,
) -> Result<PackageManifest, ConfigError> {
    let sha = "0".repeat(64);
    let body = if forgejo {
        format!(
            "kind = \"forgejo-release\"\nserver = \"https://git.example.com\"\nrepo = \"example/repo\"\ntag = {tag_literal}\nasset = {asset_literal}\nsha256 = \"{sha}\"\n"
        )
    } else {
        format!(
            "kind = \"github-release\"\nrepo = \"example/repo\"\ntag = {tag_literal}\nasset = {asset_literal}\nsha256 = \"{sha}\"\n"
        )
    };
    engine_package_with_source(&body)
}

fn expect_issues(result: Result<PackageManifest, ConfigError>) -> Vec<ValidationIssue> {
    match result {
        Err(ConfigError::Validation(issues)) => issues,
        other => panic!("expected validation error, got {other:?}"),
    }
}

fn expect_parse_error(result: Result<PackageManifest, ConfigError>) -> String {
    match result {
        Err(ConfigError::Parse(error)) => error.to_string(),
        other => panic!("expected parse error, got {other:?}"),
    }
}

fn assert_issue(issues: &[ValidationIssue], path: &str, needle: &str) {
    let matches = |issue: &ValidationIssue| issue.path == path && issue.message.contains(needle);
    let found = issues.iter().any(matches);
    assert!(
        found,
        "missing issue at `{path}` containing `{needle}`: {issues:?}"
    );
}
fn assert_exact_issue(issues: &[ValidationIssue], path: &str, message: &str) {
    assert_eq!(issues.len(), 1, "issues: {issues:?}");
    assert_eq!(issues[0].path, path);
    assert_eq!(issues[0].message, message);
}
#[test]
fn valid_engine_package_fixture_parses() {
    let package = parse_toml::<PackageManifest>(VALID_ENGINE_PACKAGE).unwrap();
    assert_eq!(package.schema, 1);
    assert_eq!(package.kind, PackageKind::Engine);
    assert_eq!(package.name, "llama.cpp-cuda");
    assert_eq!(package.version.to_string(), "2026.12.0");
    assert_eq!(package.entrypoint.as_deref(), Some("llama-server"));
    assert_eq!(package.variant.as_deref(), Some("cuda"));
    assert_eq!(package.provides.len(), 1);
    assert_eq!(package.provides[0].engine, "llama.cpp");
    assert_eq!(package.provides[0].version, "b5140");
    assert_eq!(package.protocol, None);
    assert!(package.wraps.is_empty());
    assert_eq!(package.requires.platform.len(), 1);
    assert_eq!(package.requires.platform[0], "linux-x86_64");
    assert_eq!(package.requires.runtime.len(), 1);
    assert_eq!(package.requires.runtime[0], "cuda>=13");
    assert_eq!(package.source.kind, PackageSourceKind::GithubRelease);
    assert_eq!(package.source.repo.as_deref(), Some("example/llama.cpp"));
    assert_eq!(package.source.tag.as_deref(), Some("b5140"));
    assert_eq!(
        package.source.asset.as_deref(),
        Some("llama-b5140-bin-ubuntu-cuda-x64.zip")
    );
    assert_eq!(
        package.source.sha256.as_deref(),
        Some("0000000000000000000000000000000000000000000000000000000000000000")
    );
    assert_eq!(package.source.server, None);
    assert_eq!(package.source.url, None);
    assert_eq!(package.source.path, None);
    assert!(package.args.is_empty());
    assert_eq!(package.lifecycle, DriverLifecycle::default());
    assert_eq!(package.template, None);
}

#[test]
fn valid_driver_package_fixture_parses() {
    let package = parse_toml::<PackageManifest>(VALID_DRIVER_PACKAGE).unwrap();
    assert_eq!(package.kind, PackageKind::Driver);
    assert_eq!(package.name, "polystrata-go");
    assert_eq!(package.version.to_string(), "0.5.0");
    assert_eq!(package.entrypoint.as_deref(), Some("polystrata-go"));
    assert_eq!(package.protocol, Some(Protocol::OpenaiHttp));
    assert_eq!(package.variant, None);
    assert!(package.provides.is_empty());
    assert_eq!(package.wraps.len(), 1);
    assert_eq!(package.wraps[0].engine, "polystrata");
    assert_eq!(package.wraps[0].version, ">=0.2.20-poly.14, <0.3");
    assert!(package.requires.platform.is_empty());
    assert!(package.requires.runtime.is_empty());
    assert_eq!(package.source.kind, PackageSourceKind::ForgejoRelease);
    assert_eq!(
        package.source.server.as_deref(),
        Some("https://git.example.com")
    );
    assert_eq!(
        package.source.repo.as_deref(),
        Some("example/polystrata-go")
    );
    assert_eq!(package.source.tag.as_deref(), Some("v0.5.0"));
    assert_eq!(
        package.source.asset.as_deref(),
        Some("polystrata-go-linux-x86_64.tar.gz")
    );
    assert!(package.source.sha256.is_some());
    assert_eq!(package.source.url, None);
    assert_eq!(package.source.path, None);
    assert!(package.args.is_empty());
    assert_eq!(package.lifecycle, DriverLifecycle::default());
    assert_eq!(package.template, None);
}

#[test]
fn package_schema_must_be_one() {
    let input = "schema = 2\nkind = \"engine\"\nname = \"example-engine-cpu\"\nversion = \"1.0.0\"\nvariant = \"cpu\"\nprovides = [{ engine = \"example-engine\", version = \"1.0.0\" }]\n\n[source]\nkind = \"local\"\npath = \"packages/example.tar.gz\"\n";
    let issues = expect_issues(parse_toml::<PackageManifest>(input));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "schema", "must be 1");
}

#[test]
fn package_version_is_parsed_as_semver() {
    for version in ["not-semver", "1.2", "v1.2.3"] {
        let input = format!(
            "schema = 1\nkind = \"driver\"\nname = \"example-driver\"\nversion = \"{version}\"\nprotocol = \"cli\"\nwraps = [{{ engine = \"example-engine\", version = \">=1.0.0\" }}]\n\n[source]\nkind = \"local\"\npath = \"packages/example.tar.gz\"\n"
        );
        let message = expect_parse_error(parse_toml::<PackageManifest>(&input));
        assert!(!message.is_empty());
    }
    let input = "schema = 1\nkind = \"driver\"\nname = \"example-driver\"\nversion = \"0.5.0-rc.1\"\nprotocol = \"cli\"\nwraps = [{ engine = \"example-engine\", version = \">=1.0.0\" }]\n\n[source]\nkind = \"local\"\npath = \"packages/example.tar.gz\"\n";
    let package = parse_toml::<PackageManifest>(input).unwrap();
    assert_eq!(package.version.to_string(), "0.5.0-rc.1");
}

#[test]
fn package_name_entrypoint_and_variant_validated() {
    let issues = expect_issues(engine_package("entrypoint = \"  \""));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "entrypoint", "blank");
    let input = "schema = 1\nkind = \"engine\"\nname = \"Bad!\"\nversion = \"1.0.0\"\nvariant = \"Bad!\"\nprovides = [{ engine = \"example-engine\", version = \"1.0.0\" }]\n\n[source]\nkind = \"local\"\npath = \"packages/example.tar.gz\"\n";
    let issues = expect_issues(parse_toml::<PackageManifest>(input));
    assert_eq!(issues.len(), 2);
    assert_issue(&issues, "name", "identifier");
    assert_issue(&issues, "variant", "identifier");
}

#[test]
fn engine_package_kind_rules() {
    let input = "schema = 1\nkind = \"engine\"\nname = \"example-engine-cpu\"\nversion = \"1.0.0\"\nprovides = []\nprotocol = \"cli\"\n\n[source]\nkind = \"local\"\npath = \"packages/example.tar.gz\"\n";
    let issues = expect_issues(parse_toml::<PackageManifest>(input));
    assert_eq!(issues.len(), 3);
    assert_issue(&issues, "variant", "required");
    assert_issue(&issues, "provides", "must not be empty");
    assert_issue(&issues, "protocol", "not allowed");
    let fields = "wraps = [{ engine = \"example-engine\", version = \">=1.0.0\" }]";
    let issues = expect_issues(engine_package(fields));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "wraps", "must be empty");
}

#[test]
fn driver_package_kind_rules() {
    let input = "schema = 1\nkind = \"driver\"\nname = \"example-driver\"\nversion = \"0.5.0\"\nwraps = [{ engine = \"example-engine\", version = \">=1.0.0\" }]\n\n[source]\nkind = \"local\"\npath = \"packages/example.tar.gz\"\n";
    let issues = expect_issues(parse_toml::<PackageManifest>(input));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "protocol", "required");
    let input = "schema = 1\nkind = \"driver\"\nname = \"example-driver\"\nversion = \"0.5.0\"\nprotocol = \"cli\"\n\n[source]\nkind = \"local\"\npath = \"packages/example.tar.gz\"\n";
    let issues = expect_issues(parse_toml::<PackageManifest>(input));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "wraps", "must not be empty");
    let fields =
        "variant = \"cpu\"\nprovides = [{ engine = \"example-engine\", version = \"1.0.0\" }]";
    let issues = expect_issues(driver_package(fields));
    assert_eq!(issues.len(), 2);
    assert_issue(&issues, "variant", "not allowed");
    assert_issue(&issues, "provides", "must be empty");
}
#[test]
fn provide_entries_are_validated() {
    let provides = "[{ engine = \"Bad!\", version = \"1.0.0\" }]";
    let issues = expect_issues(engine_with_provides(provides));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "provides[0].engine", "identifier");
    let provides = "[{ engine = \"example-engine\", version = \"  \" }]";
    let issues = expect_issues(engine_with_provides(provides));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "provides[0].version", "blank");
    let provides = "[{ engine = \"example-engine\", version = \"1.0.0\" }, { engine = \"example-engine\", version = \"2.0.0\" }]";
    let issues = expect_issues(engine_with_provides(provides));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "provides[1].engine", "duplicate");
    let message = expect_parse_error(engine_with_provides(
        "[{ engine = \"example-engine\", version = \"1.0.0\", extra = 1 }]",
    ));
    assert!(message.contains("extra"), "unexpected message: {message}");
    let provides = "[{ engine = \"example-engine\", version = \"1.0.0\" }, { engine = \"other-engine\", version = \"2.0.0\" }]";
    let package = engine_with_provides(provides).unwrap();
    assert_eq!(package.provides.len(), 2);
}

#[test]
fn wrap_entries_are_validated() {
    let wraps = "[{ engine = \"Bad!\", version = \">=1.0.0\" }]";
    let issues = expect_issues(driver_with_wraps(wraps));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "wraps[0].engine", "identifier");
    let wraps = "[{ engine = \"example-engine\", version = \"  \" }]";
    let issues = expect_issues(driver_with_wraps(wraps));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "wraps[0].version", "blank");
    let wraps = "[{ engine = \"example-engine\", version = \">=1.0.0\" }, { engine = \"example-engine\", version = \">=2.0.0\" }]";
    let issues = expect_issues(driver_with_wraps(wraps));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "wraps[1].engine", "duplicate");
    let message = expect_parse_error(driver_with_wraps(
        "[{ engine = \"example-engine\", version = \">=1.0.0\", extra = 1 }]",
    ));
    assert!(message.contains("extra"), "unexpected message: {message}");
}

#[test]
fn requires_entries_must_not_be_blank() {
    let fields = "\n[requires]\nplatform = [\"\"]\nruntime = [\"  \"]\n";
    let issues = expect_issues(engine_package(fields));
    assert_eq!(issues.len(), 2);
    assert_issue(&issues, "requires.platform[0]", "blank");
    assert_issue(&issues, "requires.runtime[0]", "blank");
    let fields = "\n[requires]\nplatform = [\"linux-x86_64\"]\nruntime = [\"cuda>=13\"]\n";
    let package = engine_package(fields).unwrap();
    assert_eq!(package.requires.platform[0], "linux-x86_64");
    let message = expect_parse_error(engine_package("\n[requires]\nbogus = true\n"));
    assert!(message.contains("bogus"), "unexpected message: {message}");
    let package = engine_package("").unwrap();
    assert!(package.requires.platform.is_empty());
    assert!(package.requires.runtime.is_empty());
}

#[test]
fn package_rejects_unknown_top_level_field() {
    let message = expect_parse_error(engine_package("bogus = 1"));
    assert!(message.contains("bogus"), "unexpected message: {message}");
}

#[test]
fn package_rejects_unknown_kind() {
    let input = "schema = 1\nkind = \"plugin\"\nname = \"example\"\nversion = \"1.0.0\"\n\n[source]\nkind = \"local\"\npath = \"packages/example.tar.gz\"\n";
    let message = expect_parse_error(parse_toml::<PackageManifest>(input));
    assert!(message.contains("plugin"), "unexpected message: {message}");
}
fn github_release_body() -> String {
    let sha = "0".repeat(64);
    format!(
        "kind = \"github-release\"\nrepo = \"example/repo\"\ntag = \"v1.0.0\"\nasset = \"asset.tar.gz\"\nsha256 = \"{sha}\"\n"
    )
}

#[test]
fn package_source_github_release_rules() {
    let body = github_release_body();
    let package = engine_package_with_source(&body).unwrap();
    assert_eq!(package.source.kind, PackageSourceKind::GithubRelease);
    assert_eq!(package.source.repo.as_deref(), Some("example/repo"));
    assert_eq!(package.source.tag.as_deref(), Some("v1.0.0"));
    assert_eq!(package.source.server, None);
    assert_eq!(package.source.url, None);
    assert_eq!(package.source.path, None);
    let issues = expect_issues(engine_package_with_source("kind = \"github-release\"\n"));
    assert_eq!(issues.len(), 4);
    for field in ["repo", "tag", "asset", "sha256"] {
        let path = format!("source.{field}");
        assert_issue(&issues, &path, "required");
    }
    let body = "kind = \"github-release\"\nrepo = \"example/repo\"\ntag = \"  \"\nasset = \"\"\nsha256 = \"abc\"\n";
    let issues = expect_issues(engine_package_with_source(body));
    assert_eq!(issues.len(), 3);
    assert_issue(&issues, "source.tag", "blank");
    assert_issue(&issues, "source.asset", "blank");
    assert_issue(&issues, "source.sha256", "64 hexadecimal");
}

#[test]
fn package_source_repo_must_be_owner_and_name() {
    let sha = "0".repeat(64);
    for repo in [
        "owner",
        "owner/",
        "/name",
        "a/b/c",
        " / ",
        "./name",
        "../name",
        "owner/.",
        "owner/..",
        "owner/name with space",
        "owner/na?me",
        "owner/na#me",
        "owner/na@me",
        r"owner/na\me",
    ] {
        let body = format!(
            "kind = \"github-release\"\nrepo = '{repo}'\ntag = \"v1.0.0\"\nasset = \"asset.tar.gz\"\nsha256 = \"{sha}\"\n"
        );
        let issues = expect_issues(engine_package_with_source(&body));
        assert_exact_issue(&issues, "source.repo", REPO_MESSAGE);
    }
    for repo in ["\"owner/na\\u0001me\"", "\"owner/na\\tme\""] {
        let body = format!(
            "kind = \"github-release\"\nrepo = {repo}\ntag = \"v1.0.0\"\nasset = \"asset.tar.gz\"\nsha256 = \"{sha}\"\n"
        );
        let issues = expect_issues(engine_package_with_source(&body));
        assert_exact_issue(&issues, "source.repo", REPO_MESSAGE);
    }
}

#[test]
fn package_source_forgejo_release_server_must_be_https_without_credentials_or_query() {
    for server in [
        "https://git.example.com",
        "https://git.example.com/base",
        "https://git.example.com:8443/base",
    ] {
        let literal = format!("'{server}'");
        let package = forgejo_package_with_server(&literal).unwrap();
        assert_eq!(package.source.server.as_deref(), Some(server));
    }
    for server in [
        "http://example.com",
        "file:///tmp/x",
        "https://user:example@example.com",
        "https://example.com/path?x=1#y",
    ] {
        let literal = format!("'{server}'");
        let issues = expect_issues(forgejo_package_with_server(&literal));
        assert_exact_issue(&issues, "source.server", FORGEJO_SERVER_MESSAGE);
    }
    for server_literal in [
        "'https://'",
        "'https:///path'",
        "'https://example.com:'",
        "'https://:8443'",
        "'https://example.com/path with space'",
        r"'https://example.com/a\b'",
        "'https://example.com/path?x=1'",
        "'https://example.com/path#fragment'",
        "\"https://example.com/a\\u0001b\"",
    ] {
        let issues = expect_issues(forgejo_package_with_server(server_literal));
        assert_exact_issue(&issues, "source.server", FORGEJO_SERVER_MESSAGE);
    }
}

#[test]
fn release_tag_and_asset_must_be_safe_segment_lists() {
    let invalid = ["../x", "a?b", "a#b", "a\\b", ".", "..", "a//b"];
    for forgejo in [false, true] {
        for field in ["tag", "asset"] {
            for value in invalid {
                let literal = format!("'{value}'");
                let tag = if field == "tag" {
                    literal.as_str()
                } else {
                    "'v1.0.0'"
                };
                let asset = if field == "asset" {
                    literal.as_str()
                } else {
                    "'asset.tar.gz'"
                };
                let issues = expect_issues(release_package_with_fields(forgejo, tag, asset));
                let path = format!("source.{field}");
                assert_exact_issue(&issues, &path, RELEASE_PATH_MESSAGE);
            }
            for value in ["release/v1.0", "v1.0.0", "asset.tar.gz"] {
                let literal = format!("'{value}'");
                let tag = if field == "tag" {
                    literal.as_str()
                } else {
                    "'v1.0.0'"
                };
                let asset = if field == "asset" {
                    literal.as_str()
                } else {
                    "'asset.tar.gz'"
                };
                let package = release_package_with_fields(forgejo, tag, asset).unwrap();
                let actual = if field == "tag" {
                    package.source.tag.as_deref()
                } else {
                    package.source.asset.as_deref()
                };
                assert_eq!(actual, Some(value), "forgejo={forgejo} field={field}");
            }
        }
    }
    for forgejo in [false, true] {
        for field in ["tag", "asset"] {
            let control_literal = "\"a\\u0001b\"";
            let tag = if field == "tag" {
                control_literal
            } else {
                "'v1.0.0'"
            };
            let asset = if field == "asset" {
                control_literal
            } else {
                "'asset.tar.gz'"
            };
            let issues = expect_issues(release_package_with_fields(forgejo, tag, asset));
            let path = format!("source.{field}");
            assert_exact_issue(&issues, &path, RELEASE_PATH_MESSAGE);
        }
    }
}

#[test]
fn package_source_github_release_rejects_disallowed_fields() {
    let sha = "0".repeat(64);
    let body = format!(
        "kind = \"github-release\"\nrepo = \"example/repo\"\ntag = \"v1.0.0\"\nasset = \"asset.tar.gz\"\nsha256 = \"{sha}\"\nserver = \"https://git.example.com\"\nurl = \"https://example.com/asset.tar.gz\"\npath = \"packages/asset.tar.gz\"\n"
    );
    let issues = expect_issues(engine_package_with_source(&body));
    assert_eq!(issues.len(), 3);
    assert_issue(&issues, "source.server", "not allowed");
    assert_issue(&issues, "source.url", "not allowed");
    assert_issue(&issues, "source.path", "not allowed");
}

#[test]
fn package_source_forgejo_release_rules() {
    let sha = "0".repeat(64);
    let body = format!(
        "kind = \"forgejo-release\"\nserver = \"https://git.example.com\"\nrepo = \"example/repo\"\ntag = \"v1.0.0\"\nasset = \"asset.tar.gz\"\nsha256 = \"{sha}\"\n"
    );
    let package = engine_package_with_source(&body).unwrap();
    assert_eq!(package.source.kind, PackageSourceKind::ForgejoRelease);
    assert_eq!(
        package.source.server.as_deref(),
        Some("https://git.example.com")
    );
    let issues = expect_issues(engine_package_with_source("kind = \"forgejo-release\"\n"));
    assert_eq!(issues.len(), 5);
    for field in ["server", "repo", "tag", "asset", "sha256"] {
        let path = format!("source.{field}");
        assert_issue(&issues, &path, "required");
    }
    let body = "kind = \"forgejo-release\"\nserver = \" \"\nrepo = \"bad\"\ntag = \" \"\nasset = \"\"\nsha256 = \"abc\"\nurl = \"https://example.com/asset.tar.gz\"\npath = \"packages/asset.tar.gz\"\n";
    let issues = expect_issues(engine_package_with_source(body));
    assert_issue(&issues, "source.server", "blank");
    assert_issue(&issues, "source.repo", "owner/name");
    assert_issue(&issues, "source.tag", "blank");
    assert_issue(&issues, "source.asset", "blank");
    assert_issue(&issues, "source.sha256", "64 hexadecimal");
    assert_issue(&issues, "source.url", "not allowed");
    assert_issue(&issues, "source.path", "not allowed");
}
#[test]
fn package_source_https_rules() {
    let sha = "0".repeat(64);
    let body = format!(
        "kind = \"https\"\nurl = \"https://example.com/asset.tar.gz\"\nsha256 = \"{sha}\"\n"
    );
    let package = engine_package_with_source(&body).unwrap();
    assert_eq!(package.source.kind, PackageSourceKind::Https);
    assert_eq!(
        package.source.url.as_deref(),
        Some("https://example.com/asset.tar.gz")
    );
    let issues = expect_issues(engine_package_with_source("kind = \"https\"\n"));
    assert_eq!(issues.len(), 2);
    assert_issue(&issues, "source.url", "required");
    assert_issue(&issues, "source.sha256", "required");
    for url in [
        "http://example.com/asset.tar.gz",
        "example.com/asset.tar.gz",
    ] {
        let body = format!("kind = \"https\"\nurl = \"{url}\"\nsha256 = \"{sha}\"\n");
        let issues = expect_issues(engine_package_with_source(&body));
        assert_eq!(issues.len(), 1);
        assert_issue(&issues, "source.url", "https://");
    }
    let body = format!("kind = \"https\"\nurl = \"   \"\nsha256 = \"{sha}\"\n");
    let issues = expect_issues(engine_package_with_source(&body));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "source.url", "blank");
    let body = "kind = \"https\"\nurl = \"https://example.com/asset.tar.gz\"\nsha256 = \"abc\"\nrepo = \"example/repo\"\ntag = \"v1.0.0\"\nasset = \"asset.tar.gz\"\nserver = \"https://git.example.com\"\npath = \"packages/asset.tar.gz\"\n";
    let issues = expect_issues(engine_package_with_source(body));
    assert_eq!(issues.len(), 6);
    assert_issue(&issues, "source.sha256", "64 hexadecimal");
    for field in ["repo", "tag", "asset", "server", "path"] {
        let path = format!("source.{field}");
        assert_issue(&issues, &path, "not allowed");
    }
}

#[test]
fn package_source_local_rules() {
    let body = "kind = \"local\"\npath = \"packages/example.tar.gz\"\n";
    let package = engine_package_with_source(body).unwrap();
    assert_eq!(package.source.kind, PackageSourceKind::Local);
    assert_eq!(
        package.source.path.as_deref(),
        Some("packages/example.tar.gz")
    );
    assert_eq!(package.source.sha256, None);
    let mixed = "aB".repeat(32);
    let body =
        format!("kind = \"local\"\npath = \"packages/example.tar.gz\"\nsha256 = \"{mixed}\"\n");
    let package = engine_package_with_source(&body).unwrap();
    assert_eq!(package.source.sha256.as_deref(), Some(mixed.as_str()));
    let issues = expect_issues(engine_package_with_source("kind = \"local\"\n"));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "source.path", "required");
    let issues = expect_issues(engine_package_with_source(
        "kind = \"local\"\npath = \"  \"\n",
    ));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "source.path", "blank");
    let body = "kind = \"local\"\npath = \"packages/example.tar.gz\"\nsha256 = \"abc\"\nrepo = \"example/repo\"\ntag = \"v1.0.0\"\nasset = \"asset.tar.gz\"\nserver = \"https://git.example.com\"\nurl = \"https://example.com/asset.tar.gz\"\n";
    let issues = expect_issues(engine_package_with_source(body));
    assert_eq!(issues.len(), 6);
    assert_issue(&issues, "source.sha256", "64 hexadecimal");
    for field in ["repo", "tag", "asset", "server", "url"] {
        let path = format!("source.{field}");
        assert_issue(&issues, &path, "not allowed");
    }
}

#[test]
fn package_source_rejects_unknown_fields_for_every_kind() {
    let sha = "0".repeat(64);
    let github = format!(
        "kind = \"github-release\"\nrepo = \"example/repo\"\ntag = \"v1.0.0\"\nasset = \"asset.tar.gz\"\nsha256 = \"{sha}\"\nbogus = 1\n"
    );
    let forgejo = format!(
        "kind = \"forgejo-release\"\nserver = \"https://git.example.com\"\nrepo = \"example/repo\"\ntag = \"v1.0.0\"\nasset = \"asset.tar.gz\"\nsha256 = \"{sha}\"\nbogus = 1\n"
    );
    let https = format!(
        "kind = \"https\"\nurl = \"https://example.com/asset.tar.gz\"\nsha256 = \"{sha}\"\nbogus = 1\n"
    );
    let local = "kind = \"local\"\npath = \"packages/example.tar.gz\"\nbogus = 1\n".to_string();
    for case in [github, forgejo, https, local] {
        let message = expect_parse_error(engine_package_with_source(&case));
        assert!(message.contains("bogus"), "unexpected message: {message}");
    }
}

#[test]
fn package_source_rejects_unknown_kind() {
    let body = "kind = \"sftp\"\npath = \"packages/example.tar.gz\"\n";
    let message = expect_parse_error(engine_package_with_source(body));
    assert!(message.contains("sftp"), "unexpected message: {message}");
}

#[test]
fn driver_package_accepts_args_lifecycle_and_template() {
    let fields = "args = [\"--config\", \"{engine.config}\"]\n\n[lifecycle]\nready_path = \"/health\"\nready_timeout_secs = 30\nshutdown_grace_secs = 5\n\n[template]\nfile = \"templates/driver.j2\"\ntarget = \"driver.toml\"\n";
    let package = driver_package(fields).unwrap();
    assert_eq!(package.args.len(), 2);
    assert_eq!(package.args[0], "--config");
    assert_eq!(package.args[1], "{engine.config}");
    assert_eq!(package.lifecycle.ready_path.as_deref(), Some("/health"));
    assert_eq!(package.lifecycle.ready_timeout_secs, Some(30));
    assert_eq!(package.lifecycle.shutdown_grace_secs, Some(5));
    assert_eq!(
        package.template,
        Some(ConfigTemplate {
            file: "templates/driver.j2".to_string(),
            target: "driver.toml".to_string(),
        })
    );
}

#[test]
fn driver_args_must_not_be_blank() {
    let issues = expect_issues(driver_package("args = [\"--ok\", \"  \", \"\"]"));
    assert_eq!(issues.len(), 2);
    assert_issue(&issues, "args[1]", "blank");
    assert_issue(&issues, "args[2]", "blank");
}

#[test]
fn driver_lifecycle_is_validated() {
    let tables = "\n[lifecycle]\nready_path = \"  \"\n";
    let issues = expect_issues(driver_package(tables));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "lifecycle.ready_path", "blank");
    let tables = "\n[lifecycle]\nready_timeout_secs = 0\nshutdown_grace_secs = 0\n";
    let issues = expect_issues(driver_package(tables));
    assert_eq!(issues.len(), 2);
    assert_issue(&issues, "lifecycle.ready_timeout_secs", "greater than 0");
    assert_issue(&issues, "lifecycle.shutdown_grace_secs", "greater than 0");
    let message = expect_parse_error(driver_package("\n[lifecycle]\nbogus = 1\n"));
    assert!(message.contains("bogus"), "unexpected message: {message}");
}

#[test]
fn driver_lifecycle_ready_path_must_be_an_absolute_http_path() {
    let package = driver_package("\n[lifecycle]\nready_path = \"/health\"\n").unwrap();
    assert_eq!(package.lifecycle.ready_path.as_deref(), Some("/health"));
    let package = driver_package("\n[lifecycle]\nready_path = \"/v1/health?verbose=1\"\n").unwrap();
    assert_eq!(
        package.lifecycle.ready_path.as_deref(),
        Some("/v1/health?verbose=1")
    );
    for ready_path in [
        "@attacker.example/health",
        "//attacker.example/health",
        "health",
        "/a\\b",
    ] {
        let tables = format!("\n[lifecycle]\nready_path = '{ready_path}'\n");
        let issues = expect_issues(driver_package(&tables));
        assert_exact_issue(&issues, "lifecycle.ready_path", READY_PATH_MESSAGE);
    }
    let issues = expect_issues(driver_package(
        "\n[lifecycle]\nready_path = \"/health\\n\"\n",
    ));
    assert_exact_issue(&issues, "lifecycle.ready_path", READY_PATH_MESSAGE);
}

#[test]
fn driver_template_is_validated() {
    let tables = "\n[template]\nfile = \"../bad.j2\"\ntarget = \"Bad Target\"\n";
    let issues = expect_issues(driver_package(tables));
    assert_eq!(issues.len(), 2);
    assert_issue(&issues, "template.file", "segment");
    assert_issue(&issues, "template.target", "identifier");
    let message = expect_parse_error(driver_package(
        "\n[template]\nfile = \"templates/driver.j2\"\n",
    ));
    assert!(message.contains("target"), "unexpected message: {message}");
    let message = expect_parse_error(driver_package(
        "\n[template]\nfile = \"templates/driver.j2\"\ntarget = \"driver.toml\"\nbogus = 1\n",
    ));
    assert!(message.contains("bogus"), "unexpected message: {message}");
}

#[test]
fn engine_package_rejects_driver_only_fields() {
    let issues = expect_issues(engine_package("args = [\"--foo\"]"));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "args", "not allowed for engine packages");
    for tables in [
        "\n[lifecycle]\nready_path = \"/health\"\n",
        "\n[lifecycle]\nready_timeout_secs = 30\n",
        "\n[lifecycle]\nshutdown_grace_secs = 5\n",
    ] {
        let issues = expect_issues(engine_package(tables));
        assert_eq!(issues.len(), 1, "tables: {tables}");
        assert_issue(&issues, "lifecycle", "not allowed for engine packages");
    }
    let tables = "\n[template]\nfile = \"templates/driver.j2\"\ntarget = \"driver.toml\"\n";
    let issues = expect_issues(engine_package(tables));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "template", "not allowed for engine packages");
}

#[test]
fn package_manifest_serialization_handles_new_fields() {
    let plain = parse_toml::<PackageManifest>(VALID_DRIVER_PACKAGE).unwrap();
    let value = serde_json::to_value(&plain).unwrap();
    assert!(value.get("template").is_none());
    assert!(value.get("env").is_none());
    assert_eq!(value["args"], serde_json::json!([]));
    assert_eq!(value["lifecycle"]["ready_path"], serde_json::Value::Null);

    let fields = "args = [\"--config\"]\n\n[env]\nLOG_LEVEL = \"info\"\nEMPTY_FLAG = \"\"\n\n[lifecycle]\nready_path = \"/health\"\n\n[template]\nfile = \"templates/driver.j2\"\ntarget = \"driver.toml\"\n";
    let package = driver_package(fields).unwrap();
    let value = serde_json::to_value(&package).unwrap();
    assert_eq!(value["template"]["file"], "templates/driver.j2");
    assert_eq!(value["template"]["target"], "driver.toml");
    assert_eq!(value["lifecycle"]["ready_path"], "/health");
    assert_eq!(value["args"], serde_json::json!(["--config"]));
    assert_eq!(value["env"]["LOG_LEVEL"], "info");
    assert_eq!(value["env"]["EMPTY_FLAG"], "");
}

#[test]
fn driver_env_and_engine_env_restriction_are_validated() {
    let issues = expect_issues(driver_package(
        "\n[env]\n\"1BAD\" = \"x\"\n\"BAD-KEY\" = \"y\"\nOK = \"a\\u0000b\"\n",
    ));
    assert_eq!(issues.len(), 3);
    assert_issue(&issues, "env.1BAD", "environment variable name");
    assert_issue(&issues, "env.BAD-KEY", "environment variable name");
    assert_issue(&issues, "env.OK", "NUL");

    let issues = expect_issues(engine_package("\n[env]\nFOO = \"bar\"\n"));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "env", "not allowed for engine packages");
}
