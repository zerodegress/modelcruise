use modelcruise_core::config::ConfigError;
use modelcruise_core::config::ValidationIssue;
use modelcruise_core::config::parse_toml;
use modelcruise_core::engine::ConfigTemplate;
use modelcruise_core::engine::DriverLifecycle;
use modelcruise_core::engine::EngineDefinition;
use modelcruise_core::engine::ParamType;
use modelcruise_core::engine::Protocol;
use modelcruise_core::engine::VersionSchemeName;
use modelcruise_core::model::Task;
use toml::Value;

const VALID_ENGINE: &str = r#"
schema = 1
name = "llama.cpp"
description = "llama.cpp server (GGUF)"
tasks = ["chat", "embedding"]
protocol = "openai-http"
version_scheme = "llama-build"
prefer = ["cuda", "rocm", "metal", "cpu"]

[exec]
command = ["{engine.bin}", "-m", "{model.primary}", "--host", "{host}", "--port", "{port}"]
args = []

[params.ctx_size]
type = "integer"
default = 4096
min = 512
flag = "--ctx-size"

[params.n_gpu_layers]
type = "integer"
default = 999
flag = "-ngl"

[lifecycle]
ready_path = "/health"
ready_timeout_secs = 120
shutdown_grace_secs = 10
max_in_flight = 1

[resources]
min_vram = "4GiB"
"#;

const READY_PATH_MESSAGE: &str = "must be an absolute HTTP path starting with a single `/` without backslashes or control characters";

fn engine_with_tables(tables: &str) -> Result<EngineDefinition, ConfigError> {
    let input = format!(
        "schema = 1\nname = \"llama.cpp\"\ntasks = [\"chat\"]\nprotocol = \"openai-http\"\n\n[exec]\ncommand = [\"llama-server\"]\n{tables}"
    );
    parse_toml(&input)
}

fn engine_with_top(top: &str, tables: &str) -> Result<EngineDefinition, ConfigError> {
    let input = format!(
        "schema = 1\nname = \"llama.cpp\"\ntasks = [\"chat\"]\nprotocol = \"openai-http\"\n{top}\n[exec]\ncommand = [\"llama-server\"]\n{tables}"
    );
    parse_toml(&input)
}

fn engine_with_param(spec: &str) -> Result<EngineDefinition, ConfigError> {
    let tables = format!("\n[params.ctx]\n{spec}\n");
    engine_with_tables(&tables)
}

fn expect_issues<T: std::fmt::Debug>(result: Result<T, ConfigError>) -> Vec<ValidationIssue> {
    match result {
        Err(ConfigError::Validation(issues)) => issues,
        other => panic!("expected validation error, got {other:?}"),
    }
}

