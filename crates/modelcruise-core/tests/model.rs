use modelcruise_core::config::ConfigError;
use modelcruise_core::config::ValidationIssue;
use modelcruise_core::config::parse_toml;
use modelcruise_core::model::GpuRequirement;
use modelcruise_core::model::ModelManifest;
use modelcruise_core::model::Task;
use toml::Value;

const VALID_MODEL: &str = r#"
schema = 1
name = "qwen2.5-7b-instruct-q4"
description = "Qwen2.5 7B Instruct GGUF"
tasks = ["chat"]
aliases = ["qwen"]

[engine]
name = "llama.cpp"
version = ">=b4500, <b6000"

[engine.config]
ctx_size = 4096
n_gpu_layers = 0

[source]
uri = "hf://Example/model-gguf"
revision = "main"
include = ["model-q4_k_m.gguf"]

[defaults]
temperature = 0.7
top_p = 0.8
max_tokens = 4096
stop = ["<|im_end|>"]

[prompt]
system = "You are a helpful assistant."

[resources]
gpu = "auto"
min_vram = "4GiB"
"#;

fn alias_model(aliases: &str) -> Result<ModelManifest, ConfigError> {
    let input = format!(
        "schema = 1\nname = \"example-model\"\ntasks = [\"chat\"]\naliases = {aliases}\n\n[engine]\nname = \"example-engine\"\n\n[source]\nuri = \"file:///models/example.gguf\"\n"
    );
    parse_toml(&input)
}

fn model_with_extra(extra: &str) -> Result<ModelManifest, ConfigError> {
    let input = format!(
        "schema = 1\nname = \"example-model\"\ntasks = [\"chat\"]\n\n[engine]\nname = \"example-engine\"\n\n[source]\nuri = \"file:///models/example.gguf\"\n{extra}"
    );
    parse_toml(&input)
}

fn model_with_tasks(tasks: &str) -> Result<ModelManifest, ConfigError> {
    let input = format!(
        "schema = 1\nname = \"example-model\"\ntasks = {tasks}\n\n[engine]\nname = \"example-engine\"\n\n[source]\nuri = \"file:///models/example.gguf\"\n"
    );
    parse_toml(&input)
}

fn model_with_top(extra: &str) -> Result<ModelManifest, ConfigError> {
    let input = format!(
        "schema = 1\nname = \"example-model\"\ntasks = [\"chat\"]\n{extra}\n[engine]\nname = \"example-engine\"\n\n[source]\nuri = \"file:///models/example.gguf\"\n"
    );
    parse_toml(&input)
}

fn source_result(source_body: &str) -> Result<ModelManifest, ConfigError> {
    let input = format!(
        "schema = 1\nname = \"example-model\"\ntasks = [\"chat\"]\n\n[engine]\nname = \"example-engine\"\n\n[source]\n{source_body}\n"
    );
    parse_toml(&input)
}

fn expect_issues(result: Result<ModelManifest, ConfigError>) -> Vec<ValidationIssue> {
    match result {
        Err(ConfigError::Validation(issues)) => issues,
        other => panic!("expected validation error, got {other:?}"),
    }
}

