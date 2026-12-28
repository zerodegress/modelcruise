use std::collections::BTreeMap;
use std::path::Path;

use modelcruise_core::engine::EngineDefinition;
use modelcruise_core::engine::ParamSpec;
use modelcruise_core::engine::ParamType;
use thiserror::Error;
use toml::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

pub struct CommandInput<'a> {
    pub engine: &'a EngineDefinition,
    pub config: &'a BTreeMap<String, toml::Value>,
    pub engine_bin: &'a Path,
    pub model_primary: &'a Path,
    pub model_name: &'a str,
    pub host: &'a str,
    pub port: u16,
    pub config_path: Option<&'a Path>,
}

pub struct DriverCommandInput<'a> {
    pub entrypoint: &'a Path,
    pub args: &'a [String],
    pub env: &'a BTreeMap<String, String>,
    pub engine_host: &'a str,
    pub engine_port: u16,
    pub host: &'a str,
    pub port: u16,
    pub model_name: &'a str,
    pub model_primary: &'a Path,
    pub config_path: Option<&'a Path>,
}

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("unknown placeholder `{placeholder}` in command")]
    UnknownPlaceholder { placeholder: String },
    #[error("engine `{engine}` parameter `{name}` is invalid: {message}")]
    Param {
        engine: String,
        name: String,
        message: String,
    },
    #[error("failed to render config template: {message}")]
    Template { message: String },
}

trait TokenSource {
    fn resolve(&self, token: &str) -> Option<&str>;
}

struct RenderValues {
    engine_bin: String,
    model_primary: String,
    model_name: String,
    host: String,
    port: String,
    config: Option<String>,
}

impl RenderValues {
    fn new(input: &CommandInput<'_>) -> Self {
        Self {
            engine_bin: input.engine_bin.display().to_string(),
            model_primary: input.model_primary.display().to_string(),
            model_name: input.model_name.to_string(),
            host: input.host.to_string(),
            port: input.port.to_string(),
            config: input.config_path.map(|path| path.display().to_string()),
        }
    }
}

impl TokenSource for RenderValues {
    fn resolve(&self, token: &str) -> Option<&str> {
        match token {
            "engine.bin" => Some(&self.engine_bin),
            "model.primary" => Some(&self.model_primary),
            "model.name" => Some(&self.model_name),
            "host" => Some(&self.host),
            "port" => Some(&self.port),
            "config" => self.config.as_deref(),
            _ => None,
        }
    }
}

struct DriverRenderValues {
    host: String,
    port: String,
    engine_host: String,
    engine_port: String,
    model_name: String,
    model_primary: String,
    config: Option<String>,
}

impl DriverRenderValues {
    fn new(input: &DriverCommandInput<'_>) -> Self {
        Self {
            host: input.host.to_string(),
            port: input.port.to_string(),
            engine_host: input.engine_host.to_string(),
            engine_port: input.engine_port.to_string(),
            model_name: input.model_name.to_string(),
            model_primary: input.model_primary.display().to_string(),
            config: input.config_path.map(|path| path.display().to_string()),
        }
    }
}

impl TokenSource for DriverRenderValues {
    fn resolve(&self, token: &str) -> Option<&str> {
        match token {
            "host" => Some(&self.host),
            "port" => Some(&self.port),
            "engine.host" => Some(&self.engine_host),
            "engine.port" => Some(&self.engine_port),
            "model.name" => Some(&self.model_name),
            "model.primary" => Some(&self.model_primary),
            "config" => self.config.as_deref(),
            _ => None,
        }
    }
}

fn render<T: TokenSource>(input: &str, values: &T) -> Result<String, EngineError> {
    let mut output = String::with_capacity(input.len());
    let mut index = 0;
    while index < input.len() {
        let Some(character) = input[index..].chars().next() else {
            break;
        };
        if character != '{' {
            output.push(character);
            index += character.len_utf8();
            continue;
        }
        let rest = &input[index + 1..];
        let token_len = rest
            .bytes()
            .take_while(|byte| matches!(byte, b'a'..=b'z' | b'.' | b'_'))
            .count();
        let token = &rest[..token_len];
        if token_len > 0 && rest.as_bytes().get(token_len) == Some(&b'}') {
            let Some(value) = values.resolve(token) else {
                return Err(EngineError::UnknownPlaceholder {
                    placeholder: format!("{{{token}}}"),
                });
            };
            output.push_str(value);
            index += token_len + 2;
        } else {
            output.push('{');
            index += 1;
        }
    }
    Ok(output)
}

