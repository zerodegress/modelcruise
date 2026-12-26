use modelcruise_core::config::ConfigError;
use modelcruise_core::config::ValidationIssue;
use modelcruise_core::config::parse_toml;
use modelcruise_core::registry::RegistryFile;
use modelcruise_core::sources_config::SourcesFile;

fn registry_issues(input: &str) -> Vec<ValidationIssue> {
    match parse_toml::<RegistryFile>(input) {
        Err(ConfigError::Validation(issues)) => issues,
        other => panic!("expected validation error, got {other:?}"),
    }
}

fn registry_parse_error(input: &str) -> String {
    match parse_toml::<RegistryFile>(input) {
        Err(ConfigError::Parse(error)) => error.to_string(),
        other => panic!("expected parse error, got {other:?}"),
    }
}

fn sources_issues(input: &str) -> Vec<ValidationIssue> {
    match parse_toml::<SourcesFile>(input) {
        Err(ConfigError::Validation(issues)) => issues,
        other => panic!("expected validation error, got {other:?}"),
    }
}

fn sources_parse_error(input: &str) -> String {
    match parse_toml::<SourcesFile>(input) {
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

#[test]
fn registry_minimal_is_valid() {
    let registry = parse_toml::<RegistryFile>("schema = 1\n").unwrap();
    assert_eq!(registry.schema, 1);
    assert_eq!(registry.name, None);
    assert_eq!(registry.description, None);
}

#[test]
fn registry_full_fixture_is_valid() {
    let input = "schema = 1\nname = \"example\"\ndescription = \"Example registry\"\n";
    let registry = parse_toml::<RegistryFile>(input).unwrap();
    assert_eq!(registry.name.as_deref(), Some("example"));
    assert_eq!(registry.description.as_deref(), Some("Example registry"));
}

#[test]
fn registry_requires_schema_one() {
    let issues = registry_issues("schema = 2\n");
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "schema", "must be 1");
    let issues = registry_issues("schema = 0\nname = \"example\"\n");
    assert_issue(&issues, "schema", "must be 1");
}

#[test]
fn registry_requires_schema_field() {
    let message = registry_parse_error("name = \"example\"\n");
    assert!(message.contains("schema"), "unexpected message: {message}");
}

#[test]
fn registry_rejects_unknown_field() {
    let message = registry_parse_error("schema = 1\nbogus = true\n");
    assert!(message.contains("bogus"), "unexpected message: {message}");
}

#[test]
fn registry_validates_name_identifier() {
    for name in ["", "Example", "-leading", "has space", "has/slash"] {
        let input = format!("schema = 1\nname = \"{name}\"\n");
        let issues = registry_issues(&input);
        assert_issue(&issues, "name", "identifier");
    }
    let long = "a".repeat(101);
    let input = format!("schema = 1\nname = \"{long}\"\n");
    let issues = registry_issues(&input);
    assert_issue(&issues, "name", "identifier");
    for name in ["a", "0start", "qwen2.5-7b_instruct"] {
        let input = format!("schema = 1\nname = \"{name}\"\n");
        assert!(
            parse_toml::<RegistryFile>(&input).is_ok(),
            "name `{name}` should be valid"
        );
    }
}

#[test]
fn registry_rejects_blank_description() {
    let issues = registry_issues("schema = 1\ndescription = \"   \"\n");
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "description", "blank");
}

#[test]
fn config_error_display_distinguishes_parse_and_validation() {
    let parse_error = toml_parse_error("schema =\n");
    assert!(
        parse_error.contains("TOML"),
        "unexpected message: {parse_error}"
    );
    let validation_error = toml_validation_error("schema = 2\n");
    assert!(
        validation_error.contains("schema"),
        "unexpected message: {validation_error}"
    );
    assert!(
        validation_error.contains("must be 1"),
        "unexpected message: {validation_error}"
    );
}

fn toml_parse_error(input: &str) -> String {
    let error = parse_toml::<RegistryFile>(input).unwrap_err();
    assert!(matches!(&error, ConfigError::Parse(_)));
    error.to_string()
}

fn toml_validation_error(input: &str) -> String {
    let error = parse_toml::<RegistryFile>(input).unwrap_err();
    assert!(matches!(&error, ConfigError::Validation(_)));
    error.to_string()
}

#[test]
fn sources_fixture_is_valid() {
    let input = r#"
schema = 1

[[sources]]
id = "official"
git = "https://github.com/example/modelcruise-registry"
ref = "main"
root = "."
"#;
    let file = parse_toml::<SourcesFile>(input).unwrap();
    assert_eq!(file.schema, 1);
    assert_eq!(file.sources.len(), 1);
    let source = &file.sources[0];
    assert_eq!(source.id, "official");
    assert_eq!(
        source.git,
        "https://github.com/example/modelcruise-registry"
    );
    assert_eq!(source.r#ref.as_deref(), Some("main"));
    assert_eq!(source.root.as_deref(), Some("."));
}

#[test]
fn sources_default_to_empty_list() {
    let file = parse_toml::<SourcesFile>("schema = 1\n").unwrap();
    assert!(file.sources.is_empty());
}

#[test]
fn sources_allow_absent_optional_fields() {
    let input = r#"
schema = 1

[[sources]]
id = "example"
git = "https://example.com/registry.git"
"#;
    let file = parse_toml::<SourcesFile>(input).unwrap();
    assert_eq!(file.sources[0].r#ref, None);
    assert_eq!(file.sources[0].root, None);
}

#[test]
fn sources_reject_invalid_schema() {
    let issues = sources_issues("schema = 3\n");
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "schema", "must be 1");
}

#[test]
fn sources_reject_duplicate_ids() {
    let input = r#"
schema = 1

[[sources]]
id = "official"
git = "https://example.com/first.git"

[[sources]]
id = "official"
git = "https://example.com/second.git"
"#;
    let issues = sources_issues(input);
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "sources[1].id", "duplicate");
}

#[test]
fn sources_reject_invalid_entries() {
    let input = r#"
schema = 1

[[sources]]
id = "Official"
git = "   "
ref = ""
root = "  "
"#;
    let issues = sources_issues(input);
    assert_issue(&issues, "sources[0].id", "identifier");
    assert_issue(&issues, "sources[0].git", "blank");
    assert_issue(&issues, "sources[0].ref", "blank");
    assert_issue(&issues, "sources[0].root", "blank");
}

#[test]
fn sources_reject_unknown_fields() {
    let message = sources_parse_error("schema = 1\nbogus = true\n");
    assert!(message.contains("bogus"), "unexpected message: {message}");
    let input = r#"
schema = 1

[[sources]]
id = "official"
git = "https://example.com/registry.git"
extra = "nope"
"#;
    let message = sources_parse_error(input);
    assert!(message.contains("extra"), "unexpected message: {message}");
}

#[test]
fn sources_require_id_and_git() {
    let input = r#"
schema = 1

[[sources]]
id = "official"
"#;
    let message = sources_parse_error(input);
    assert!(message.contains("git"), "unexpected message: {message}");
    let input = r#"
schema = 1

[[sources]]
git = "https://example.com/registry.git"
"#;
    let message = sources_parse_error(input);
    assert!(message.contains("id"), "unexpected message: {message}");
}