fn expect_parse_error(result: Result<ModelManifest, ConfigError>) -> String {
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

#[test]
fn valid_model_fixture_parses() {
    let model = parse_toml::<ModelManifest>(VALID_MODEL).unwrap();
    assert_eq!(model.schema, 1);
    assert_eq!(model.name, "qwen2.5-7b-instruct-q4");
    assert_eq!(
        model.description.as_deref(),
        Some("Qwen2.5 7B Instruct GGUF")
    );
    assert_eq!(model.tasks.len(), 1);
    assert_eq!(model.tasks[0], Task::Chat);
    assert_eq!(model.aliases.len(), 1);
    assert_eq!(model.aliases[0], "qwen");
    assert_eq!(model.engine.name, "llama.cpp");
    assert_eq!(model.engine.version.as_deref(), Some(">=b4500, <b6000"));
    assert_eq!(model.engine.variant, None);
    assert_eq!(model.engine.config.len(), 2);
    assert_eq!(
        model.engine.config.get("ctx_size"),
        Some(&Value::Integer(4096))
    );
    assert_eq!(
        model.engine.config.get("n_gpu_layers"),
        Some(&Value::Integer(0))
    );
    assert_eq!(model.source.uri, "hf://Example/model-gguf");
    assert_eq!(model.source.revision.as_deref(), Some("main"));
    assert_eq!(model.source.include.len(), 1);
    assert_eq!(model.source.include[0], "model-q4_k_m.gguf");
    assert!(model.source.exclude.is_empty());
    assert_eq!(model.source.sha256, None);
    let temperature = model.defaults.temperature.unwrap();
    assert!((temperature - 0.7).abs() < 1e-9);
    let top_p = model.defaults.top_p.unwrap();
    assert!((top_p - 0.8).abs() < 1e-9);
    assert_eq!(model.defaults.top_k, None);
    assert_eq!(model.defaults.repeat_penalty, None);
    assert_eq!(model.defaults.max_tokens, Some(4096));
    assert_eq!(model.defaults.stop.len(), 1);
    assert_eq!(model.defaults.stop[0], "<|im_end|>");
    assert_eq!(
        model.prompt.system.as_deref(),
        Some("You are a helpful assistant.")
    );
    assert_eq!(model.prompt.template_file, None);
    assert_eq!(model.resources.gpu, Some(GpuRequirement::Auto));
    assert_eq!(model.resources.min_vram.as_deref(), Some("4GiB"));
}

#[test]
fn minimal_model_uses_defaults() {
    let model = parse_toml::<ModelManifest>(
        "schema = 1\nname = \"example-model\"\ntasks = [\"chat\"]\n\n[engine]\nname = \"example-engine\"\n\n[source]\nuri = \"file:///models/example.gguf\"\n",
    )
    .unwrap();
    assert_eq!(model.description, None);
    assert!(model.aliases.is_empty());
    assert_eq!(model.engine.version, None);
    assert_eq!(model.engine.variant, None);
    assert!(model.engine.config.is_empty());
    assert_eq!(model.source.uri, "file:///models/example.gguf");
    assert_eq!(model.source.revision, None);
    assert!(model.source.include.is_empty());
    assert!(model.source.exclude.is_empty());
    assert_eq!(model.source.sha256, None);
    assert_eq!(model.defaults.temperature, None);
    assert_eq!(model.defaults.top_p, None);
    assert_eq!(model.defaults.top_k, None);
    assert_eq!(model.defaults.repeat_penalty, None);
    assert_eq!(model.defaults.max_tokens, None);
    assert!(model.defaults.stop.is_empty());
    assert_eq!(model.prompt.system, None);
    assert_eq!(model.prompt.template_file, None);
    assert_eq!(model.resources.gpu, None);
    assert_eq!(model.resources.min_vram, None);
}

#[test]
fn model_schema_must_be_one() {
    let input = "schema = 2\nname = \"example-model\"\ntasks = [\"chat\"]\n\n[engine]\nname = \"example-engine\"\n\n[source]\nuri = \"file:///models/example.gguf\"\n";
    let issues = expect_issues(parse_toml::<ModelManifest>(input));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "schema", "must be 1");
}

#[test]
fn model_tasks_accept_every_contract_value() {
    let raw = "[\"chat\", \"embedding\", \"rerank\", \"tts\", \"asr\", \"image_generation\", \"video_generation\", \"decision\"]";
    let model = model_with_tasks(raw).unwrap();
    let expected = [
        Task::Chat,
        Task::Embedding,
        Task::Rerank,
        Task::Tts,
        Task::Asr,
        Task::ImageGeneration,
        Task::VideoGeneration,
        Task::Decision,
    ];
    assert_eq!(model.tasks.as_slice(), expected.as_slice());
}

