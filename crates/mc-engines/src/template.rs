use std::collections::BTreeMap;
use std::path::Path;

use minijinja::AutoEscape;
use minijinja::Environment;
use minijinja::UndefinedBehavior;
use minijinja::Value;
use serde::Serialize;

use crate::command::EngineError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateSource {
    pub target: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverTemplateContext<'a> {
    pub name: &'a str,
    pub host: &'a str,
    pub port: u16,
}

pub struct TemplateContext<'a> {
    pub model_name: &'a str,
    pub model_primary: &'a Path,
    pub engine_name: &'a str,
    pub engine_host: &'a str,
    pub engine_port: u16,
    pub driver: Option<DriverTemplateContext<'a>>,
    pub config: &'a BTreeMap<String, toml::Value>,
}

#[derive(Serialize)]
struct ModelTemplateData<'a> {
    name: &'a str,
    primary: String,
}

#[derive(Serialize)]
struct EngineTemplateData<'a> {
    name: &'a str,
    host: &'a str,
    port: u16,
}

#[derive(Serialize)]
struct DriverTemplateData<'a> {
    name: &'a str,
    host: &'a str,
    port: u16,
}

#[derive(Serialize)]
struct TemplateData<'a> {
    model: ModelTemplateData<'a>,
    engine: EngineTemplateData<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    driver: Option<DriverTemplateData<'a>>,
    config: &'a BTreeMap<String, toml::Value>,
}

pub fn render_template(
    template: &TemplateSource,
    context: &TemplateContext<'_>,
) -> Result<String, EngineError> {
    let data = TemplateData {
        model: ModelTemplateData {
            name: context.model_name,
            primary: context.model_primary.display().to_string(),
        },
        engine: EngineTemplateData {
            name: context.engine_name,
            host: context.engine_host,
            port: context.engine_port,
        },
        driver: context.driver.as_ref().map(|driver| DriverTemplateData {
            name: driver.name,
            host: driver.host,
            port: driver.port,
        }),
        config: context.config,
    };
    let value = Value::from_serialize(&data);
    let mut environment = Environment::new();
    environment.set_undefined_behavior(UndefinedBehavior::Strict);
    environment.set_auto_escape_callback(|_| AutoEscape::None);
    environment
        .render_str(&template.content, value)
        .map_err(|error| EngineError::Template {
            message: error.to_string(),
        })
}