fn expect_parse_error<T: std::fmt::Debug>(result: Result<T, ConfigError>) -> String {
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
fn valid_engine_fixture_parses() {
    let engine = parse_toml::<EngineDefinition>(VALID_ENGINE).unwrap();
    assert_eq!(engine.schema, 1);
    assert_eq!(engine.name, "llama.cpp");
    assert_eq!(
        engine.description.as_deref(),
        Some("llama.cpp server (GGUF)")
    );
    assert_eq!(engine.tasks.len(), 2);
    assert_eq!(engine.tasks[0], Task::Chat);
    assert_eq!(engine.tasks[1], Task::Embedding);
    assert_eq!(engine.protocol, Protocol::OpenaiHttp);
    assert_eq!(engine.version_scheme, VersionSchemeName::LlamaBuild);
    assert_eq!(engine.prefer.len(), 4);
    assert_eq!(engine.prefer[0], "cuda");
    assert_eq!(engine.prefer[3], "cpu");
    assert_eq!(engine.driver, None);
    assert_eq!(engine.exec.command.len(), 7);
    assert_eq!(engine.exec.command[0], "{engine.bin}");
    assert_eq!(engine.exec.command[6], "{port}");
    assert!(engine.exec.args.is_empty());
    assert!(engine.exec.env.is_empty());
    assert_eq!(engine.params.len(), 2);
    let ctx = &engine.params["ctx_size"];
    assert_eq!(ctx.r#type, ParamType::Integer);
    assert_eq!(ctx.default, Some(Value::Integer(4096)));
    assert_eq!(ctx.min, Some(512));
    assert_eq!(ctx.max, None);
    assert_eq!(ctx.values, None);
    assert_eq!(ctx.flag.as_deref(), Some("--ctx-size"));
    let layers = &engine.params["n_gpu_layers"];
    assert_eq!(layers.default, Some(Value::Integer(999)));
    assert_eq!(layers.flag.as_deref(), Some("-ngl"));
    assert_eq!(engine.lifecycle.ready_path.as_deref(), Some("/health"));
    assert_eq!(engine.lifecycle.ready_timeout_secs, Some(120));
    assert_eq!(engine.lifecycle.shutdown_grace_secs, Some(10));
    assert_eq!(engine.lifecycle.max_in_flight, Some(1));
    assert_eq!(engine.resources.min_vram.as_deref(), Some("4GiB"));
    assert_eq!(engine.resources.gpu, None);
    assert_eq!(engine.template, None);
}

#[test]
fn minimal_engine_uses_defaults() {
    let input = "schema = 1\nname = \"example\"\ntasks = [\"chat\"]\nprotocol = \"cli\"\n\n[exec]\ncommand = [\"example-bin\"]\n";
    let engine = parse_toml::<EngineDefinition>(input).unwrap();
    assert_eq!(engine.description, None);
    assert_eq!(engine.protocol, Protocol::Cli);
    assert_eq!(engine.version_scheme, VersionSchemeName::Semver);
    assert!(engine.prefer.is_empty());
    assert_eq!(engine.driver, None);
    assert_eq!(engine.exec.command.len(), 1);
    assert_eq!(engine.exec.command[0], "example-bin");
    assert!(engine.exec.args.is_empty());
    assert!(engine.exec.env.is_empty());
    assert!(engine.params.is_empty());
    assert_eq!(engine.lifecycle.ready_path, None);
    assert_eq!(engine.lifecycle.ready_timeout_secs, None);
    assert_eq!(engine.lifecycle.shutdown_grace_secs, None);
    assert_eq!(engine.lifecycle.max_in_flight, None);
    assert_eq!(engine.lifecycle.idle_timeout_secs, None);
    assert_eq!(engine.lifecycle.job_retention_secs, None);
    assert_eq!(engine.resources.gpu, None);
    assert_eq!(engine.resources.min_vram, None);
    assert_eq!(engine.template, None);
}

#[test]
fn engine_schema_must_be_one() {
    let input = "schema = 2\nname = \"example\"\ntasks = [\"chat\"]\nprotocol = \"cli\"\n\n[exec]\ncommand = [\"bin\"]\n";
    let issues = expect_issues(parse_toml::<EngineDefinition>(input));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "schema", "must be 1");
}

#[test]
fn engine_accepts_every_protocol_value() {
    let cases = [
        ("openai-http", Protocol::OpenaiHttp),
        ("systemone-http", Protocol::SystemoneHttp),
        ("comfyui-http", Protocol::ComfyuiHttp),
        ("sdcpp-http", Protocol::SdcppHttp),
        ("cli", Protocol::Cli),
    ];
    for (raw, expected) in cases {
        let input = format!(
            "schema = 1\nname = \"example\"\ntasks = [\"chat\"]\nprotocol = \"{raw}\"\n\n[exec]\ncommand = [\"bin\"]\n"
        );
        let engine = parse_toml::<EngineDefinition>(&input).unwrap();
        assert_eq!(engine.protocol, expected);
    }
    let input = "schema = 1\nname = \"example\"\ntasks = [\"chat\"]\nprotocol = \"grpc\"\n\n[exec]\ncommand = [\"bin\"]\n";
    let message = expect_parse_error(parse_toml::<EngineDefinition>(input));
    assert!(message.contains("grpc"), "unexpected message: {message}");
}

#[test]
fn engine_accepts_every_version_scheme_value() {
    let engine = engine_with_top("version_scheme = \"semver\"", "").unwrap();
    assert_eq!(engine.version_scheme, VersionSchemeName::Semver);
    let engine = engine_with_top("version_scheme = \"llama-build\"", "").unwrap();
    assert_eq!(engine.version_scheme, VersionSchemeName::LlamaBuild);
    let message = expect_parse_error(engine_with_top("version_scheme = \"calver\"", ""));
    assert!(message.contains("calver"), "unexpected message: {message}");
}

#[test]
fn engine_rejects_unknown_fields_in_every_table() {
    let message = expect_parse_error(engine_with_top("bogus = 1", ""));
    assert!(message.contains("bogus"), "unexpected message: {message}");
    let input = "schema = 1\nname = \"example\"\ntasks = [\"chat\"]\nprotocol = \"cli\"\n\n[exec]\ncommand = [\"bin\"]\nbogus = 1\n";
    let message = expect_parse_error(parse_toml::<EngineDefinition>(input));
    assert!(message.contains("bogus"), "unexpected message: {message}");
    for section in ["driver", "lifecycle", "resources", "template"] {
        let tables = format!("\n[{section}]\nbogus = 1\n");
        let message = expect_parse_error(engine_with_tables(&tables));
        assert!(message.contains("bogus"), "unexpected message: {message}");
    }
    let message = expect_parse_error(engine_with_param("type = \"integer\"\nbogus = 1"));
    assert!(message.contains("bogus"), "unexpected message: {message}");
}

#[test]
fn engine_name_tasks_and_description_are_validated() {
    let input = "schema = 1\nname = \"Bad Name\"\ntasks = []\nprotocol = \"cli\"\n\n[exec]\ncommand = [\"bin\"]\n";
    let issues = expect_issues(parse_toml::<EngineDefinition>(input));
    assert_eq!(issues.len(), 2);
    assert_issue(&issues, "name", "identifier");
    assert_issue(&issues, "tasks", "empty");
    let input = "schema = 1\nname = \"example\"\ntasks = [\"chat\", \"chat\"]\nprotocol = \"cli\"\n\n[exec]\ncommand = [\"bin\"]\n";
    let issues = expect_issues(parse_toml::<EngineDefinition>(input));
    assert_issue(&issues, "tasks[1]", "duplicate");
    let issues = expect_issues(engine_with_top("description = \"   \"", ""));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "description", "blank");
    let message = expect_parse_error(engine_with_top("description = 1", ""));
    assert!(!message.is_empty());
}

