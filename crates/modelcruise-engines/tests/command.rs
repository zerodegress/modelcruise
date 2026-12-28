use std::collections::BTreeMap;
use std::path::Path;
use std::path::PathBuf;

use modelcruise_core::config::parse_toml;
use modelcruise_core::engine::EngineDefinition;
use modelcruise_core::engine::ExecConfig;
use modelcruise_core::engine::LifecycleConfig;
use modelcruise_core::engine::ParamSpec;
use modelcruise_core::engine::ParamType;
use modelcruise_core::engine::Protocol;
use modelcruise_core::engine::VersionSchemeName;
use modelcruise_core::model::ResourcesConfig;
use modelcruise_core::model::Task;
use modelcruise_engines::CommandInput;
use modelcruise_engines::CommandSpec;
use modelcruise_engines::DriverCommandInput;
use modelcruise_engines::DriverTemplateContext;
use modelcruise_engines::EngineError;
use modelcruise_engines::TemplateContext;
use modelcruise_engines::TemplateSource;
use modelcruise_engines::build_command;
use modelcruise_engines::build_driver_command;
use modelcruise_engines::render_template;
use toml::Value;

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

fn config(text: &str) -> BTreeMap<String, Value> {
    let value: Value = toml::from_str(text).unwrap();
    value.as_table().unwrap().clone().into_iter().collect()
}

fn spec(text: &str) -> ParamSpec {
    parse_toml::<ParamSpec>(text).unwrap()
}

fn fixture_engine(
    command: &[&str],
    args: &[&str],
    params: Vec<(&str, ParamSpec)>,
) -> EngineDefinition {
    EngineDefinition {
        schema: 1,
        name: "llama.cpp".to_string(),
        description: None,
        tasks: vec![Task::Chat],
        protocol: Protocol::OpenaiHttp,
        version_scheme: VersionSchemeName::Semver,
        prefer: Vec::new(),
        driver: None,
        exec: ExecConfig {
            command: strings(command),
            args: strings(args),
            env: BTreeMap::new(),
        },
        params: params
            .into_iter()
            .map(|(name, spec)| (name.to_string(), spec))
            .collect(),
        lifecycle: LifecycleConfig::default(),
        resources: ResourcesConfig::default(),
        template: None,
    }
}

fn run_command(
    engine: &EngineDefinition,
    config: &BTreeMap<String, Value>,
) -> Result<CommandSpec, EngineError> {
    run_command_with_config_path(engine, config, None)
}

fn run_command_with_config_path(
    engine: &EngineDefinition,
    config: &BTreeMap<String, Value>,
    config_path: Option<&Path>,
) -> Result<CommandSpec, EngineError> {
    let engine_bin = PathBuf::from("/opt/engines/llama.cpp/server");
    let model_primary = PathBuf::from("/srv/models/example/model.gguf");
    build_command(&CommandInput {
        engine,
        config,
        engine_bin: &engine_bin,
        model_primary: &model_primary,
        model_name: "example-model",
        host: "127.0.0.1",
        port: 8080,
        config_path,
    })
}

fn run_driver_command(
    entrypoint: &str,
    args: &[&str],
    config_path: Option<&Path>,
) -> Result<CommandSpec, EngineError> {
    let env = BTreeMap::new();
    run_driver_command_with_env(entrypoint, args, &env, config_path)
}

fn run_driver_command_with_env(
    entrypoint: &str,
    args: &[&str],
    env: &BTreeMap<String, String>,
    config_path: Option<&Path>,
) -> Result<CommandSpec, EngineError> {
    let entrypoint_path = PathBuf::from(entrypoint);
    let args: Vec<String> = args.iter().map(|item| item.to_string()).collect();
    let model_primary = PathBuf::from("/srv/models/example/model.gguf");
    build_driver_command(&DriverCommandInput {
        entrypoint: &entrypoint_path,
        args: &args,
        env,
        engine_host: "127.0.0.1",
        engine_port: 9000,
        host: "127.0.0.1",
        port: 8080,
        model_name: "example-model",
        model_primary: &model_primary,
        config_path,
    })
}

fn template_context<'a>(
    model_name: &'a str,
    config: &'a BTreeMap<String, Value>,
    driver: Option<DriverTemplateContext<'a>>,
) -> TemplateContext<'a> {
    TemplateContext {
        model_name,
        model_primary: Path::new("/srv/models/example/model.gguf"),
        engine_name: "llama.cpp",
        engine_host: "127.0.0.1",
        engine_port: 9000,
        driver,
        config,
    }
}