#[test]
fn model_tasks_reject_unknown_value() {
    let message = expect_parse_error(model_with_tasks("[\"completion\"]"));
    assert!(
        message.contains("completion"),
        "unexpected message: {message}"
    );
}

#[test]
fn model_tasks_must_be_non_empty_and_unique() {
    let issues = expect_issues(model_with_tasks("[]"));
    assert_issue(&issues, "tasks", "empty");
    let issues = expect_issues(model_with_tasks("[\"chat\", \"chat\"]"));
    assert_issue(&issues, "tasks[1]", "duplicate");
}

#[test]
fn model_aliases_are_validated() {
    let model = alias_model("[\"ok\", \"also-ok\"]").unwrap();
    assert_eq!(model.aliases.len(), 2);
    assert_eq!(model.aliases[1], "also-ok");
    let issues = expect_issues(alias_model("[\"Bad\", \"ok\", \"ok\"]"));
    assert_issue(&issues, "aliases[0]", "identifier");
    assert_issue(&issues, "aliases[2]", "duplicate");
    let issues = expect_issues(alias_model("[\"example-model\"]"));
    assert_issue(&issues, "aliases[0]", "must not equal");
}

#[test]
fn model_engine_reference_is_validated() {
    let input = "schema = 1\nname = \"example-model\"\ntasks = [\"chat\"]\n\n[engine]\nname = \"Bad Name\"\nversion = \"  \"\nvariant = \"Bad!\"\n\n[source]\nuri = \"file:///models/example.gguf\"\n";
    let issues = expect_issues(parse_toml::<ModelManifest>(input));
    assert_eq!(issues.len(), 3);
    assert_issue(&issues, "engine.name", "identifier");
    assert_issue(&issues, "engine.version", "blank");
    assert_issue(&issues, "engine.variant", "identifier");
}

#[test]
fn engine_config_table_is_preserved() {
    let input = r#"
schema = 1
name = "example-model"
tasks = ["chat"]

[engine]
name = "example-engine"

[engine.config]
ctx_size = 4096
n_gpu_layers = 0
threads = "auto"
flags = ["--fast", "--quiet"]
enabled = true
extra = { nested = 1 }

[source]
uri = "file:///models/example.gguf"
"#;
    let model = parse_toml::<ModelManifest>(input).unwrap();
    let config = &model.engine.config;
    assert_eq!(config.len(), 6);
    assert_eq!(config.get("ctx_size"), Some(&Value::Integer(4096)));
    assert_eq!(config.get("n_gpu_layers"), Some(&Value::Integer(0)));
    assert_eq!(
        config.get("threads"),
        Some(&Value::String("auto".to_string()))
    );
    assert_eq!(
        config.get("flags"),
        Some(&Value::Array(vec![
            Value::String("--fast".to_string()),
            Value::String("--quiet".to_string()),
        ]))
    );
    assert_eq!(config.get("enabled"), Some(&Value::Boolean(true)));
    assert!(matches!(config.get("extra"), Some(Value::Table(_))));
}

#[test]
fn engine_config_defaults_to_empty() {
    let input = "schema = 1\nname = \"example-model\"\ntasks = [\"chat\"]\n\n[engine]\nname = \"example-engine\"\nversion = \">=1.0.0\"\nvariant = \"cpu\"\n\n[source]\nuri = \"file:///models/example.gguf\"\n";
    let model = parse_toml::<ModelManifest>(input).unwrap();
    assert!(model.engine.config.is_empty());
    assert_eq!(model.engine.name, "example-engine");
    assert_eq!(model.engine.version.as_deref(), Some(">=1.0.0"));
    assert_eq!(model.engine.variant.as_deref(), Some("cpu"));
}

#[test]
fn engine_config_rejects_invalid_keys() {
    let input = r#"
schema = 1
name = "example-model"
tasks = ["chat"]

[engine]
name = "example-engine"

[engine.config]
"Uppercase" = 1
"has space" = 2
"-leading" = 3
valid_key = 4
"valid.key-1" = 5

[source]
uri = "file:///models/example.gguf"
"#;
    let issues = expect_issues(parse_toml::<ModelManifest>(input));
    assert_eq!(issues.len(), 3);
    assert_issue(&issues, "engine.config.Uppercase", "identifier");
    assert_issue(&issues, "engine.config.has space", "identifier");
    assert_issue(&issues, "engine.config.-leading", "identifier");
}