#[test]
fn prefer_list_is_validated() {
    let engine = engine_with_top("prefer = [\"cuda\", \"cpu\"]", "").unwrap();
    assert_eq!(engine.prefer.len(), 2);
    assert_eq!(engine.prefer[1], "cpu");
    let issues = expect_issues(engine_with_top(
        "prefer = [\"Bad\", \"cuda\", \"cuda\"]",
        "",
    ));
    assert_eq!(issues.len(), 2);
    assert_issue(&issues, "prefer[0]", "identifier");
    assert_issue(&issues, "prefer[2]", "duplicate");
}

#[test]
fn driver_requirement_is_validated() {
    let tables = "\n[driver]\nname = \"polystrata-go\"\nversion = \">=0.4, <0.6\"\n";
    let engine = engine_with_tables(tables).unwrap();
    let driver = engine.driver.unwrap();
    assert_eq!(driver.name, "polystrata-go");
    assert_eq!(driver.version.as_deref(), Some(">=0.4, <0.6"));
    let engine = engine_with_tables("\n[driver]\nname = \"polystrata-go\"\n").unwrap();
    assert_eq!(engine.driver.unwrap().version, None);
    let issues = expect_issues(engine_with_tables("\n[driver]\nname = \"Bad!\"\n"));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "driver.name", "identifier");
    let issues = expect_issues(engine_with_tables(
        "\n[driver]\nname = \"polystrata-go\"\nversion = \"not a requirement\"\n",
    ));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "driver.version", "semver");
    let issues = expect_issues(engine_with_tables(
        "\n[driver]\nname = \"polystrata-go\"\nversion = \"  \"\n",
    ));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "driver.version", "semver");
}

#[test]
fn exec_config_is_validated() {
    let input = "schema = 1\nname = \"example\"\ntasks = [\"chat\"]\nprotocol = \"cli\"\n";
    let message = expect_parse_error(parse_toml::<EngineDefinition>(input));
    assert!(message.contains("exec"), "unexpected message: {message}");
    let input = "schema = 1\nname = \"example\"\ntasks = [\"chat\"]\nprotocol = \"cli\"\n\n[exec]\ncommand = []\n";
    let issues = expect_issues(parse_toml::<EngineDefinition>(input));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "exec.command", "empty");
    let input = "schema = 1\nname = \"example\"\ntasks = [\"chat\"]\nprotocol = \"cli\"\n\n[exec]\ncommand = [\"ok\", \"  \"]\nargs = [\"ok\", \"\"]\n";
    let issues = expect_issues(parse_toml::<EngineDefinition>(input));
    assert_eq!(issues.len(), 2);
    assert_issue(&issues, "exec.command[1]", "blank");
    assert_issue(&issues, "exec.args[1]", "blank");
    let engine = engine_with_tables("").unwrap();
    assert!(engine.exec.args.is_empty());
    assert!(engine.exec.env.is_empty());
}