fn template_source(target: &str, content: &str) -> TemplateSource {
    TemplateSource {
        target: target.to_string(),
        content: content.to_string(),
    }
}

fn template_error(result: Result<String, EngineError>) -> EngineError {
    match result {
        Err(error @ EngineError::Template { .. }) => error,
        other => panic!("expected template error, got {other:?}"),
    }
}

fn param_error(result: Result<CommandSpec, EngineError>) -> (String, String, String) {
    match result {
        Err(EngineError::Param {
            engine,
            name,
            message,
        }) => (engine, name, message),
        other => panic!("expected parameter error, got {other:?}"),
    }
}

fn unknown_placeholder(result: Result<CommandSpec, EngineError>) -> String {
    match result {
        Err(EngineError::UnknownPlaceholder { placeholder }) => placeholder,
        other => panic!("expected unknown placeholder error, got {other:?}"),
    }
}

#[test]
fn renders_all_placeholders_in_command_and_args() {
    let engine = fixture_engine(
        &[
            "{engine.bin}",
            "-m{model.primary}",
            "--host",
            "{host}",
            "--port",
            "{port}",
            "--alias={model.name}",
            "--endpoint",
            "{host}:{port}",
            "--twice",
            "{port}/{port}",
        ],
        &[
            "--model-name",
            "{model.name}",
            "{engine.bin}",
            "{model.primary}",
        ],
        Vec::new(),
    );
    let command = run_command(&engine, &BTreeMap::new()).unwrap();
    assert_eq!(command.program, "/opt/engines/llama.cpp/server");
    assert_eq!(
        command.args,
        strings(&[
            "-m/srv/models/example/model.gguf",
            "--host",
            "127.0.0.1",
            "--port",
            "8080",
            "--alias=example-model",
            "--endpoint",
            "127.0.0.1:8080",
            "--twice",
            "8080/8080",
            "--model-name",
            "example-model",
            "/opt/engines/llama.cpp/server",
            "/srv/models/example/model.gguf",
        ])
    );
}

#[test]
fn literal_braces_are_preserved_while_known_tokens_render() {
    let engine = fixture_engine(
        &[
            "{engine.bin}",
            "{Host}",
            "{}",
            "{a-b}",
            "{a b}",
            "{9}",
            "{port",
            "{host}:{Port}",
            "{port}:{host}",
        ],
        &["}"],
        Vec::new(),
    );
    let command = run_command(&engine, &BTreeMap::new()).unwrap();
    assert_eq!(command.program, "/opt/engines/llama.cpp/server");
    assert_eq!(
        command.args,
        strings(&[
            "{Host}",
            "{}",
            "{a-b}",
            "{a b}",
            "{9}",
            "{port",
            "127.0.0.1:{Port}",
            "8080:127.0.0.1",
            "}",
        ])
    );
}

#[test]
fn unknown_placeholders_are_rejected_in_command_and_args() {
    let engine = fixture_engine(&["{engine.bin}", "--bad", "{bogus}"], &[], Vec::new());
    assert_eq!(
        unknown_placeholder(run_command(&engine, &BTreeMap::new())),
        "{bogus}"
    );
    let engine = fixture_engine(&["{engine.bin}"], &["--error", "{model.path}"], Vec::new());
    assert_eq!(
        unknown_placeholder(run_command(&engine, &BTreeMap::new())),
        "{model.path}"
    );
    let engine = fixture_engine(&["{engine.bin}", "{model}"], &[], Vec::new());
    assert_eq!(
        unknown_placeholder(run_command(&engine, &BTreeMap::new())),
        "{model}"
    );
    let engine = fixture_engine(&["{engine.bin}", "{a.b_c}"], &[], Vec::new());
    assert_eq!(
        unknown_placeholder(run_command(&engine, &BTreeMap::new())),
        "{a.b_c}"
    );
    let engine = fixture_engine(
        &["{engine.bin}"],
        &["--first", "{missing.token}", "{bogus}"],
        Vec::new(),
    );
    assert_eq!(
        unknown_placeholder(run_command(&engine, &BTreeMap::new())),
        "{missing.token}"
    );
}