#[test]
fn model_description_must_not_be_blank() {
    let issues = expect_issues(model_with_top("description = \"  \""));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "description", "blank");
}

#[test]
fn model_rejects_unknown_fields_in_every_table() {
    let message = expect_parse_error(model_with_top("bogus = 1"));
    assert!(message.contains("bogus"), "unexpected message: {message}");
    let engine = "schema = 1\nname = \"example-model\"\ntasks = [\"chat\"]\n\n[engine]\nname = \"example-engine\"\nbogus = 1\n\n[source]\nuri = \"file:///models/example.gguf\"\n";
    let message = expect_parse_error(parse_toml::<ModelManifest>(engine));
    assert!(message.contains("bogus"), "unexpected message: {message}");
    for section in ["defaults", "prompt", "resources"] {
        let extra = format!("\n[{section}]\nbogus = 1\n");
        let message = expect_parse_error(model_with_extra(&extra));
        assert!(message.contains("bogus"), "unexpected message: {message}");
    }
}

#[test]
fn defaults_temperature_bounds() {
    for value in ["-0.1", "nan", "inf"] {
        let extra = format!("\n[defaults]\ntemperature = {value}\n");
        let issues = expect_issues(model_with_extra(&extra));
        assert_eq!(issues.len(), 1);
        assert_issue(&issues, "defaults.temperature", "0");
    }
    for value in ["0.0", "2.5"] {
        let extra = format!("\n[defaults]\ntemperature = {value}\n");
        assert!(
            model_with_extra(&extra).is_ok(),
            "temperature {value} should be valid"
        );
    }
}

#[test]
fn defaults_sampling_bounds() {
    let extra = "\n[defaults]\ntop_p = 1.5\n";
    assert_issue(
        &expect_issues(model_with_extra(extra)),
        "defaults.top_p",
        "between 0 and 1",
    );
    let extra = "\n[defaults]\ntop_p = -0.1\n";
    assert_issue(
        &expect_issues(model_with_extra(extra)),
        "defaults.top_p",
        "between 0 and 1",
    );
    let extra = "\n[defaults]\ntop_k = 0\n";
    assert_issue(
        &expect_issues(model_with_extra(extra)),
        "defaults.top_k",
        "greater than 0",
    );
    let extra = "\n[defaults]\nrepeat_penalty = -0.5\n";
    assert_issue(
        &expect_issues(model_with_extra(extra)),
        "defaults.repeat_penalty",
        "0",
    );
    let extra = "\n[defaults]\nmax_tokens = 0\n";
    assert_issue(
        &expect_issues(model_with_extra(extra)),
        "defaults.max_tokens",
        "greater than 0",
    );
}

#[test]
fn defaults_stop_entries_must_not_be_blank() {
    let extra = "\n[defaults]\nstop = [\"\", \"   \"]\n";
    let issues = expect_issues(model_with_extra(extra));
    assert_eq!(issues.len(), 2);
    assert_issue(&issues, "defaults.stop[0]", "blank");
    assert_issue(&issues, "defaults.stop[1]", "blank");
}

#[test]
fn defaults_report_every_violation() {
    let extra = "\n[defaults]\ntemperature = -1.0\ntop_p = 2.0\ntop_k = 0\nrepeat_penalty = -1.0\nmax_tokens = 0\nstop = [\"\"]\n";
    let issues = expect_issues(model_with_extra(extra));
    assert_issue(&issues, "defaults.temperature", "finite");
    assert_issue(&issues, "defaults.top_p", "between");
    assert_issue(&issues, "defaults.top_k", "greater than 0");
    assert_issue(&issues, "defaults.repeat_penalty", "0");
    assert_issue(&issues, "defaults.max_tokens", "greater than 0");
    assert_issue(&issues, "defaults.stop[0]", "blank");
}