#[test]
fn exec_env_parses_validates_and_omits_empty() {
    let tables =
        "\n[exec.env]\nCUDA_VISIBLE_DEVICES = \"0\"\nEMPTY_VALUE = \"\"\n_PREFIX_2 = \"ok\"\n";
    let engine = engine_with_tables(tables).unwrap();
    assert_eq!(engine.exec.env["CUDA_VISIBLE_DEVICES"], "0");
    assert_eq!(engine.exec.env["EMPTY_VALUE"], "");
    assert_eq!(engine.exec.env["_PREFIX_2"], "ok");
    let encoded = serde_json::to_value(&engine.exec).unwrap();
    assert_eq!(encoded["env"]["CUDA_VISIBLE_DEVICES"], "0");

    let empty = engine_with_tables("").unwrap();
    let encoded = serde_json::to_value(&empty.exec).unwrap();
    assert!(encoded.get("env").is_none());

    let issues = expect_issues(engine_with_tables(
        "\n[exec.env]\n\"1BAD\" = \"x\"\n\"BAD-KEY\" = \"y\"\n\"A=B\" = \"z\"\nGOOD = \"a\\u0000b\"\n",
    ));
    assert_eq!(issues.len(), 4);
    assert_issue(&issues, "exec.env.1BAD", "environment variable name");
    assert_issue(&issues, "exec.env.BAD-KEY", "environment variable name");
    assert_issue(&issues, "exec.env.A=B", "environment variable name");
    assert_issue(&issues, "exec.env.GOOD", "NUL");
}

#[test]
fn params_accept_every_type_with_matching_default() {
    let engine =
        engine_with_param("type = \"integer\"\ndefault = 1\nmin = 0\nmax = 2\nflag = \"--ctx\"")
            .unwrap();
    let ctx = &engine.params["ctx"];
    assert_eq!(ctx.r#type, ParamType::Integer);
    assert_eq!(ctx.min, Some(0));
    assert_eq!(ctx.max, Some(2));
    let engine = engine_with_param("type = \"string\"\ndefault = \"abc\"").unwrap();
    assert_eq!(
        engine.params["ctx"].default,
        Some(Value::String("abc".to_string()))
    );
    let engine = engine_with_param("type = \"path\"\ndefault = \"/tmp/example\"").unwrap();
    assert_eq!(engine.params["ctx"].r#type, ParamType::Path);
    let engine = engine_with_param("type = \"boolean\"\ndefault = true").unwrap();
    assert_eq!(engine.params["ctx"].default, Some(Value::Boolean(true)));
    let engine =
        engine_with_param("type = \"enum\"\nvalues = [\"a\", \"b\"]\ndefault = \"a\"").unwrap();
    assert_eq!(engine.params["ctx"].values.as_ref().unwrap().len(), 2);
    let engine = engine_with_param("type = \"list\"\ndefault = [\"a\", \"b\"]").unwrap();
    assert_eq!(engine.params["ctx"].r#type, ParamType::List);
}

#[test]
fn param_names_must_be_identifiers() {
    let tables = "\n[params.Bad]\ntype = \"integer\"\n";
    let issues = expect_issues(engine_with_tables(tables));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "params.Bad", "identifier");
}

#[test]
fn integer_params_reject_bad_defaults_and_bounds() {
    let issues = expect_issues(engine_with_param("type = \"integer\"\ndefault = \"4096\""));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "params.ctx.default", "integer");
    let issues = expect_issues(engine_with_param("type = \"integer\"\ndefault = 4096.0"));
    assert_issue(&issues, "params.ctx.default", "integer");
    let issues = expect_issues(engine_with_param("type = \"integer\"\nmin = 10\nmax = 5"));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "params.ctx.min", "less than or equal");
    let issues = expect_issues(engine_with_param("type = \"string\"\nmin = 1\nmax = 2"));
    assert_eq!(issues.len(), 2);
    assert_issue(&issues, "params.ctx.min", "integer");
    assert_issue(&issues, "params.ctx.max", "integer");
}