#[test]
fn params_follow_param_order_with_defaults_and_overrides() {
    let engine = fixture_engine(
        &["engine-bin", "command-arg"],
        &["exec-arg-one", "exec-arg-two"],
        vec![
            (
                "zeta",
                spec("type = \"string\"\ndefault = \"z-default\"\nflag = \"--zeta\""),
            ),
            (
                "alpha",
                spec("type = \"integer\"\ndefault = 512\nmin = 256\nflag = \"--alpha\""),
            ),
            (
                "middle",
                spec("type = \"string\"\ndefault = \"m-default\"\nflag = \"--middle\""),
            ),
            (
                "unset",
                spec("type = \"integer\"\nmin = 1\nflag = \"--unset\""),
            ),
        ],
    );
    let command = run_command(&engine, &config("middle = \"m-override\"\nalpha = 1024\n")).unwrap();
    assert_eq!(command.program, "engine-bin");
    assert_eq!(
        command.args,
        strings(&[
            "command-arg",
            "exec-arg-one",
            "exec-arg-two",
            "--alpha",
            "1024",
            "--middle",
            "m-override",
            "--zeta",
            "z-default",
        ])
    );
    let defaults = run_command(&engine, &BTreeMap::new()).unwrap();
    assert_eq!(
        defaults.args,
        strings(&[
            "command-arg",
            "exec-arg-one",
            "exec-arg-two",
            "--alpha",
            "512",
            "--middle",
            "m-default",
            "--zeta",
            "z-default",
        ])
    );
}

#[test]
fn unknown_config_keys_are_rejected() {
    let engine = fixture_engine(
        &["engine-bin"],
        &[],
        vec![(
            "ctx",
            spec("type = \"integer\"\ndefault = 4096\nflag = \"--ctx\""),
        )],
    );
    let result = run_command(&engine, &config("ctx = 4096\nbogus = 1\n"));
    assert_eq!(
        param_error(result),
        (
            "llama.cpp".to_string(),
            "bogus".to_string(),
            "unknown parameter".to_string(),
        )
    );
    let engine = fixture_engine(&["engine-bin"], &[], Vec::new());
    let (engine_name, name, message) = param_error(run_command(&engine, &config("ctx = 4096\n")));
    assert_eq!(engine_name, "llama.cpp");
    assert_eq!(name, "ctx");
    assert_eq!(message, "unknown parameter");
}

#[test]
fn integer_bounds_are_inclusive() {
    let engine = fixture_engine(
        &["engine-bin"],
        &[],
        vec![(
            "ctx",
            spec("type = \"integer\"\nmin = 512\nmax = 2048\nflag = \"--ctx\""),
        )],
    );
    assert_eq!(
        run_command(&engine, &config("ctx = 512")).unwrap().args,
        strings(&["--ctx", "512"])
    );
    assert_eq!(
        run_command(&engine, &config("ctx = 2048")).unwrap().args,
        strings(&["--ctx", "2048"])
    );
    let (_, name, message) = param_error(run_command(&engine, &config("ctx = 511")));
    assert_eq!(name, "ctx");
    assert!(
        message.contains("at least 512") && message.contains("511"),
        "unexpected message: {message}"
    );
    let (_, name, message) = param_error(run_command(&engine, &config("ctx = 2049")));
    assert_eq!(name, "ctx");
    assert!(
        message.contains("at most 2048") && message.contains("2049"),
        "unexpected message: {message}"
    );
}

#[test]
fn integer_params_enforce_individual_bounds() {
    let engine = fixture_engine(
        &["engine-bin"],
        &[],
        vec![
            (
                "min_only",
                spec("type = \"integer\"\nmin = 10\nflag = \"--min\""),
            ),
            (
                "max_only",
                spec("type = \"integer\"\nmax = 20\nflag = \"--max\""),
            ),
        ],
    );
    assert_eq!(
        run_command(&engine, &config("min_only = 10")).unwrap().args,
        strings(&["--min", "10"])
    );
    assert_eq!(
        run_command(&engine, &config("max_only = 20")).unwrap().args,
        strings(&["--max", "20"])
    );
    let (_, name, message) = param_error(run_command(&engine, &config("min_only = 9")));
    assert_eq!(name, "min_only");
    assert!(
        message.contains("at least 10") && message.contains("got 9"),
        "unexpected message: {message}"
    );
    let (_, name, message) = param_error(run_command(&engine, &config("max_only = 21")));
    assert_eq!(name, "max_only");
    assert!(
        message.contains("at most 20") && message.contains("got 21"),
        "unexpected message: {message}"
    );
}