#[test]
fn defaults_accept_valid_values() {
    let extra = "\n[defaults]\ntemperature = 0.0\ntop_p = 1.0\ntop_k = 1\nrepeat_penalty = 0.0\nmax_tokens = 1\nstop = [\"</s>\"]\n";
    let model = model_with_extra(extra).unwrap();
    assert_eq!(model.defaults.top_k, Some(1));
    assert_eq!(model.defaults.max_tokens, Some(1));
}

#[test]
fn prompt_fields_must_not_be_blank() {
    let issues = expect_issues(model_with_extra("\n[prompt]\nsystem = \"\"\n"));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "prompt.system", "blank");
    let issues = expect_issues(model_with_extra("\n[prompt]\ntemplate_file = \"  \"\n"));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "prompt.template_file", "blank");
    let extra = "\n[prompt]\nsystem = \"hello\"\ntemplate_file = \"template.j2\"\n";
    let model = model_with_extra(extra).unwrap();
    assert_eq!(model.prompt.template_file.as_deref(), Some("template.j2"));
}

#[test]
fn resources_validation() {
    let issues = expect_issues(model_with_extra("\n[resources]\nmin_vram = \"  \"\n"));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "resources.min_vram", "blank");
    let message = expect_parse_error(model_with_extra("\n[resources]\ngpu = \"maybe\"\n"));
    assert!(message.contains("maybe"), "unexpected message: {message}");
    for (raw, expected) in [
        ("auto", GpuRequirement::Auto),
        ("required", GpuRequirement::Required),
        ("off", GpuRequirement::Off),
    ] {
        let extra = format!("\n[resources]\ngpu = \"{raw}\"\n");
        let model = model_with_extra(&extra).unwrap();
        assert_eq!(model.resources.gpu, Some(expected));
    }
}

#[test]
fn model_source_hf_and_ms_accept_uri_and_modifiers() {
    for uri in ["hf://Example/model-gguf", "ms://Example/model"] {
        let body = format!(
            "uri = \"{uri}\"\nrevision = \"main\"\ninclude = [\"model-q4_k_m.gguf\"]\nexclude = [\"*.bin\"]\n"
        );
        let model = source_result(&body).unwrap();
        assert_eq!(model.source.uri, uri);
        assert_eq!(model.source.revision.as_deref(), Some("main"));
        assert_eq!(model.source.include.len(), 1);
        assert_eq!(model.source.include[0], "model-q4_k_m.gguf");
        assert_eq!(model.source.exclude.len(), 1);
        assert_eq!(model.source.exclude[0], "*.bin");
        assert_eq!(model.source.sha256, None);
    }
    for uri in ["hf://Example", "ms://Example/a/b"] {
        let model = source_result(&format!("uri = \"{uri}\"\n")).unwrap();
        assert_eq!(model.source.uri, uri);
        assert_eq!(model.source.revision, None);
        assert!(model.source.include.is_empty());
        assert!(model.source.exclude.is_empty());
        assert_eq!(model.source.sha256, None);
    }
}

#[test]
fn model_source_https_accepts_uri_and_optional_sha256() {
    let lower = "0".repeat(64);
    let mixed = "aB".repeat(32);
    for sha in [Some(lower.as_str()), Some(mixed.as_str()), None] {
        let body = match sha {
            Some(sha) => format!("uri = \"https://example.com/model.gguf\"\nsha256 = \"{sha}\"\n"),
            None => "uri = \"https://example.com/model.gguf\"\n".to_string(),
        };
        let model = source_result(&body).unwrap();
        assert_eq!(model.source.uri, "https://example.com/model.gguf");
        assert_eq!(model.source.sha256.as_deref(), sha);
        assert_eq!(model.source.revision, None);
        assert!(model.source.include.is_empty());
        assert!(model.source.exclude.is_empty());
    }
}