#[test]
fn enum_params_require_unique_non_empty_values() {
    let issues = expect_issues(engine_with_param("type = \"enum\""));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "params.ctx.values", "non-empty");
    let issues = expect_issues(engine_with_param("type = \"enum\"\nvalues = []"));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "params.ctx.values", "non-empty");
    let issues = expect_issues(engine_with_param(
        "type = \"enum\"\nvalues = [\"a\", \"a\"]",
    ));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "params.ctx.values[1]", "duplicate");
    let issues = expect_issues(engine_with_param("type = \"enum\"\nvalues = [\"\", \"a\"]"));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "params.ctx.values[0]", "blank");
    let issues = expect_issues(engine_with_param(
        "type = \"enum\"\nvalues = [\"a\", \"b\"]\ndefault = \"c\"",
    ));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "params.ctx.default", "values");
    let issues = expect_issues(engine_with_param(
        "type = \"enum\"\nvalues = [\"a\", \"b\"]\ndefault = 1",
    ));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "params.ctx.default", "values");
}

#[test]
fn non_enum_params_must_not_provide_values() {
    let issues = expect_issues(engine_with_param("type = \"string\"\nvalues = [\"a\"]"));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "params.ctx.values", "enum");
}

#[test]
fn param_defaults_must_match_type() {
    let cases = [
        ("type = \"string\"\ndefault = 1", "string"),
        ("type = \"path\"\ndefault = true", "path"),
        ("type = \"boolean\"\ndefault = \"true\"", "boolean"),
        ("type = \"list\"\ndefault = \"a\"", "array"),
    ];
    for (spec, needle) in cases {
        let issues = expect_issues(engine_with_param(spec));
        assert_eq!(issues.len(), 1, "spec: {spec}");
        assert_issue(&issues, "params.ctx.default", needle);
    }
}

#[test]
fn param_flag_must_not_be_blank() {
    let issues = expect_issues(engine_with_param("type = \"integer\"\nflag = \"  \""));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "params.ctx.flag", "blank");
}

#[test]
fn param_rejects_unknown_type_and_unknown_field() {
    let message = expect_parse_error(engine_with_param("type = \"float\""));
    assert!(message.contains("float"), "unexpected message: {message}");
    let message = expect_parse_error(engine_with_param("type = \"integer\"\nextra = 1"));
    assert!(message.contains("extra"), "unexpected message: {message}");
}

#[test]
fn lifecycle_values_must_be_positive_and_non_blank() {
    let issues = expect_issues(engine_with_tables("\n[lifecycle]\nready_path = \"\"\n"));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "lifecycle.ready_path", "blank");
    let tables =
        "\n[lifecycle]\nready_timeout_secs = 0\nshutdown_grace_secs = 0\nmax_in_flight = 0\n";
    let issues = expect_issues(engine_with_tables(tables));
    assert_eq!(issues.len(), 3);
    assert_issue(&issues, "lifecycle.ready_timeout_secs", "greater than 0");
    assert_issue(&issues, "lifecycle.shutdown_grace_secs", "greater than 0");
    assert_issue(&issues, "lifecycle.max_in_flight", "greater than 0");
    let message = expect_parse_error(engine_with_tables(
        "\n[lifecycle]\nready_timeout_secs = -1\n",
    ));
    assert!(!message.is_empty());
}

#[test]
fn lifecycle_ready_path_must_be_an_absolute_http_path() {
    let engine = engine_with_tables("\n[lifecycle]\nready_path = \"/health\"\n").unwrap();
    assert_eq!(engine.lifecycle.ready_path.as_deref(), Some("/health"));
    let engine =
        engine_with_tables("\n[lifecycle]\nready_path = \"/v1/health?verbose=1\"\n").unwrap();
    assert_eq!(
        engine.lifecycle.ready_path.as_deref(),
        Some("/v1/health?verbose=1")
    );
    for ready_path in [
        "@attacker.example/health",
        "//attacker.example/health",
        "health",
        "/a\\b",
    ] {
        let tables = format!("\n[lifecycle]\nready_path = '{ready_path}'\n");
        let issues = expect_issues(engine_with_tables(&tables));
        assert_exact_issue(&issues, "lifecycle.ready_path", READY_PATH_MESSAGE);
    }
    let issues = expect_issues(engine_with_tables(
        "\n[lifecycle]\nready_path = \"/health\\n\"\n",
    ));
    assert_exact_issue(&issues, "lifecycle.ready_path", READY_PATH_MESSAGE);

    let lifecycle = parse_toml::<DriverLifecycle>("ready_path = \"/health\"\n").unwrap();
    assert_eq!(lifecycle.ready_path.as_deref(), Some("/health"));
    let lifecycle =
        parse_toml::<DriverLifecycle>("ready_path = \"/v1/health?verbose=1\"\n").unwrap();
    assert_eq!(
        lifecycle.ready_path.as_deref(),
        Some("/v1/health?verbose=1")
    );
    for ready_path in [
        "@attacker.example/health",
        "//attacker.example/health",
        "health",
        "/a\\b",
    ] {
        let input = format!("ready_path = '{ready_path}'\n");
        let issues = expect_issues(parse_toml::<DriverLifecycle>(&input));
        assert_exact_issue(&issues, "ready_path", READY_PATH_MESSAGE);
    }
    let issues = expect_issues(parse_toml::<DriverLifecycle>(
        "ready_path = \"/health\\n\"\n",
    ));
    assert_exact_issue(&issues, "ready_path", READY_PATH_MESSAGE);
}