#[test]
fn default_values_are_validated_against_constraints() {
    let engine = fixture_engine(
        &["engine-bin"],
        &[],
        vec![(
            "ctx",
            spec("type = \"integer\"\ndefault = 4096\nmin = 512\nmax = 2048\nflag = \"--ctx\""),
        )],
    );
    let (engine_name, name, message) = param_error(run_command(&engine, &BTreeMap::new()));
    assert_eq!(engine_name, "llama.cpp");
    assert_eq!(name, "ctx");
    assert!(
        message.contains("at most 2048") && message.contains("4096"),
        "unexpected message: {message}"
    );
}

#[test]
fn boolean_params_emit_flag_only_when_true() {
    let engine = fixture_engine(
        &["engine-bin"],
        &[],
        vec![
            (
                "flash",
                spec("type = \"boolean\"\ndefault = false\nflag = \"--flash\""),
            ),
            (
                "jinja",
                spec("type = \"boolean\"\ndefault = true\nflag = \"--jinja\""),
            ),
        ],
    );
    assert_eq!(
        run_command(&engine, &BTreeMap::new()).unwrap().args,
        strings(&["--jinja"])
    );
    assert_eq!(
        run_command(&engine, &config("flash = true")).unwrap().args,
        strings(&["--flash", "--jinja"])
    );
    assert!(
        run_command(&engine, &config("flash = false\njinja = false"))
            .unwrap()
            .args
            .is_empty()
    );
    let (_, name, message) = param_error(run_command(&engine, &config("jinja = \"true\"")));
    assert_eq!(name, "jinja");
    assert!(
        message.contains("expected boolean") && message.contains("got string"),
        "unexpected message: {message}"
    );
}

#[test]
fn enum_params_must_match_allowed_values() {
    let engine = fixture_engine(
        &["engine-bin"],
        &[],
        vec![(
            "lora",
            spec(
                "type = \"enum\"\nvalues = [\"none\", \"low\", \"high\"]\ndefault = \"none\"\nflag = \"--lora\"",
            ),
        )],
    );
    assert_eq!(
        run_command(&engine, &BTreeMap::new()).unwrap().args,
        strings(&["--lora", "none"])
    );
    assert_eq!(
        run_command(&engine, &config("lora = \"high\""))
            .unwrap()
            .args,
        strings(&["--lora", "high"])
    );
    let (_, name, message) = param_error(run_command(&engine, &config("lora = \"medium\"")));
    assert_eq!(name, "lora");
    for needle in ["none", "low", "high", "medium"] {
        assert!(message.contains(needle), "unexpected message: {message}");
    }
    let (_, name, message) = param_error(run_command(&engine, &config("lora = 1")));
    assert_eq!(name, "lora");
    assert!(
        message.contains("expected enum string") && message.contains("got integer"),
        "unexpected message: {message}"
    );
}

#[test]
fn string_and_path_params_render_raw_values() {
    let engine = fixture_engine(
        &["engine-bin"],
        &[],
        vec![
            (
                "chat_template",
                spec("type = \"string\"\ndefault = \"chatml\"\nflag = \"--chat-template\""),
            ),
            ("grammar", spec("type = \"path\"\nflag = \"--grammar\"")),
        ],
    );
    assert_eq!(
        run_command(&engine, &BTreeMap::new()).unwrap().args,
        strings(&["--chat-template", "chatml"])
    );
    let command = run_command(
        &engine,
        &config("grammar = \"/opt/grammar.gbnf\"\nchat_template = \"llama3\"\n"),
    )
    .unwrap();
    assert_eq!(
        command.args,
        strings(&[
            "--chat-template",
            "llama3",
            "--grammar",
            "/opt/grammar.gbnf",
        ])
    );
    let (_, name, message) = param_error(run_command(&engine, &config("chat_template = 1")));
    assert_eq!(name, "chat_template");
    assert!(
        message.contains("expected string") && message.contains("got integer"),
        "unexpected message: {message}"
    );
    let (_, name, message) = param_error(run_command(&engine, &config("grammar = true")));
    assert_eq!(name, "grammar");
    assert!(
        message.contains("expected path") && message.contains("got boolean"),
        "unexpected message: {message}"
    );
}