#[test]
fn model_source_file_accepts_uri_and_optional_sha256() {
    let sha = "aB".repeat(32);
    let body = format!("uri = \"file:///models/example.gguf\"\nsha256 = \"{sha}\"\n");
    let model = source_result(&body).unwrap();
    assert_eq!(model.source.uri, "file:///models/example.gguf");
    assert_eq!(model.source.sha256.as_deref(), Some(sha.as_str()));
    assert_eq!(model.source.revision, None);
    assert!(model.source.include.is_empty());
    assert!(model.source.exclude.is_empty());
    let model = source_result("uri = \"file:///models/example.gguf\"\n").unwrap();
    assert_eq!(model.source.sha256, None);
    let model = source_result("uri = \"file:///models/model file.gguf\"\n").unwrap();
    assert_eq!(model.source.uri, "file:///models/model file.gguf");
}

#[test]
fn model_source_rejects_unsupported_schemes() {
    let cases = [
        "uri = \"s3://bucket/model\"\n",
        "uri = \"http://example.com/model.gguf\"\n",
        "uri = \"ftp://example.com/model.gguf\"\n",
        "uri = \"HF://Example/model\"\n",
        "uri = \"MS://Example/model\"\n",
        "uri = \"Https://example.com/model.gguf\"\n",
        "uri = \"File:///models/example.gguf\"\n",
        "uri = \"https:/example.com/model.gguf\"\n",
        "uri = \"file://models/example.gguf\"\n",
        "uri = \"example/model\"\n",
    ];
    for case in cases {
        let issues = expect_issues(source_result(case));
        assert_eq!(issues.len(), 1, "case: {case}");
        assert_issue(&issues, "source.uri", "scheme");
    }
}

#[test]
fn model_source_https_and_file_require_location() {
    let issues = expect_issues(source_result("uri = \"https://\"\n"));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "source.uri", "https://");
    let issues = expect_issues(source_result("uri = \"file:///\"\n"));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "source.uri", "file:///");
}