#[test]
fn lifecycle_idle_timeout_secs_parses_and_validates() {
    let engine = engine_with_tables("\n[lifecycle]\nidle_timeout_secs = 30\n").unwrap();
    assert_eq!(engine.lifecycle.idle_timeout_secs, Some(30));
    let issues = expect_issues(engine_with_tables("\n[lifecycle]\nidle_timeout_secs = 0\n"));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "lifecycle.idle_timeout_secs", "greater than 0");
    let message = expect_parse_error(engine_with_tables(
        "\n[lifecycle]\nidle_timeout_secs = -1\n",
    ));
    assert!(!message.is_empty());
}

#[test]
fn lifecycle_idle_timeout_secs_serialization_omits_none_and_writes_some() {
    let without = engine_with_tables("").unwrap();
    let value = serde_json::to_value(&without.lifecycle).unwrap();
    assert!(value.get("idle_timeout_secs").is_none());
    let with = engine_with_tables("\n[lifecycle]\nidle_timeout_secs = 30\n").unwrap();
    let value = serde_json::to_value(&with.lifecycle).unwrap();
    assert_eq!(value["idle_timeout_secs"], serde_json::json!(30));
}

#[test]
fn lifecycle_job_retention_secs_parses_and_validates() {
    let engine = engine_with_tables("\n[lifecycle]\njob_retention_secs = 120\n").unwrap();
    assert_eq!(engine.lifecycle.job_retention_secs, Some(120));
    let issues = expect_issues(engine_with_tables(
        "\n[lifecycle]\njob_retention_secs = 0\n",
    ));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "lifecycle.job_retention_secs", "greater than 0");
    let message = expect_parse_error(engine_with_tables(
        "\n[lifecycle]\njob_retention_secs = -1\n",
    ));
    assert!(!message.is_empty());
    let without = engine_with_tables("").unwrap();
    let value = serde_json::to_value(&without.lifecycle).unwrap();
    assert!(value.get("job_retention_secs").is_none());
    let with = engine_with_tables("\n[lifecycle]\njob_retention_secs = 120\n").unwrap();
    let value = serde_json::to_value(&with.lifecycle).unwrap();
    assert_eq!(value["job_retention_secs"], serde_json::json!(120));
}

#[test]
fn engine_resources_min_vram_is_validated() {
    let issues = expect_issues(engine_with_tables("\n[resources]\nmin_vram = \"  \"\n"));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "resources.min_vram", "blank");
}

#[test]
fn config_template_accepts_valid_paths_and_targets() {
    let cases = [
        ("a/b.j2", "driver.toml"),
        ("template.j2", "config_1.yaml"),
        ("templates/chat/config.j2", "valid-name_1"),
    ];
    for (file, target) in cases {
        let input = format!("file = \"{file}\"\ntarget = \"{target}\"\n");
        let template = parse_toml::<ConfigTemplate>(&input).unwrap();
        assert_eq!(template.file, file);
        assert_eq!(template.target, target);
    }
}