#[test]
fn list_params_repeat_the_flag_for_each_item() {
    let engine = fixture_engine(
        &["engine-bin"],
        &[],
        vec![(
            "stop",
            spec("type = \"list\"\ndefault = [\"</s>\", \"done\"]\nflag = \"--stop\""),
        )],
    );
    assert_eq!(
        run_command(&engine, &BTreeMap::new()).unwrap().args,
        strings(&["--stop", "</s>", "--stop", "done"])
    );
    let command = run_command(&engine, &config("stop = [\"one\", 2, \"three\"]\n")).unwrap();
    assert_eq!(
        command.args,
        strings(&["--stop", "one", "--stop", "2", "--stop", "three"])
    );
    assert!(
        run_command(&engine, &config("stop = []"))
            .unwrap()
            .args
            .is_empty()
    );
    let (_, name, message) = param_error(run_command(&engine, &config("stop = [\"one\", true]")));
    assert_eq!(name, "stop");
    assert!(
        message.contains("item 1") && message.contains("got boolean"),
        "unexpected message: {message}"
    );
    let (_, name, message) = param_error(run_command(&engine, &config("stop = [1, 2.5]")));
    assert_eq!(name, "stop");
    assert!(
        message.contains("item 1") && message.contains("got float"),
        "unexpected message: {message}"
    );
    let (_, name, message) = param_error(run_command(&engine, &config("stop = \"one\"")));
    assert_eq!(name, "stop");
    assert!(
        message.contains("expected array") && message.contains("got string"),
        "unexpected message: {message}"
    );
}

#[test]
fn params_without_flags_are_validated_but_not_emitted() {
    let engine = fixture_engine(
        &["engine-bin", "keep"],
        &[],
        vec![
            (
                "ctx",
                spec("type = \"integer\"\ndefault = 4096\nmin = 512\nmax = 8192"),
            ),
            ("jinja", spec("type = \"boolean\"\ndefault = true")),
            (
                "mode",
                spec("type = \"enum\"\nvalues = [\"a\", \"b\"]\ndefault = \"a\""),
            ),
            ("stop", spec("type = \"list\"\ndefault = [\"x\", 1]")),
            ("template", spec("type = \"string\"\ndefault = \"chatml\"")),
        ],
    );
    assert_eq!(
        run_command(&engine, &BTreeMap::new()).unwrap().args,
        strings(&["keep"])
    );
    let (_, name, message) = param_error(run_command(&engine, &config("ctx = 100")));
    assert_eq!(name, "ctx");
    assert!(
        message.contains("at least 512"),
        "unexpected message: {message}"
    );
    let (_, name, _) = param_error(run_command(&engine, &config("mode = \"c\"")));
    assert_eq!(name, "mode");
    let (_, name, message) = param_error(run_command(&engine, &config("jinja = 1")));
    assert_eq!(name, "jinja");
    assert!(message.contains("expected boolean"));
    let (_, name, message) = param_error(run_command(&engine, &config("stop = [\"x\", false]")));
    assert_eq!(name, "stop");
    assert!(
        message.contains("got boolean"),
        "unexpected message: {message}"
    );
    let (_, name, message) = param_error(run_command(&engine, &config("template = []")));
    assert_eq!(name, "template");
    assert!(
        message.contains("expected string"),
        "unexpected message: {message}"
    );
}

#[test]
fn params_without_config_or_default_are_skipped() {
    let engine = fixture_engine(
        &["engine-bin"],
        &[],
        vec![(
            "ctx",
            ParamSpec {
                r#type: ParamType::Integer,
                default: None,
                min: Some(10),
                max: Some(5),
                values: None,
                flag: Some("--ctx".to_string()),
            },
        )],
    );
    assert!(
        run_command(&engine, &BTreeMap::new())
            .unwrap()
            .args
            .is_empty()
    );
    let (_, name, message) = param_error(run_command(&engine, &config("ctx = 7")));
    assert_eq!(name, "ctx");
    assert!(
        message.contains("at least 10"),
        "unexpected message: {message}"
    );
}