#[test]
fn model_source_rejects_empty_whitespace_and_control_uri() {
    let cases = [
        ("uri = \"\"\n", "empty"),
        ("uri = \"   \"\n", "empty"),
        ("uri = \" hf://Example/model\"\n", "whitespace"),
        ("uri = \"hf://Example/model \"\n", "whitespace"),
        ("uri = \"https://   \"\n", "whitespace"),
        ("uri = \"file:///   \"\n", "whitespace"),
        (r#"uri = "hf://Example/model\u0007""#, "control"),
        (r#"uri = "hf://Exa\tmple/model""#, "control"),
        (r#"uri = "https://example.com/model\u007f""#, "control"),
    ];
    for (case, needle) in cases {
        let issues = expect_issues(source_result(case));
        assert_eq!(issues.len(), 1, "case: {case}");
        assert_issue(&issues, "source.uri", needle);
    }
}

#[test]
fn model_source_rejects_invalid_hf_ms_repo_ids() {
    let cases = [
        "uri = \"hf://\"\n",
        "uri = \"ms://\"\n",
        "uri = \"hf:///Example/model\"\n",
        "uri = \"ms://Example/model/\"\n",
        "uri = \"hf://Example//model\"\n",
        "uri = \"ms://a//b\"\n",
        "uri = \"hf://./model\"\n",
        "uri = \"ms://Example/..\"\n",
        "uri = \"hf://Example/model?revision=main\"\n",
        "uri = \"ms://Example/model#fragment\"\n",
        "uri = \"hf://Example model\"\n",
        "uri = \"ms://Example /model\"\n",
    ];
    for case in cases {
        let issues = expect_issues(source_result(case));
        assert_eq!(issues.len(), 1, "case: {case}");
        assert_issue(&issues, "source.uri", "repository");
    }
}

#[test]
fn model_source_hf_and_ms_reject_sha256() {
    let valid = "0".repeat(64);
    for scheme in ["hf", "ms"] {
        for sha in [valid.as_str(), "abc"] {
            let body = format!("uri = \"{scheme}://Example/model\"\nsha256 = \"{sha}\"\n");
            let issues = expect_issues(source_result(&body));
            assert_eq!(issues.len(), 1);
            assert_issue(&issues, "source.sha256", "not allowed");
        }
    }
}

#[test]
fn model_source_https_and_file_reject_revision() {
    let cases = [
        "uri = \"https://example.com/model.gguf\"\nrevision = \"main\"\n",
        "uri = \"file:///models/example.gguf\"\nrevision = \"main\"\n",
    ];
    for case in cases {
        let issues = expect_issues(source_result(case));
        assert_eq!(issues.len(), 1);
        assert_issue(&issues, "source.revision", "not allowed");
    }
}

#[test]
fn model_source_https_and_file_reject_include_and_exclude() {
    let cases = [
        "uri = \"https://example.com/model.gguf\"\ninclude = [\"*.gguf\"]\nexclude = [\"*.bin\"]\n",
        "uri = \"file:///models/example.gguf\"\ninclude = [\"*.gguf\"]\nexclude = [\"*.bin\"]\n",
    ];
    for case in cases {
        let issues = expect_issues(source_result(case));
        assert_eq!(issues.len(), 2);
        assert_issue(&issues, "source.include", "empty");
        assert_issue(&issues, "source.exclude", "empty");
    }
}

#[test]
fn model_source_hf_and_ms_validate_revision_and_patterns() {
    for scheme in ["hf", "ms"] {
        let body = format!(
            "uri = \"{scheme}://Example/model\"\nrevision = \"  \"\ninclude = [\"\", \"  \"]\nexclude = [\"\", \" \"]\n"
        );
        let issues = expect_issues(source_result(&body));
        assert_eq!(issues.len(), 5);
        assert_issue(&issues, "source.revision", "blank");
        assert_issue(&issues, "source.include[0]", "blank");
        assert_issue(&issues, "source.include[1]", "blank");
        assert_issue(&issues, "source.exclude[0]", "blank");
        assert_issue(&issues, "source.exclude[1]", "blank");
    }
}

#[test]
fn model_source_https_and_file_validate_sha256() {
    let invalid = [
        "abc".to_string(),
        "0".repeat(63),
        "0".repeat(65),
        format!("{}g", "0".repeat(63)),
    ];
    let uris = [
        "https://example.com/model.gguf",
        "file:///models/example.gguf",
    ];
    for uri in uris {
        for sha in &invalid {
            let body = format!("uri = \"{uri}\"\nsha256 = \"{sha}\"\n");
            let issues = expect_issues(source_result(&body));
            assert_eq!(issues.len(), 1, "sha: {sha}");
            assert_issue(&issues, "source.sha256", "64 hexadecimal");
        }
    }
}

#[test]
fn model_source_requires_uri() {
    for body in ["", "revision = \"main\"\n", "include = [\"*.gguf\"]\n"] {
        let message = expect_parse_error(source_result(body));
        assert!(message.contains("uri"), "unexpected message: {message}");
    }
}

#[test]
fn model_source_rejects_unknown_fields_for_every_scheme() {
    let cases = [
        "uri = \"hf://Example/model\"\nbogus = 1\n",
        "uri = \"ms://Example/model\"\nbogus = 1\n",
        "uri = \"https://example.com/model.gguf\"\nbogus = 1\n",
        "uri = \"file:///models/example.gguf\"\nbogus = 1\n",
    ];
    for case in cases {
        let message = expect_parse_error(source_result(case));
        assert!(message.contains("bogus"), "unexpected message: {message}");
    }
}

#[test]
fn model_source_rejects_legacy_fields() {
    let cases = [
        "kind = \"huggingface\"\nrepo = \"Example/model\"\n",
        "uri = \"hf://Example/model\"\nendpoint = \"https://example.com\"\n",
    ];
    for case in cases {
        let message = expect_parse_error(source_result(case));
        assert!(
            message.contains("kind") || message.contains("endpoint"),
            "unexpected message: {message}"
        );
    }
}
