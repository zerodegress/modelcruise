use mc_core::config::ConfigError;
use mc_core::config::ValidationIssue;
use mc_core::config::parse_toml;
use mc_core::model::GpuRequirement;
use mc_core::model::ModelManifest;
use mc_core::model::ModelSourceKind;
use mc_core::model::Task;

const VALID_MODEL: &str = r#"
schema = 1
name = "qwen2.5-7b-instruct-q4"
description = "Qwen2.5 7B Instruct GGUF"
tasks = ["chat"]
aliases = ["qwen"]

[engine]
name = "llama.cpp"
version = ">=b4500, <b6000"

[source]
kind = "huggingface"
repo = "Example/model-gguf"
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
        "schema = 1\nname = \"example-model\"\ntasks = [\"chat\"]\naliases = {aliases}\n\n[engine]\nname = \"example-engine\"\n\n[source]\nkind = \"local\"\npath = \"weights/model.gguf\"\n"
    );
    parse_toml(&input)
}

fn model_with_extra(extra: &str) -> Result<ModelManifest, ConfigError> {
    let input = format!(
        "schema = 1\nname = \"example-model\"\ntasks = [\"chat\"]\n\n[engine]\nname = \"example-engine\"\n\n[source]\nkind = \"local\"\npath = \"weights/model.gguf\"\n{extra}"
    );
    parse_toml(&input)
}

fn model_with_tasks(tasks: &str) -> Result<ModelManifest, ConfigError> {
    let input = format!(
        "schema = 1\nname = \"example-model\"\ntasks = {tasks}\n\n[engine]\nname = \"example-engine\"\n\n[source]\nkind = \"local\"\npath = \"weights/model.gguf\"\n"
    );
    parse_toml(&input)
}

fn model_with_top(extra: &str) -> Result<ModelManifest, ConfigError> {
    let input = format!(
        "schema = 1\nname = \"example-model\"\ntasks = [\"chat\"]\n{extra}\n[engine]\nname = \"example-engine\"\n\n[source]\nkind = \"local\"\npath = \"weights/model.gguf\"\n"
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
    assert_eq!(model.source.kind, ModelSourceKind::Huggingface);
    assert_eq!(model.source.repo.as_deref(), Some("Example/model-gguf"));
    assert_eq!(model.source.revision.as_deref(), Some("main"));
    assert_eq!(model.source.include.len(), 1);
    assert_eq!(model.source.include[0], "model-q4_k_m.gguf");
    assert!(model.source.exclude.is_empty());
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
        "schema = 1\nname = \"example-model\"\ntasks = [\"chat\"]\n\n[engine]\nname = \"example-engine\"\n\n[source]\nkind = \"local\"\npath = \"weights/model.gguf\"\n",
    )
    .unwrap();
    assert_eq!(model.description, None);
    assert!(model.aliases.is_empty());
    assert_eq!(model.engine.version, None);
    assert_eq!(model.engine.variant, None);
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
    let input = "schema = 2\nname = \"example-model\"\ntasks = [\"chat\"]\n\n[engine]\nname = \"example-engine\"\n\n[source]\nkind = \"local\"\npath = \"weights/model.gguf\"\n";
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
    let input = "schema = 1\nname = \"example-model\"\ntasks = [\"chat\"]\n\n[engine]\nname = \"Bad Name\"\nversion = \"  \"\nvariant = \"Bad!\"\n\n[source]\nkind = \"local\"\npath = \"weights/model.gguf\"\n";
    let issues = expect_issues(parse_toml::<ModelManifest>(input));
    assert_eq!(issues.len(), 3);
    assert_issue(&issues, "engine.name", "identifier");
    assert_issue(&issues, "engine.version", "blank");
    assert_issue(&issues, "engine.variant", "identifier");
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
    let engine = "schema = 1\nname = \"example-model\"\ntasks = [\"chat\"]\n\n[engine]\nname = \"example-engine\"\nbogus = 1\n\n[source]\nkind = \"local\"\npath = \"weights/model.gguf\"\n";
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
fn model_source_huggingface_and_modelscope_rules() {
    let model = source_result("kind = \"huggingface\"\nrepo = \"Example/model-gguf\"\n").unwrap();
    assert_eq!(model.source.kind, ModelSourceKind::Huggingface);
    assert_eq!(model.source.revision, None);
    assert!(model.source.include.is_empty());
    let body = "kind = \"huggingface\"\nrepo = \"Example/model-gguf\"\nrevision = \"main\"\nendpoint = \"https://example.com\"\ninclude = [\"a.gguf\"]\nexclude = [\"b.gguf\"]\n";
    let model = source_result(body).unwrap();
    assert_eq!(
        model.source.endpoint.as_deref(),
        Some("https://example.com")
    );
    assert_eq!(model.source.exclude.len(), 1);
    let body = "kind = \"modelscope\"\nrepo = \"Example/model\"\nrevision = \"main\"\n";
    let model = source_result(body).unwrap();
    assert_eq!(model.source.kind, ModelSourceKind::Modelscope);
}

#[test]
fn model_source_huggingface_rejects_missing_or_invalid_fields() {
    let issues = expect_issues(source_result("kind = \"huggingface\"\n"));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "source.repo", "required");
    let issues = expect_issues(source_result("kind = \"huggingface\"\nrepo = \"   \"\n"));
    assert_issue(&issues, "source.repo", "blank");
    let body = "kind = \"huggingface\"\nrepo = \"Example/model-gguf\"\nrevision = \"\"\nendpoint = \" \"\ninclude = [\"\"]\nexclude = [\"  \"]\n";
    let issues = expect_issues(source_result(body));
    assert_issue(&issues, "source.revision", "blank");
    assert_issue(&issues, "source.endpoint", "blank");
    assert_issue(&issues, "source.include[0]", "blank");
    assert_issue(&issues, "source.exclude[0]", "blank");
    let body = "kind = \"huggingface\"\nrepo = \"Example/model-gguf\"\npath = \"weights/model.gguf\"\nurl = \"https://example.com/model.gguf\"\nsha256 = \"abc\"\n";
    let issues = expect_issues(source_result(body));
    assert_issue(&issues, "source.path", "not allowed");
    assert_issue(&issues, "source.url", "not allowed");
    assert_issue(&issues, "source.sha256", "not allowed");
}