#[test]
fn wrong_toml_types_are_reported_per_parameter_type() {
    let engine = fixture_engine(
        &["engine-bin"],
        &[],
        vec![
            (
                "boolean_flag",
                spec("type = \"boolean\"\nflag = \"--bool\""),
            ),
            ("ctx", spec("type = \"integer\"\nflag = \"--ctx\"")),
            ("extra", spec("type = \"list\"\nflag = \"--extra\"")),
            ("grammar", spec("type = \"path\"\nflag = \"--grammar\"")),
            (
                "mode",
                spec("type = \"enum\"\nvalues = [\"a\", \"b\"]\nflag = \"--mode\""),
            ),
            ("template", spec("type = \"string\"\nflag = \"--template\"")),
        ],
    );
    let cases = [
        (
            "boolean_flag = 1",
            "boolean_flag",
            "expected boolean",
            "got integer",
        ),
        ("ctx = \"4096\"", "ctx", "expected integer", "got string"),
        ("ctx = 4096.0", "ctx", "expected integer", "got float"),
        ("extra = \"a\"", "extra", "expected array", "got string"),
        ("grammar = true", "grammar", "expected path", "got boolean"),
        ("mode = 1", "mode", "expected enum string", "got integer"),
        ("template = 1", "template", "expected string", "got integer"),
    ];
    for (input, expected_name, expected, actual) in cases {
        let (engine_name, name, message) = param_error(run_command(&engine, &config(input)));
        assert_eq!(engine_name, "llama.cpp");
        assert_eq!(name, expected_name, "input: {input}");
        assert!(
            message.contains(expected),
            "input: {input}, message: {message}"
        );
        assert!(
            message.contains(actual),
            "input: {input}, message: {message}"
        );
    }
}

#[test]
fn empty_params_keep_command_and_args_order() {
    let engine = fixture_engine(
        &["{engine.bin}", "serve", "--host", "{host}"],
        &["--port", "{port}", "--alias", "{model.name}"],
        Vec::new(),
    );
    let command = run_command(&engine, &BTreeMap::new()).unwrap();
    assert_eq!(command.program, "/opt/engines/llama.cpp/server");
    assert_eq!(
        command.args,
        strings(&[
            "serve",
            "--host",
            "127.0.0.1",
            "--port",
            "8080",
            "--alias",
            "example-model",
        ])
    );
    let (_, name, message) = param_error(run_command(&engine, &config("anything = 1")));
    assert_eq!(name, "anything");
    assert_eq!(message, "unknown parameter");
}

#[test]
fn config_placeholder_renders_only_with_config_path() {
    let engine = fixture_engine(
        &["{engine.bin}", "--config", "{config}", "--flag={config}"],
        &[],
        Vec::new(),
    );
    let config_path = PathBuf::from("/run/example/engine/config.yaml");
    let command =
        run_command_with_config_path(&engine, &BTreeMap::new(), Some(config_path.as_path()))
            .unwrap();
    assert_eq!(command.program, "/opt/engines/llama.cpp/server");
    assert_eq!(
        command.args,
        strings(&[
            "--config",
            "/run/example/engine/config.yaml",
            "--flag=/run/example/engine/config.yaml",
        ])
    );
    let error = run_command(&engine, &BTreeMap::new()).unwrap_err();
    assert_eq!(
        error.to_string(),
        "unknown placeholder `{config}` in command"
    );
    match error {
        EngineError::UnknownPlaceholder { placeholder } => assert_eq!(placeholder, "{config}"),
        other => panic!("expected unknown placeholder error, got {other:?}"),
    }
}

#[test]
fn unknown_placeholder_display_is_command_neutral() {
    let engine = fixture_engine(&["{engine.bin}", "{bogus}"], &[], Vec::new());
    let error = run_command(&engine, &BTreeMap::new()).unwrap_err();
    assert_eq!(
        error.to_string(),
        "unknown placeholder `{bogus}` in command"
    );
}

#[test]
fn driver_command_renders_all_placeholders_in_args() {
    let config_path = PathBuf::from("/run/example/driver/driver.yaml");
    let command = run_driver_command(
        "/opt/drivers/example-driver/bin",
        &[
            "--host",
            "{host}",
            "--port",
            "{port}",
            "--engine",
            "{engine.host}:{engine.port}",
            "--model",
            "{model.name}",
            "--weights",
            "{model.primary}",
            "--config",
            "{config}",
            "--repeat",
            "{port}/{engine.port}",
        ],
        Some(config_path.as_path()),
    )
    .unwrap();
    assert_eq!(command.program, "/opt/drivers/example-driver/bin");
    assert_eq!(
        command.args,
        strings(&[
            "--host",
            "127.0.0.1",
            "--port",
            "8080",
            "--engine",
            "127.0.0.1:9000",
            "--model",
            "example-model",
            "--weights",
            "/srv/models/example/model.gguf",
            "--config",
            "/run/example/driver/driver.yaml",
            "--repeat",
            "8080/9000",
        ])
    );
}