fn invalid(engine: &str, name: &str, message: impl Into<String>) -> EngineError {
    EngineError::Param {
        engine: engine.to_string(),
        name: name.to_string(),
        message: message.into(),
    }
}

fn push_flagged(args: &mut Vec<String>, flag: Option<&str>, value: String) {
    if let Some(flag) = flag {
        args.push(flag.to_string());
        args.push(value);
    }
}

fn apply_param(
    engine: &str,
    name: &str,
    spec: &ParamSpec,
    value: &Value,
    args: &mut Vec<String>,
) -> Result<(), EngineError> {
    let flag = spec.flag.as_deref();
    match spec.r#type {
        ParamType::Integer => {
            let Value::Integer(number) = value else {
                return Err(invalid(
                    engine,
                    name,
                    format!("expected integer, got {}", value.type_str()),
                ));
            };
            if let Some(min) = spec.min
                && *number < min
            {
                return Err(invalid(
                    engine,
                    name,
                    format!("must be at least {min}, got {number}"),
                ));
            }
            if let Some(max) = spec.max
                && *number > max
            {
                return Err(invalid(
                    engine,
                    name,
                    format!("must be at most {max}, got {number}"),
                ));
            }
            push_flagged(args, flag, number.to_string());
        }
        ParamType::String | ParamType::Path => {
            let expected = if spec.r#type == ParamType::String {
                "string"
            } else {
                "path"
            };
            let Value::String(text) = value else {
                return Err(invalid(
                    engine,
                    name,
                    format!("expected {expected}, got {}", value.type_str()),
                ));
            };
            push_flagged(args, flag, text.clone());
        }
        ParamType::Boolean => {
            let Value::Boolean(enabled) = value else {
                return Err(invalid(
                    engine,
                    name,
                    format!("expected boolean, got {}", value.type_str()),
                ));
            };
            if *enabled && let Some(flag) = flag {
                args.push(flag.to_string());
            }
        }
        ParamType::Enum => {
            let Value::String(choice) = value else {
                return Err(invalid(
                    engine,
                    name,
                    format!("expected enum string, got {}", value.type_str()),
                ));
            };
            let allowed = spec.values.as_deref().unwrap_or(&[]);
            if !allowed.iter().any(|item| item == choice) {
                return Err(invalid(
                    engine,
                    name,
                    format!("must be one of [{}], got `{choice}`", allowed.join(", ")),
                ));
            }
            push_flagged(args, flag, choice.clone());
        }
        ParamType::List => {
            let Value::Array(items) = value else {
                return Err(invalid(
                    engine,
                    name,
                    format!("expected array, got {}", value.type_str()),
                ));
            };
            let mut rendered = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                match item {
                    Value::String(text) => rendered.push(text.clone()),
                    Value::Integer(number) => rendered.push(number.to_string()),
                    other => {
                        return Err(invalid(
                            engine,
                            name,
                            format!(
                                "item {index} must be a string or integer, got {}",
                                other.type_str()
                            ),
                        ));
                    }
                }
            }
            for item in rendered {
                push_flagged(args, flag, item);
            }
        }
    }
    Ok(())
}