#[test]
fn config_template_rejects_invalid_file_paths() {
    let cases = [
        ("file = \"\"\ntarget = \"ok.toml\"\n", "empty"),
        ("file = \"   \"\ntarget = \"ok.toml\"\n", "empty"),
        ("file = \"../x\"\ntarget = \"ok.toml\"\n", "segment"),
        ("file = \"./x\"\ntarget = \"ok.toml\"\n", "segment"),
        ("file = \"a/./b\"\ntarget = \"ok.toml\"\n", "segment"),
        ("file = \"a/../b\"\ntarget = \"ok.toml\"\n", "segment"),
        ("file = \"/x\"\ntarget = \"ok.toml\"\n", "relative"),
        ("file = \"a//b\"\ntarget = \"ok.toml\"\n", "segment"),
        ("file = \"a/\"\ntarget = \"ok.toml\"\n", "segment"),
        ("file = \"a/..\"\ntarget = \"ok.toml\"\n", "segment"),
        ("file = \"C:/x\"\ntarget = \"ok.toml\"\n", "drive"),
        ("file = \"c:x\"\ntarget = \"ok.toml\"\n", "drive"),
        (
            r#"file = 'a\b'
target = "ok.toml"
"#,
            "backslash",
        ),
        (
            r#"file = "a\u0000b"
target = "ok.toml"
"#,
            "NUL",
        ),
    ];
    for (case, needle) in cases {
        let issues = expect_issues(parse_toml::<ConfigTemplate>(case));
        assert_eq!(issues.len(), 1, "case: {case}");
        assert_issue(&issues, "file", needle);
    }
}

#[test]
fn config_template_rejects_invalid_targets() {
    for target in ["", "../x", "a/b", "Driver.toml", "has space", "-leading"] {
        let input = format!("file = \"a/b.j2\"\ntarget = \"{target}\"\n");
        let issues = expect_issues(parse_toml::<ConfigTemplate>(&input));
        assert_eq!(issues.len(), 1, "target: {target}");
        assert_issue(&issues, "target", "identifier");
    }
}

#[test]
fn config_template_roundtrips_and_rejects_unknown_fields() {
    let input = "file = \"templates/chat.j2\"\ntarget = \"driver.toml\"\n";
    let template = parse_toml::<ConfigTemplate>(input).unwrap();
    let encoded = toml::to_string(&template).unwrap();
    let decoded = parse_toml::<ConfigTemplate>(&encoded).unwrap();
    assert_eq!(decoded, template);
    let message = expect_parse_error(parse_toml::<ConfigTemplate>(
        "file = \"a.j2\"\ntarget = \"ok.toml\"\nbogus = 1\n",
    ));
    assert!(message.contains("bogus"), "unexpected message: {message}");
    let message = expect_parse_error(parse_toml::<ConfigTemplate>("file = \"a.j2\"\n"));
    assert!(message.contains("target"), "unexpected message: {message}");
}

#[test]
fn driver_lifecycle_values_are_validated() {
    let input = "ready_path = \"/health\"\nready_timeout_secs = 30\nshutdown_grace_secs = 5\n";
    let lifecycle = parse_toml::<DriverLifecycle>(input).unwrap();
    assert_eq!(lifecycle.ready_path.as_deref(), Some("/health"));
    assert_eq!(lifecycle.ready_timeout_secs, Some(30));
    assert_eq!(lifecycle.shutdown_grace_secs, Some(5));
    let default = parse_toml::<DriverLifecycle>("").unwrap();
    assert_eq!(default, DriverLifecycle::default());
    let issues = expect_issues(parse_toml::<DriverLifecycle>("ready_path = \"  \"\n"));
    assert_eq!(issues.len(), 1);
    assert_issue(&issues, "ready_path", "blank");
    let issues = expect_issues(parse_toml::<DriverLifecycle>(
        "ready_timeout_secs = 0\nshutdown_grace_secs = 0\n",
    ));
    assert_eq!(issues.len(), 2);
    assert_issue(&issues, "ready_timeout_secs", "greater than 0");
    assert_issue(&issues, "shutdown_grace_secs", "greater than 0");
    let message = expect_parse_error(parse_toml::<DriverLifecycle>("bogus = 1\n"));
    assert!(message.contains("bogus"), "unexpected message: {message}");
}

#[test]
fn engine_template_parses_and_validates() {
    let tables = "\n[template]\nfile = \"templates/chat.j2\"\ntarget = \"driver.toml\"\n";
    let engine = engine_with_tables(tables).unwrap();
    assert_eq!(
        engine.template,
        Some(ConfigTemplate {
            file: "templates/chat.j2".to_string(),
            target: "driver.toml".to_string(),
        })
    );
    let issues = expect_issues(engine_with_tables(
        "\n[template]\nfile = \"../bad.j2\"\ntarget = \"Bad Target\"\n",
    ));
    assert_eq!(issues.len(), 2);
    assert_issue(&issues, "template.file", "segment");
    assert_issue(&issues, "template.target", "identifier");
    let message = expect_parse_error(engine_with_tables("\n[template]\nfile = \"a.j2\"\n"));
    assert!(message.contains("target"), "unexpected message: {message}");
}