#[test]
fn driver_entrypoint_is_not_rendered() {
    let command = run_driver_command(
        "/opt/drivers/{port}/bin",
        &["{port}", "{engine.port}"],
        None,
    )
    .unwrap();
    assert_eq!(command.program, "/opt/drivers/{port}/bin");
    assert_eq!(command.args, strings(&["8080", "9000"]));
}

#[test]
fn driver_unknown_placeholders_are_rejected() {
    let cases = [
        (&["{engine.bin}"][..], "{engine.bin}"),
        (&["{bogus}"][..], "{bogus}"),
        (&["{config}"][..], "{config}"),
        (
            &["--first", "{missing.token}", "{bogus}"][..],
            "{missing.token}",
        ),
    ];
    for (args, expected) in cases {
        let error = run_driver_command("/opt/drivers/example-driver/bin", args, None).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("unknown placeholder `{expected}` in command")
        );
        match error {
            EngineError::UnknownPlaceholder { placeholder } => assert_eq!(placeholder, expected),
            other => panic!("expected unknown placeholder error, got {other:?}"),
        }
    }
}

#[test]
fn driver_literal_braces_are_preserved() {
    let command = run_driver_command(
        "/opt/drivers/example-driver/bin",
        &[
            "{Host}",
            "{}",
            "{a-b}",
            "{a b}",
            "{9}",
            "{port",
            "{host}:{Port}",
            "{port}:{engine.port}",
        ],
        None,
    )
    .unwrap();
    assert_eq!(
        command.args,
        strings(&[
            "{Host}",
            "{}",
            "{a-b}",
            "{a b}",
            "{9}",
            "{port",
            "127.0.0.1:{Port}",
            "8080:9000",
        ])
    );
}

#[test]
fn template_renders_model_engine_driver_and_config() {
    let config = config(
        "ctx = 2048\nalias = \"example-alias\"\nstop = [\"a\", \"b\"]\n[nested]\nkey = \"value\"\n",
    );
    let context = template_context(
        "example-model",
        &config,
        Some(DriverTemplateContext {
            name: "example-driver",
            host: "127.0.0.1",
            port: 8080,
        }),
    );
    let template = template_source(
        "config.yaml",
        "model={{ model.name }} primary={{ model.primary }} engine={{ engine.name }}@{{ engine.host }}:{{ engine.port }} driver={{ driver.name }}@{{ driver.host }}:{{ driver.port }} ctx={{ config.ctx }} alias={{ config.alias }} stop={{ config.stop | join(\",\") }} nested={{ config.nested.key }}",
    );
    let rendered = render_template(&template, &context).unwrap();
    assert_eq!(
        rendered,
        "model=example-model primary=/srv/models/example/model.gguf engine=llama.cpp@127.0.0.1:9000 driver=example-driver@127.0.0.1:8080 ctx=2048 alias=example-alias stop=a,b nested=value"
    );
}

#[test]
fn template_omits_driver_key_when_absent() {
    let config = BTreeMap::new();
    let context = template_context("example-model", &config, None);
    let conditional = template_source(
        "conditional.txt",
        "{% if driver is defined %}driver={{ driver.name }}{% else %}no-driver{% endif %}",
    );
    assert_eq!(
        render_template(&conditional, &context).unwrap(),
        "no-driver"
    );
    let missing_driver = template_source("missing.txt", "{{ driver.name }}");
    let error = template_error(render_template(&missing_driver, &context));
    match error {
        EngineError::Template { message } => {
            assert!(
                message.contains("undefined"),
                "unexpected message: {message}"
            );
        }
        other => panic!("expected template error, got {other:?}"),
    }
}

#[test]
fn template_strict_undefined_variables_fail() {
    let config = BTreeMap::new();
    let context = template_context("example-model", &config, None);
    let template = template_source("strict.txt", "value={{ missing_variable }}");
    let error = template_error(render_template(&template, &context));
    let display = error.to_string();
    assert!(
        display.starts_with("failed to render config template: "),
        "unexpected message: {display}"
    );
    assert!(
        display.contains("undefined value"),
        "unexpected message: {display}"
    );
    match error {
        EngineError::Template { message } => {
            assert!(
                message.contains("undefined value"),
                "unexpected message: {message}"
            );
        }
        other => panic!("expected template error, got {other:?}"),
    }
}