#[test]
fn model_source_local_rules() {
    let model = source_result("kind = \"local\"\npath = \"weights/model.gguf\"\n").unwrap();
    assert_eq!(model.source.kind, ModelSourceKind::Local);
    assert_eq!(model.source.path.as_deref(), Some("weights/model.gguf"));
    let issues = expect_issues(source_result("kind = \"local\"\n"));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "source.path", "required");
    let issues = expect_issues(source_result("kind = \"local\"\npath = \"  \"\n"));
    assert_issue(&issues, "source.path", "blank");
    let body = "kind = \"local\"\npath = \"weights/model.gguf\"\nrepo = \"Example/model\"\nrevision = \"main\"\nendpoint = \"https://example.com\"\ninclude = [\"a.gguf\"]\nexclude = [\"b.gguf\"]\nurl = \"https://example.com/model.gguf\"\nsha256 = \"abc\"\n";
    let issues = expect_issues(source_result(body));
    for path in [
        "source.repo",
        "source.revision",
        "source.endpoint",
        "source.include",
        "source.exclude",
        "source.url",
        "source.sha256",
    ] {
        assert_issue(&issues, path, "not allowed");
    }
}

#[test]
fn model_source_url_rules() {
    let lower = "0".repeat(64);
    let mixed = "aB".repeat(32);
    for sha in [&lower, &mixed] {
        let body = format!(
            "kind = \"url\"\nurl = \"https://example.com/model.gguf\"\nsha256 = \"{sha}\"\n"
        );
        let model = source_result(&body).unwrap();
        assert_eq!(model.source.kind, ModelSourceKind::Url);
        assert_eq!(model.source.sha256.as_deref(), Some(sha.as_str()));
    }
    let model =
        source_result("kind = \"url\"\nurl = \"https://example.com/model.gguf\"\n").unwrap();
    assert_eq!(model.source.sha256, None);
    let issues = expect_issues(source_result("kind = \"url\"\n"));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "source.url", "required");
    let issues = expect_issues(source_result("kind = \"url\"\nurl = \"   \"\n"));
    assert_issue(&issues, "source.url", "blank");
    let short = "0".repeat(63);
    for bad in ["abc", short.as_str()] {
        let body = format!(
            "kind = \"url\"\nurl = \"https://example.com/model.gguf\"\nsha256 = \"{bad}\"\n"
        );
        let issues = expect_issues(source_result(&body));
        assert_eq!(issues.len(), 1);
        assert_issue(&issues, "source.sha256", "64 hexadecimal");
    }
    let body = "kind = \"url\"\nurl = \"https://example.com/model.gguf\"\nrepo = \"Example/model\"\nrevision = \"main\"\nendpoint = \"https://example.com\"\ninclude = [\"a.gguf\"]\nexclude = [\"b.gguf\"]\npath = \"weights/model.gguf\"\n";
    let issues = expect_issues(source_result(body));
    for path in [
        "source.repo",
        "source.revision",
        "source.endpoint",
        "source.include",
        "source.exclude",
        "source.path",
    ] {
        assert_issue(&issues, path, "not allowed");
    }
}

#[test]
fn model_source_rejects_unknown_fields_for_every_kind() {
    let cases = [
        "kind = \"huggingface\"\nrepo = \"Example/model\"\nbogus = 1\n",
        "kind = \"modelscope\"\nrepo = \"Example/model\"\nbogus = 1\n",
        "kind = \"local\"\npath = \"weights/model.gguf\"\nbogus = 1\n",
        "kind = \"url\"\nurl = \"https://example.com/model.gguf\"\nbogus = 1\n",
    ];
    for case in cases {
        let message = expect_parse_error(source_result(case));
        assert!(message.contains("bogus"), "unexpected message: {message}");
    }
}

#[test]
fn model_source_rejects_unknown_kind() {
    let message = expect_parse_error(source_result("kind = \"s3\"\nrepo = \"Example/model\"\n"));
    assert!(message.contains("s3"), "unexpected message: {message}");
}