#[test]
fn engine_template_serialization_roundtrips_and_omits_none() {
    let with_template = engine_with_tables(
        "\n[template]\nfile = \"templates/chat.j2\"\ntarget = \"driver.toml\"\n",
    )
    .unwrap();
    let encoded = toml::to_string(&with_template).unwrap();
    assert!(
        encoded.contains("template"),
        "unexpected encoding: {encoded}"
    );
    let decoded = parse_toml::<EngineDefinition>(&encoded).unwrap();
    assert_eq!(decoded, with_template);

    let without_template = engine_with_tables("").unwrap();
    assert_eq!(without_template.template, None);
    let encoded = toml::to_string(&without_template).unwrap();
    assert!(
        !encoded.contains("template"),
        "unexpected encoding: {encoded}"
    );
    let decoded = parse_toml::<EngineDefinition>(&encoded).unwrap();
    assert_eq!(decoded, without_template);
    let value = serde_json::to_value(&without_template).unwrap();
    assert!(value.get("template").is_none());
}

#[test]
fn protocol_as_str_matches_contract_names() {
    let cases = [
        (Protocol::OpenaiHttp, "openai-http"),
        (Protocol::SystemoneHttp, "systemone-http"),
        (Protocol::ComfyuiHttp, "comfyui-http"),
        (Protocol::SdcppHttp, "sdcpp-http"),
        (Protocol::Cli, "cli"),
    ];
    for (protocol, expected) in cases {
        assert_eq!(protocol.as_str(), expected);
    }
}

#[test]
fn protocol_supports_task_truth_table() {
    let cases = [
        (Protocol::OpenaiHttp, Task::Chat, true),
        (Protocol::OpenaiHttp, Task::Embedding, true),
        (Protocol::OpenaiHttp, Task::Rerank, true),
        (Protocol::OpenaiHttp, Task::Decision, false),
        (Protocol::OpenaiHttp, Task::Tts, true),
        (Protocol::OpenaiHttp, Task::Asr, true),
        (Protocol::OpenaiHttp, Task::ImageGeneration, true),
        (Protocol::OpenaiHttp, Task::VideoGeneration, false),
        (Protocol::SystemoneHttp, Task::Chat, false),
        (Protocol::SystemoneHttp, Task::Embedding, false),
        (Protocol::SystemoneHttp, Task::Rerank, false),
        (Protocol::SystemoneHttp, Task::Decision, true),
        (Protocol::SystemoneHttp, Task::Tts, false),
        (Protocol::SystemoneHttp, Task::Asr, false),
        (Protocol::SystemoneHttp, Task::ImageGeneration, false),
        (Protocol::SystemoneHttp, Task::VideoGeneration, false),
        (Protocol::ComfyuiHttp, Task::Chat, false),
        (Protocol::ComfyuiHttp, Task::Embedding, false),
        (Protocol::ComfyuiHttp, Task::Rerank, false),
        (Protocol::ComfyuiHttp, Task::Decision, false),
        (Protocol::ComfyuiHttp, Task::Tts, false),
        (Protocol::ComfyuiHttp, Task::Asr, false),
        (Protocol::ComfyuiHttp, Task::ImageGeneration, true),
        (Protocol::ComfyuiHttp, Task::VideoGeneration, true),
        (Protocol::SdcppHttp, Task::Chat, false),
        (Protocol::SdcppHttp, Task::Embedding, false),
        (Protocol::SdcppHttp, Task::Rerank, false),
        (Protocol::SdcppHttp, Task::Decision, false),
        (Protocol::SdcppHttp, Task::Tts, false),
        (Protocol::SdcppHttp, Task::Asr, false),
        (Protocol::SdcppHttp, Task::ImageGeneration, true),
        (Protocol::SdcppHttp, Task::VideoGeneration, true),
        (Protocol::Cli, Task::Chat, false),
        (Protocol::Cli, Task::Embedding, false),
        (Protocol::Cli, Task::Rerank, false),
        (Protocol::Cli, Task::Decision, false),
        (Protocol::Cli, Task::Tts, false),
        (Protocol::Cli, Task::Asr, false),
        (Protocol::Cli, Task::ImageGeneration, false),
        (Protocol::Cli, Task::VideoGeneration, false),
    ];
    for (protocol, task, expected) in cases {
        assert_eq!(protocol.supports(task), expected, "{protocol:?} {task:?}");
    }
}