pub fn build_command(input: &CommandInput<'_>) -> Result<CommandSpec, EngineError> {
    let values = RenderValues::new(input);
    let mut rendered_command = Vec::with_capacity(input.engine.exec.command.len());
    for item in &input.engine.exec.command {
        rendered_command.push(render(item, &values)?);
    }
    let mut command_iter = rendered_command.into_iter();
    let program = command_iter.next().unwrap_or_default();
    let mut args: Vec<String> = command_iter.collect();
    for item in &input.engine.exec.args {
        args.push(render(item, &values)?);
    }
    for key in input.config.keys() {
        if !input.engine.params.contains_key(key.as_str()) {
            return Err(EngineError::Param {
                engine: input.engine.name.clone(),
                name: key.clone(),
                message: "unknown parameter".to_string(),
            });
        }
    }
    for (name, spec) in &input.engine.params {
        let value = match input.config.get(name.as_str()) {
            Some(value) => value,
            None => match &spec.default {
                Some(value) => value,
                None => continue,
            },
        };
        apply_param(&input.engine.name, name, spec, value, &mut args)?;
    }
    let mut env = BTreeMap::new();
    for (key, value) in &input.engine.exec.env {
        env.insert(key.clone(), render(value, &values)?);
    }
    Ok(CommandSpec { program, args, env })
}

pub fn build_driver_command(input: &DriverCommandInput<'_>) -> Result<CommandSpec, EngineError> {
    let values = DriverRenderValues::new(input);
    let mut args = Vec::with_capacity(input.args.len());
    for item in input.args {
        args.push(render(item, &values)?);
    }
    let mut env = BTreeMap::new();
    for (key, value) in input.env {
        env.insert(key.clone(), render(value, &values)?);
    }
    Ok(CommandSpec {
        program: input.entrypoint.display().to_string(),
        args,
        env,
    })
}

#[cfg(test)]
mod tests {
    use super::EngineError;
    use super::RenderValues;
    use super::render;

    fn values() -> RenderValues {
        RenderValues {
            engine_bin: "/opt/engines/llama.cpp/server".to_string(),
            model_primary: "/srv/models/example/model.gguf".to_string(),
            model_name: "example-model".to_string(),
            host: "127.0.0.1".to_string(),
            port: "8080".to_string(),
            config: None,
        }
    }

    fn unknown_placeholder(result: Result<String, EngineError>) -> String {
        match result {
            Err(EngineError::UnknownPlaceholder { placeholder }) => placeholder,
            other => panic!("expected unknown placeholder error, got {other:?}"),
        }
    }

    #[test]
    fn render_replaces_every_occurrence_in_a_string() {
        let values = values();
        let input = "{engine.bin}|-m{model.primary}|{model.name}@{host}:{port}|{port}";
        assert_eq!(
            render(input, &values).unwrap(),
            "/opt/engines/llama.cpp/server|-m/srv/models/example/model.gguf|example-model@127.0.0.1:8080|8080"
        );
    }

    #[test]
    fn render_config_placeholder_requires_a_config_path() {
        let mut values = values();
        assert_eq!(
            unknown_placeholder(render("--config={config}", &values)),
            "{config}"
        );
        values.config = Some("/run/example/engine/config.yaml".to_string());
        assert_eq!(
            render("--config={config}", &values).unwrap(),
            "--config=/run/example/engine/config.yaml"
        );
    }

    #[test]
    fn render_preserves_unicode_and_non_token_braces() {
        let values = values();
        assert_eq!(render("模型 {port} é", &values).unwrap(), "模型 8080 é");
        for literal in ["{}", "{Host}", "{a-b}", "{a b}", "{9}", "}", "{", "{port"] {
            assert_eq!(render(literal, &values).unwrap(), literal);
        }
        assert_eq!(render("{{port}}", &values).unwrap(), "{8080}");
        assert_eq!(
            render("{host}:{Port}:{port}", &values).unwrap(),
            "127.0.0.1:{Port}:8080"
        );
    }

    #[test]
    fn render_rejects_unknown_token_shapes() {
        let values = values();
        let cases = [
            ("{bogus}", "{bogus}"),
            ("prefix-{model}-suffix", "{model}"),
            ("{model.path}", "{model.path}"),
            ("{a.b_c}", "{a.b_c}"),
            ("{host}-{unknown}", "{unknown}"),
        ];
        for (input, placeholder) in cases {
            assert_eq!(
                unknown_placeholder(render(input, &values)),
                placeholder,
                "input: {input}"
            );
        }
    }
}