#[test]
fn template_syntax_errors_fail() {
    let config = BTreeMap::new();
    let context = template_context("example-model", &config, None);
    let template = template_source("broken.txt", "{% if %}");
    let error = template_error(render_template(&template, &context));
    let display = error.to_string();
    assert!(
        display.starts_with("failed to render config template: "),
        "unexpected message: {display}"
    );
    assert!(
        display.contains("syntax error"),
        "unexpected message: {display}"
    );
}

#[test]
fn template_autoescape_is_disabled() {
    let config = config("html = \"<b>&</b>\"\n");
    let context = template_context("<tag>", &config, None);
    let template = template_source("raw.txt", "<tag>{{ model.name }}</tag>|{{ config.html }}");
    assert_eq!(
        render_template(&template, &context).unwrap(),
        "<tag><tag></tag>|<b>&</b>"
    );
}

#[test]
fn template_target_does_not_change_output() {
    let config = BTreeMap::new();
    let context = template_context("example-model", &config, None);
    let first = template_source("first.txt", "name={{ model.name }}");
    let second = template_source("second-z.yaml", "name={{ model.name }}");
    assert_eq!(
        render_template(&first, &context).unwrap(),
        "name=example-model"
    );
    assert_eq!(
        render_template(&second, &context).unwrap(),
        "name=example-model"
    );
}

#[test]
fn template_includes_have_no_loader() {
    let config = BTreeMap::new();
    let context = template_context("example-model", &config, None);
    let template = template_source("include.txt", "{% include \"partial.txt\" %}");
    let error = template_error(render_template(&template, &context));
    assert!(
        error
            .to_string()
            .starts_with("failed to render config template: ")
    );
}

#[test]
fn command_and_driver_render_env_placeholders() {
    let mut engine = fixture_engine(&["{engine.bin}"], &[], Vec::new());
    engine.exec.env.insert(
        "MODEL_URL".to_string(),
        "http://{host}:{port}/{model.name}".to_string(),
    );
    engine
        .exec
        .env
        .insert("MODEL_PATH".to_string(), "{model.primary}".to_string());
    engine
        .exec
        .env
        .insert("CONFIG_PATH".to_string(), "{config}".to_string());
    engine.exec.env.insert("EMPTY".to_string(), String::new());
    let config_path = PathBuf::from("/run/example/engine/config.yaml");
    let command =
        run_command_with_config_path(&engine, &BTreeMap::new(), Some(&config_path)).unwrap();
    assert_eq!(
        command.env["MODEL_URL"],
        "http://127.0.0.1:8080/example-model"
    );
    assert_eq!(command.env["MODEL_PATH"], "/srv/models/example/model.gguf");
    assert_eq!(
        command.env["CONFIG_PATH"],
        "/run/example/engine/config.yaml"
    );
    assert_eq!(command.env["EMPTY"], "");

    engine
        .exec
        .env
        .insert("BAD".to_string(), "{unknown.env}".to_string());
    assert_eq!(
        unknown_placeholder(run_command_with_config_path(
            &engine,
            &BTreeMap::new(),
            Some(&config_path)
        )),
        "{unknown.env}"
    );

    let mut driver_env = BTreeMap::new();
    driver_env.insert(
        "UPSTREAM".to_string(),
        "http://{engine.host}:{engine.port}".to_string(),
    );
    driver_env.insert("LISTEN".to_string(), "{host}:{port}".to_string());
    driver_env.insert("CONFIG".to_string(), "{config}".to_string());
    let driver =
        run_driver_command_with_env("/opt/driver", &[], &driver_env, Some(&config_path)).unwrap();
    assert_eq!(driver.env["UPSTREAM"], "http://127.0.0.1:9000");
    assert_eq!(driver.env["LISTEN"], "127.0.0.1:8080");
    assert_eq!(driver.env["CONFIG"], "/run/example/engine/config.yaml");

    driver_env.insert("BAD".to_string(), "{bogus}".to_string());
    assert_eq!(
        unknown_placeholder(run_driver_command_with_env(
            "/opt/driver",
            &[],
            &driver_env,
            Some(&config_path)
        )),
        "{bogus}"
    );
}
