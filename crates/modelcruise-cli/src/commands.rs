use std::collections::HashMap;
use std::path::Path;
use std::process::ExitCode;

use futures_util::StreamExt;
use reqwest::Url;
use serde_json::Value;

use crate::client::ApiClient;
use crate::fail;
use crate::terminal_safe;

const UNKNOWN_PROGRESS_THRESHOLD: u64 = 1_048_576;

fn finish(result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => fail(message),
    }
}

pub(crate) async fn source_add(
    id: &str,
    git: &str,
    git_ref: Option<&str>,
    root: Option<&str>,
    json_output: bool,
) -> ExitCode {
    finish(source_add_inner(id, git, git_ref, root, json_output).await)
}

async fn source_add_inner(
    id: &str,
    git: &str,
    git_ref: Option<&str>,
    root: Option<&str>,
    json_output: bool,
) -> Result<(), String> {
    let client = ApiClient::new()?;
    let url = client.url(&["api", "v1", "sources"])?;
    let body = serde_json::json!({
        "id": id,
        "git": git,
        "ref": git_ref,
        "root": root,
    });
    let response = client.post_json(&url, &body).await?;
    if json_output {
        print_json(&response)?;
    } else {
        println!("{}", terminal_safe(&format!("added source {id}")));
    }
    Ok(())
}

pub(crate) async fn source_list(json_output: bool) -> ExitCode {
    finish(source_list_inner(json_output).await)
}

async fn source_list_inner(json_output: bool) -> Result<(), String> {
    let client = ApiClient::new()?;
    let url = client.url(&["api", "v1", "sources"])?;
    let response = client.get_json(&url).await?;
    if json_output {
        return print_json(&response);
    }
    let sources = response
        .get("sources")
        .and_then(Value::as_array)
        .ok_or_else(|| "invalid server response: missing `sources`".to_string())?;
    if sources.is_empty() {
        println!("no sources");
        return Ok(());
    }
    for source in sources {
        let id = required_str(source, "id")?;
        let git = required_str(source, "git")?;
        let git_ref = nullable_str(source, "ref");
        let root = nullable_str(source, "root");
        let commit = nullable_str(source, "commit");
        let cached = if source
            .get("cached")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            "yes"
        } else {
            "no"
        };
        let line = format!(
            "source {id}: {git} ref={} root={} cached={cached} commit={}",
            dash(git_ref),
            dash(root),
            dash(commit)
        );
        println!("{}", terminal_safe(&line));
    }
    Ok(())
}

pub(crate) async fn source_update(id: Option<&str>, json_output: bool) -> ExitCode {
    finish(source_update_inner(id, json_output).await)
}

async fn source_update_inner(id: Option<&str>, json_output: bool) -> Result<(), String> {
    let client = ApiClient::new()?;
    if let Some(id) = id {
        let response = update_source_call(&client, id).await?;
        if json_output {
            print_json(&response)?;
        } else {
            let source = source_from_response(&response)?;
            print_updated_source(source)?;
        }
        return Ok(());
    }
    let url = client.url(&["api", "v1", "sources"])?;
    let listing = client.get_json(&url).await?;
    let sources = listing
        .get("sources")
        .and_then(Value::as_array)
        .ok_or_else(|| "invalid server response: missing `sources`".to_string())?;
    let mut updated = Vec::new();
    for source in sources {
        let source_id = required_str(source, "id")?.to_string();
        let response = update_source_call(&client, &source_id).await?;
        let updated_source = source_from_response(&response)?;
        if json_output {
            updated.push(updated_source.clone());
        } else {
            print_updated_source(updated_source)?;
        }
    }
    if json_output {
        print_json(&serde_json::json!({ "updated": updated }))?;
    }
    Ok(())
}

async fn update_source_call(client: &ApiClient, id: &str) -> Result<Value, String> {
    let url = client.url(&["api", "v1", "sources", id, "update"])?;
    client.post_empty(&url).await
}

fn source_from_response(response: &Value) -> Result<&Value, String> {
    response
        .get("source")
        .ok_or_else(|| "invalid server response: missing `source`".to_string())
}

fn print_updated_source(source: &Value) -> Result<(), String> {
    let id = required_str(source, "id")?;
    let commit = nullable_str(source, "commit").unwrap_or("unknown");
    println!(
        "{}",
        terminal_safe(&format!("updated source {id} (commit {commit})"))
    );
    Ok(())
}

pub(crate) async fn source_remove(id: &str, json_output: bool) -> ExitCode {
    finish(source_remove_inner(id, json_output).await)
}

async fn source_remove_inner(id: &str, json_output: bool) -> Result<(), String> {
    let client = ApiClient::new()?;
    let url = client.url(&["api", "v1", "sources", id])?;
    let response = client.delete_json(&url).await?;
    if json_output {
        print_json(&response)?;
    } else {
        println!("{}", terminal_safe(&format!("removed source {id}")));
    }
    Ok(())
}

pub(crate) async fn engine_install(
    name: &str,
    variant: Option<&str>,
    engine_version: Option<&str>,
    json_output: bool,
) -> ExitCode {
    finish(engine_install_inner(name, variant, engine_version, json_output).await)
}

async fn engine_install_inner(
    name: &str,
    variant: Option<&str>,
    engine_version: Option<&str>,
    json_output: bool,
) -> Result<(), String> {
    let client = ApiClient::new()?;
    let url = client.url(&["api", "v1", "engines", name, "install"])?;
    let body = serde_json::json!({
        "variant": variant,
        "version": engine_version,
    });
    let response = client.post_json(&url, &body).await?;
    if json_output {
        return print_json(&response);
    }
    let already_installed = response
        .get("already_installed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let package = response
        .get("package")
        .ok_or_else(|| "invalid server response: missing `package`".to_string())?;
    let package_name = required_str(package, "name")?;
    let package_version = required_str(package, "version")?;
    if already_installed {
        println!(
            "{}",
            terminal_safe(&format!(
                "engine package {package_name} {package_version} is already installed"
            ))
        );
        return Ok(());
    }
    let package_variant = nullable_str(package, "variant").unwrap_or("-");
    let engine = required_str(&response, "engine")?;
    let engine_version = required_str(&response, "engine_version")?;
    let line = format!(
        "installed engine package {package_name} {package_version} (variant {package_variant}, engine {engine} {engine_version})"
    );
    println!("{}", terminal_safe(&line));
    Ok(())
}

pub(crate) async fn engine_list(json_output: bool) -> ExitCode {
    finish(engine_list_inner(json_output).await)
}

async fn engine_list_inner(json_output: bool) -> Result<(), String> {
    let client = ApiClient::new()?;
    let url = client.url(&["api", "v1", "engines"])?;
    let response = client.get_json(&url).await?;
    if json_output {
        return print_json(&response);
    }
    let engines = response
        .get("engines")
        .and_then(Value::as_array)
        .ok_or_else(|| "invalid server response: missing `engines`".to_string())?;
    if engines.is_empty() {
        println!("no engine packages installed");
        return Ok(());
    }
    for package in engines {
        println!(
            "{}",
            terminal_safe(&format_engine_package("package", package)?)
        );
    }
    Ok(())
}

fn format_provides(package: &Value) -> Result<String, String> {
    let provides = package
        .get("provides")
        .and_then(Value::as_array)
        .ok_or_else(|| "invalid server response: missing `provides`".to_string())?;
    let mut parts = Vec::with_capacity(provides.len());
    for provide in provides {
        let engine = required_str(provide, "engine")?;
        let version = required_str(provide, "version")?;
        parts.push(format!("{engine}@{version}"));
    }
    Ok(parts.join(","))
}

fn format_wraps(package: &Value) -> Result<String, String> {
    let wraps = package
        .get("wraps")
        .and_then(Value::as_array)
        .ok_or_else(|| "invalid server response: missing `wraps`".to_string())?;
    let mut parts = Vec::with_capacity(wraps.len());
    for wrap in wraps {
        let engine = required_str(wrap, "engine")?;
        let version = required_str(wrap, "version")?;
        parts.push(format!("{engine}@{version}"));
    }
    Ok(parts.join(","))
}

fn format_tasks(engine: &Value) -> Result<String, String> {
    let tasks = engine
        .get("tasks")
        .and_then(Value::as_array)
        .ok_or_else(|| "invalid server response: missing `tasks`".to_string())?;
    let mut parts = Vec::with_capacity(tasks.len());
    for task in tasks {
        let value = task
            .as_str()
            .ok_or_else(|| "invalid server response: missing task name".to_string())?;
        parts.push(value);
    }
    Ok(parts.join(","))
}

fn format_engine_package(prefix: &str, package: &Value) -> Result<String, String> {
    let name = required_str(package, "name")?;
    let version = required_str(package, "version")?;
    let variant = nullable_str(package, "variant").unwrap_or("-");
    let provides = format_provides(package)?;
    let entrypoint = nullable_str(package, "entrypoint").unwrap_or("-");
    let digest = required_str(package, "digest")?;
    Ok(format!(
        "{prefix} {name} {version} variant={variant} provides={provides} entrypoint={entrypoint} digest={digest}"
    ))
}

fn format_driver_package(prefix: &str, package: &Value) -> Result<String, String> {
    let name = required_str(package, "name")?;
    let version = required_str(package, "version")?;
    let protocol = nullable_str(package, "protocol").unwrap_or("-");
    let wraps = format_wraps(package)?;
    let entrypoint = nullable_str(package, "entrypoint").unwrap_or("-");
    let digest = required_str(package, "digest")?;
    Ok(format!(
        "{prefix} {name} {version} protocol={protocol} wraps={wraps} entrypoint={entrypoint} digest={digest}"
    ))
}

pub(crate) async fn engine_show(name: &str, json_output: bool) -> ExitCode {
    finish(engine_show_inner(name, json_output).await)
}

async fn engine_show_inner(name: &str, json_output: bool) -> Result<(), String> {
    let client = ApiClient::new()?;
    let url = client.url(&["api", "v1", "engines", name])?;
    let response = client.get_json(&url).await?;
    if json_output {
        return print_json(&response);
    }
    let engine = response
        .get("engine")
        .filter(|value| !value.is_null())
        .ok_or_else(|| "invalid server response: missing `engine`".to_string())?;
    let engine_name = required_str(engine, "name")?;
    let protocol = required_str(engine, "protocol")?;
    let version_scheme = required_str(engine, "version_scheme")?;
    let tasks = format_tasks(engine)?;
    println!("{}", terminal_safe(&format!("engine {engine_name}")));
    println!(
        "{}",
        terminal_safe(&format!(
            "protocol={protocol} version_scheme={version_scheme} tasks={tasks}"
        ))
    );
    if let Some(driver) = engine.get("driver").filter(|value| !value.is_null()) {
        let driver_name = required_str(driver, "name")?;
        let driver_version = nullable_str(driver, "version").unwrap_or("-");
        println!(
            "{}",
            terminal_safe(&format!("driver={driver_name} version={driver_version}"))
        );
    }
    let installed = response
        .get("installed")
        .and_then(Value::as_array)
        .ok_or_else(|| "invalid server response: missing `installed`".to_string())?;
    if installed.is_empty() {
        println!("no engine packages installed");
    } else {
        for package in installed {
            println!(
                "{}",
                terminal_safe(&format_engine_package("package", package)?)
            );
        }
    }
    Ok(())
}

pub(crate) async fn driver_install(
    name: &str,
    version: Option<&str>,
    json_output: bool,
) -> ExitCode {
    finish(driver_install_inner(name, version, json_output).await)
}

async fn driver_install_inner(
    name: &str,
    version: Option<&str>,
    json_output: bool,
) -> Result<(), String> {
    let client = ApiClient::new()?;
    let url = client.url(&["api", "v1", "drivers", name, "install"])?;
    let response = match version {
        Some(version) => {
            let body = serde_json::json!({ "version": version });
            client.post_json(&url, &body).await?
        }
        None => client.post_empty(&url).await?,
    };
    if json_output {
        return print_json(&response);
    }
    let already_installed = response
        .get("already_installed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let package = response
        .get("package")
        .filter(|value| !value.is_null())
        .ok_or_else(|| "invalid server response: missing `package`".to_string())?;
    let package_name = required_str(package, "name")?;
    let package_version = required_str(package, "version")?;
    if already_installed {
        println!(
            "{}",
            terminal_safe(&format!(
                "driver package {package_name} {package_version} is already installed"
            ))
        );
        return Ok(());
    }
    let protocol = nullable_str(package, "protocol").unwrap_or("-");
    println!(
        "{}",
        terminal_safe(&format!(
            "installed driver package {package_name} {package_version} (protocol {protocol})"
        ))
    );
    Ok(())
}

pub(crate) async fn driver_list(json_output: bool) -> ExitCode {
    finish(driver_list_inner(json_output).await)
}

async fn driver_list_inner(json_output: bool) -> Result<(), String> {
    let client = ApiClient::new()?;
    let url = client.url(&["api", "v1", "drivers"])?;
    let response = client.get_json(&url).await?;
    if json_output {
        return print_json(&response);
    }
    let drivers = response
        .get("drivers")
        .and_then(Value::as_array)
        .ok_or_else(|| "invalid server response: missing `drivers`".to_string())?;
    if drivers.is_empty() {
        println!("no driver packages installed");
        return Ok(());
    }
    for package in drivers {
        println!(
            "{}",
            terminal_safe(&format_driver_package("driver", package)?)
        );
    }
    Ok(())
}

pub(crate) async fn driver_show(name: &str, json_output: bool) -> ExitCode {
    finish(driver_show_inner(name, json_output).await)
}

async fn driver_show_inner(name: &str, json_output: bool) -> Result<(), String> {
    let client = ApiClient::new()?;
    let url = client.url(&["api", "v1", "drivers", name])?;
    let response = client.get_json(&url).await?;
    if json_output {
        return print_json(&response);
    }
    let driver_name = required_str(&response, "driver")?;
    println!("{}", terminal_safe(&format!("driver {driver_name}")));
    let installed = response
        .get("installed")
        .and_then(Value::as_array)
        .ok_or_else(|| "invalid server response: missing `installed`".to_string())?;
    if installed.is_empty() {
        println!("no driver packages installed");
    } else {
        for package in installed {
            println!(
                "{}",
                terminal_safe(&format_driver_package("driver", package)?)
            );
        }
    }
    Ok(())
}

pub(crate) async fn package_list(json_output: bool) -> ExitCode {
    finish(package_list_inner(json_output).await)
}

async fn package_list_inner(json_output: bool) -> Result<(), String> {
    let client = ApiClient::new()?;
    let url = client.url(&["api", "v1", "packages"])?;
    let response = client.get_json(&url).await?;
    if json_output {
        return print_json(&response);
    }
    let packages = response
        .get("packages")
        .and_then(Value::as_array)
        .ok_or_else(|| "invalid server response: missing `packages`".to_string())?;
    if packages.is_empty() {
        println!("no packages installed");
        return Ok(());
    }
    for package in packages {
        let kind = required_str(package, "kind")?;
        let line = match kind {
            "engine" => format_engine_package("package engine", package)?,
            "driver" => format_driver_package("package driver", package)?,
            other => {
                return Err(format!(
                    "invalid server response: unknown package kind `{other}`"
                ));
            }
        };
        println!("{}", terminal_safe(&line));
    }
    Ok(())
}

pub(crate) async fn package_remove(
    kind: &str,
    name: &str,
    version: &str,
    json_output: bool,
) -> ExitCode {
    finish(package_remove_inner(kind, name, version, json_output).await)
}

async fn package_remove_inner(
    kind: &str,
    name: &str,
    version: &str,
    json_output: bool,
) -> Result<(), String> {
    let client = ApiClient::new()?;
    let url = client.url(&["api", "v1", "packages", kind, name, version])?;
    let response = client.delete_json(&url).await?;
    if json_output {
        print_json(&response)?;
    } else {
        println!(
            "{}",
            terminal_safe(&format!("removed package {kind} {name} {version}"))
        );
    }
    Ok(())
}

pub(crate) async fn pull(name: &str, dry_run: bool, json_output: bool) -> ExitCode {
    finish(pull_inner(name, dry_run, json_output).await)
}

async fn pull_inner(name: &str, dry_run: bool, json_output: bool) -> Result<(), String> {
    let client = ApiClient::new()?;
    let mut url = client.url(&["api", "v1", "models", "pull"])?;
    url.query_pairs_mut()
        .append_pair("dry_run", if dry_run { "true" } else { "false" });
    let body = serde_json::json!({
        "name": name,
        "definition": "catalog",
    });
    if dry_run {
        let plan = client.post_json(&url, &body).await?;
        if json_output {
            return print_json(&plan);
        }
        return print_pull_plan(&plan);
    }
    stream_pull(&client, &url, &body, json_output).await
}

async fn stream_pull(
    client: &ApiClient,
    url: &Url,
    body: &Value,
    json_output: bool,
) -> Result<(), String> {
    let response = client.post_stream(url, body).await?;
    stream_events(response, url, json_output).await
}

async fn stream_pull_stored(
    client: &ApiClient,
    name: &str,
    json_output: bool,
) -> Result<(), String> {
    let mut url = client.url(&["api", "v1", "models", "pull"])?;
    url.query_pairs_mut().append_pair("dry_run", "false");
    let body = serde_json::json!({
        "name": name,
        "definition": "stored",
    });
    stream_pull(client, &url, &body, json_output).await
}

fn print_pull_plan(plan: &Value) -> Result<(), String> {
    let model = required_str(plan, "model")?;
    let revision = nullable_str(plan, "revision").unwrap_or("-");
    println!("{}", terminal_safe(&format!("model: {model}")));
    println!("{}", terminal_safe(&format!("revision: {revision}")));
    let engine = plan
        .get("engine")
        .ok_or_else(|| "invalid server response: missing `engine`".to_string())?;
    let engine_name = required_str(engine, "engine")?;
    let engine_version = required_str(engine, "engine_version")?;
    let variant = nullable_str(engine, "variant").unwrap_or("-");
    let package = required_str(engine, "package")?;
    let package_version = required_str(engine, "package_version")?;
    let installed = engine
        .get("installed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let line = format!(
        "engine: {engine_name} {engine_version} variant={variant} package={package} {package_version} installed={}",
        if installed { "yes" } else { "no" }
    );
    println!("{}", terminal_safe(&line));
    if let Some(driver) = engine.get("driver").filter(|value| !value.is_null()) {
        let driver_name = required_str(driver, "name")?;
        let driver_version = required_str(driver, "version")?;
        let driver_installed = driver
            .get("installed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let line = format!(
            "driver: {driver_name} {driver_version} installed={}",
            if driver_installed { "yes" } else { "no" }
        );
        println!("{}", terminal_safe(&line));
    }
    let files = plan
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(|| "invalid server response: missing `files`".to_string())?;
    for file in files {
        let path = required_str(file, "path")?;
        let size = match file.get("size").and_then(Value::as_u64) {
            Some(size) => size.to_string(),
            None => "-".to_string(),
        };
        let sha256 = nullable_str(file, "sha256").unwrap_or("-");
        let line = format!("file: {path} size={size} sha256={sha256}");
        println!("{}", terminal_safe(&line));
    }
    Ok(())
}

pub(crate) async fn create(file: &Path, json_output: bool) -> ExitCode {
    finish(create_inner(file, json_output).await)
}

async fn create_inner(file: &Path, json_output: bool) -> Result<(), String> {
    let contents = std::fs::read_to_string(file)
        .map_err(|err| format!("failed to read {}: {err}", file.display()))?;
    let client = ApiClient::new()?;
    let url = client.url(&["api", "v1", "models"])?;
    let response = client.post_raw(&url, contents).await?;
    let name = required_str(&response, "name")?.to_string();
    stream_pull_stored(&client, &name, json_output).await
}

pub(crate) async fn list_models(json_output: bool) -> ExitCode {
    finish(list_models_inner(json_output).await)
}

async fn list_models_inner(json_output: bool) -> Result<(), String> {
    let client = ApiClient::new()?;
    let url = client.url(&["api", "v1", "models"])?;
    let response = client.get_json(&url).await?;
    if json_output {
        return print_json(&response);
    }
    let models = response
        .get("models")
        .and_then(Value::as_array)
        .ok_or_else(|| "invalid server response: missing `models`".to_string())?;
    if models.is_empty() {
        println!("no models installed");
        return Ok(());
    }
    for model in models {
        let name = required_str(model, "name")?;
        let engine = required_str(model, "engine")?;
        let engine_version = required_str(model, "engine_version")?;
        let variant = nullable_str(model, "variant").unwrap_or("-");
        let package = required_str(model, "package")?;
        let package_version = required_str(model, "package_version")?;
        let line = format!(
            "model {name} ({engine} {engine_version}, variant {variant}, package {package} {package_version})"
        );
        println!("{}", terminal_safe(&line));
    }
    Ok(())
}

pub(crate) async fn show_model(name: &str, json_output: bool) -> ExitCode {
    finish(show_model_inner(name, json_output).await)
}

async fn show_model_inner(name: &str, json_output: bool) -> Result<(), String> {
    let client = ApiClient::new()?;
    let url = client.url(&["api", "v1", "models", name])?;
    let response = client.get_json(&url).await?;
    if json_output {
        return print_json(&response);
    }
    let model_name = required_str(&response, "name")?;
    let installed = response
        .get("installed")
        .and_then(Value::as_bool)
        .ok_or_else(|| "invalid server response: missing boolean field `installed`".to_string())?;
    println!("{}", terminal_safe(&format!("name: {model_name}")));
    println!("{}", terminal_safe(&format!("installed: {installed}")));
    let definition = response
        .get("definition")
        .ok_or_else(|| "invalid server response: missing `definition`".to_string())?;
    let source_uri = definition
        .get("source")
        .and_then(|source| source.get("uri"))
        .and_then(Value::as_str)
        .ok_or_else(|| "invalid server response: missing `definition.source.uri`".to_string())?;
    if installed {
        let lock = response
            .get("lock")
            .ok_or_else(|| "invalid server response: missing `lock`".to_string())?;
        let engine = lock
            .get("engine")
            .ok_or_else(|| "invalid server response: missing `lock.engine`".to_string())?;
        let engine_name = required_str(engine, "engine")?;
        let engine_version = required_str(engine, "engine_version")?;
        let variant = required_str(engine, "variant")?;
        let package = engine
            .get("package")
            .ok_or_else(|| "invalid server response: missing `lock.engine.package`".to_string())?;
        let package_name = required_str(package, "name")?;
        let package_version = required_str(package, "version")?;
        println!(
            "{}",
            terminal_safe(&format!("engine: {engine_name} {engine_version}"))
        );
        println!("{}", terminal_safe(&format!("variant: {variant}")));
        println!(
            "{}",
            terminal_safe(&format!("package: {package_name} {package_version}"))
        );
        println!("{}", terminal_safe(&format!("source: {source_uri}")));
        let model_sources = lock
            .get("model_sources")
            .and_then(Value::as_array)
            .ok_or_else(|| "invalid server response: missing `lock.model_sources`".to_string())?;
        let mut files = 0usize;
        for model_source in model_sources {
            let entries = model_source
                .get("files")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    "invalid server response: missing `model_source.files`".to_string()
                })?;
            files += entries.len();
        }
        println!("{}", terminal_safe(&format!("files: {files}")));
    } else {
        let engine = definition
            .get("engine")
            .ok_or_else(|| "invalid server response: missing `definition.engine`".to_string())?;
        let engine_name = required_str(engine, "name")?;
        println!("{}", terminal_safe(&format!("engine: {engine_name}")));
        println!("{}", terminal_safe(&format!("source: {source_uri}")));
    }
    Ok(())
}

pub(crate) async fn remove_model(name: &str, json_output: bool) -> ExitCode {
    finish(remove_model_inner(name, json_output).await)
}

async fn remove_model_inner(name: &str, json_output: bool) -> Result<(), String> {
    let client = ApiClient::new()?;
    let url = client.url(&["api", "v1", "models", name])?;
    let response = client.delete_json(&url).await?;
    if json_output {
        print_json(&response)?;
    } else {
        println!("{}", terminal_safe(&format!("removed model {name}")));
    }
    Ok(())
}

pub(crate) async fn load_model(name: &str, json_output: bool) -> ExitCode {
    finish(load_model_inner(name, json_output).await)
}

async fn load_model_inner(name: &str, json_output: bool) -> Result<(), String> {
    let client = ApiClient::new()?;
    let url = client.url(&["api", "v1", "models", name, "load"])?;
    let response = client.post_empty(&url).await?;
    if json_output {
        print_json(&response)?;
    } else {
        let model = required_str(&response, "model")?;
        let pid = required_u64(&response, "pid")?;
        let port = required_u64(&response, "port")?;
        if let Some(driver) = response.get("driver").filter(|value| !value.is_null()) {
            let driver_name = required_str(driver, "name")?;
            let driver_version = required_str(driver, "version")?;
            let driver_pid = required_u64(driver, "pid")?;
            let driver_port = required_u64(driver, "port")?;
            let line = format!(
                "loaded model {model} (pid {pid}, port {port}) driver {driver_name} {driver_version} (pid {driver_pid}, port {driver_port})"
            );
            println!("{}", terminal_safe(&line));
        } else {
            let line = format!("loaded model {model} (pid {pid}, port {port})");
            println!("{}", terminal_safe(&line));
        }
    }
    Ok(())
}

pub(crate) async fn unload_model(name: &str, json_output: bool) -> ExitCode {
    finish(unload_model_inner(name, json_output).await)
}

async fn unload_model_inner(name: &str, json_output: bool) -> Result<(), String> {
    let client = ApiClient::new()?;
    let url = client.url(&["api", "v1", "models", name, "unload"])?;
    let response = client.post_empty(&url).await?;
    if json_output {
        print_json(&response)?;
    } else {
        println!("{}", terminal_safe(&format!("unloaded model {name}")));
    }
    Ok(())
}

pub(crate) async fn ps(json_output: bool) -> ExitCode {
    finish(ps_inner(json_output).await)
}

async fn ps_inner(json_output: bool) -> Result<(), String> {
    let client = ApiClient::new()?;
    let url = client.url(&["api", "v1", "ps"])?;
    let response = client.get_json(&url).await?;
    if json_output {
        return print_json(&response);
    }
    let models = response
        .get("models")
        .and_then(Value::as_array)
        .ok_or_else(|| "invalid server response: missing `models`".to_string())?;
    if models.is_empty() {
        println!("no models loaded");
        return Ok(());
    }
    for model in models {
        let name = required_str(model, "name")?;
        let pid = required_u64(model, "pid")?;
        let port = required_u64(model, "port")?;
        let engine = required_str(model, "engine")?;
        let engine_version = required_str(model, "engine_version")?;
        let variant = required_str(model, "variant")?;
        let package = required_str(model, "package")?;
        let package_version = required_str(model, "package_version")?;
        if let Some(driver) = model.get("driver").filter(|value| !value.is_null()) {
            let driver_name = required_str(driver, "name")?;
            let driver_version = required_str(driver, "version")?;
            let driver_pid = required_u64(driver, "pid")?;
            let driver_port = required_u64(driver, "port")?;
            let line = format!(
                "model {name} pid={pid} port={port} engine={engine} {engine_version} variant={variant} package={package} {package_version} driver={driver_name} {driver_version} driver_pid={driver_pid} driver_port={driver_port}"
            );
            println!("{}", terminal_safe(&line));
        } else {
            let line = format!(
                "model {name} pid={pid} port={port} engine={engine} {engine_version} variant={variant} package={package} {package_version}"
            );
            println!("{}", terminal_safe(&line));
        }
    }
    Ok(())
}

pub(crate) async fn jobs_list(json_output: bool) -> ExitCode {
    finish(jobs_list_inner(json_output).await)
}

async fn jobs_list_inner(json_output: bool) -> Result<(), String> {
    let client = ApiClient::new()?;
    let url = client.url(&["v1", "jobs"])?;
    let response = client.get_json(&url).await?;
    if json_output {
        return print_json(&response);
    }
    let jobs = response
        .get("jobs")
        .and_then(Value::as_array)
        .ok_or_else(|| "invalid server response: missing `jobs`".to_string())?;
    if jobs.is_empty() {
        println!("no jobs");
        return Ok(());
    }
    for job in jobs {
        print_job_summary(job)?;
    }
    Ok(())
}

pub(crate) async fn jobs_show(id: &str, json_output: bool) -> ExitCode {
    finish(jobs_show_inner(id, json_output).await)
}

async fn jobs_show_inner(id: &str, json_output: bool) -> Result<(), String> {
    let client = ApiClient::new()?;
    let url = client.url(&["v1", "jobs", id])?;
    let response = client.get_json(&url).await?;
    if json_output {
        return print_json(&response);
    }
    print_job_detail(&response)
}

pub(crate) async fn jobs_follow(id: &str, json_output: bool) -> ExitCode {
    finish(jobs_follow_inner(id, json_output).await)
}

async fn jobs_follow_inner(id: &str, json_output: bool) -> Result<(), String> {
    let client = ApiClient::new()?;
    let url = client.url(&["v1", "jobs", id, "events"])?;
    let response = client.get_stream(&url).await?;
    stream_job_events(response, &url, json_output).await
}

pub(crate) async fn jobs_cancel(id: &str, json_output: bool) -> ExitCode {
    finish(jobs_cancel_inner(id, json_output).await)
}

async fn jobs_cancel_inner(id: &str, json_output: bool) -> Result<(), String> {
    let client = ApiClient::new()?;
    let url = client.url(&["v1", "jobs", id, "cancel"])?;
    let response = client.post_empty(&url).await?;
    if json_output {
        return print_json(&response);
    }
    let job_id = required_str(&response, "id")?;
    let status = required_str(&response, "status")?;
    if status == "cancelled" {
        println!("{}", terminal_safe(&format!("cancelled job {job_id}")));
    } else {
        println!("{}", terminal_safe(&format!("job {job_id} is {status}")));
    }
    Ok(())
}

pub(crate) async fn prune(older_than: Option<u64>, json_output: bool) -> ExitCode {
    finish(prune_inner(older_than, json_output).await)
}

async fn prune_inner(older_than: Option<u64>, json_output: bool) -> Result<(), String> {
    let client = ApiClient::new()?;
    let url = client.url(&["api", "v1", "prune"])?;
    let body = match older_than {
        Some(seconds) => serde_json::json!({"older_than_secs": seconds}),
        None => serde_json::json!({}),
    };
    let response = client.post_json(&url, &body).await?;
    if json_output {
        return print_json(&response);
    }
    let removed = response
        .get("removed")
        .and_then(Value::as_array)
        .ok_or_else(|| "invalid server response: missing `removed`".to_string())?;
    if removed.is_empty() {
        println!("nothing to prune");
        return Ok(());
    }
    for item in removed {
        let id = item
            .as_str()
            .ok_or_else(|| "invalid server response: `removed` must contain strings".to_string())?;
        println!("{}", terminal_safe(&format!("removed job {id}")));
    }
    Ok(())
}

fn print_job_summary(job: &Value) -> Result<(), String> {
    let id = required_str(job, "id")?;
    let status = required_str(job, "status")?;
    let model = required_str(job, "model")?;
    let task = required_str(job, "task")?;
    let percent = required_progress_percent(job)?;
    let line = format!("job {id} {status} progress={percent}% model={model} task={task}");
    println!("{}", terminal_safe(&line));
    Ok(())
}

fn print_job_detail(job: &Value) -> Result<(), String> {
    let id = required_str(job, "id")?;
    let model = required_str(job, "model")?;
    let task = required_str(job, "task")?;
    let status = required_str(job, "status")?;
    let percent = required_progress_percent(job)?;
    let created_at = required_u64(job, "created_at")?;
    println!("{}", terminal_safe(&format!("id: {id}")));
    println!("{}", terminal_safe(&format!("model: {model}")));
    println!("{}", terminal_safe(&format!("task: {task}")));
    println!("{}", terminal_safe(&format!("status: {status}")));
    println!("{}", terminal_safe(&format!("progress: {percent}%")));
    println!("{}", terminal_safe(&format!("created_at: {created_at}")));
    println!(
        "{}",
        terminal_safe(&format!(
            "started_at: {}",
            dash_number(job.get("started_at"))
        ))
    );
    println!(
        "{}",
        terminal_safe(&format!(
            "finished_at: {}",
            dash_number(job.get("finished_at"))
        ))
    );
    println!(
        "{}",
        terminal_safe(&format!("error: {}", dash(nullable_str(job, "error"))))
    );
    let files = job
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(|| "invalid server response: missing `files`".to_string())?;
    println!("{}", terminal_safe(&format!("files: {}", files.len())));
    for file in files {
        let index = required_u64(file, "index")?;
        let filename = required_str(file, "filename")?;
        let content_type = required_str(file, "content_type")?;
        let size = required_u64(file, "size")?;
        let sha256 = required_str(file, "sha256")?;
        let url = required_str(file, "url")?;
        let line = format!(
            "file {index}: {filename} ({content_type}, {size} bytes, sha256:{sha256}) {url}"
        );
        println!("{}", terminal_safe(&line));
    }
    Ok(())
}

fn required_progress_percent(job: &Value) -> Result<u64, String> {
    let progress = job
        .get("progress")
        .and_then(Value::as_f64)
        .ok_or_else(|| "invalid server response: missing number field `progress`".to_string())?;
    Ok((progress.clamp(0.0, 1.0) * 100.0).round() as u64)
}

fn dash_number(value: Option<&Value>) -> String {
    match value.and_then(Value::as_u64) {
        Some(number) => number.to_string(),
        None => "-".to_string(),
    }
}

async fn stream_job_events(
    response: reqwest::Response,
    url: &Url,
    json_output: bool,
) -> Result<(), String> {
    let mut stream = response.bytes_stream();
    let mut buffer = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|err| format!("request to {url} failed: {err}"))?;
        buffer.extend_from_slice(&chunk);
        while let Some(position) = buffer.iter().position(|byte| *byte == b'\n') {
            let mut line: Vec<u8> = buffer.drain(..=position).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.is_empty() {
                continue;
            }
            handle_job_event_line(&line, json_output)?;
        }
    }
    if !buffer.is_empty() {
        if buffer.last() == Some(&b'\r') {
            buffer.pop();
        }
        if !buffer.is_empty() {
            handle_job_event_line(&buffer, json_output)?;
        }
    }
    Ok(())
}

fn handle_job_event_line(bytes: &[u8], json_output: bool) -> Result<(), String> {
    let line = std::str::from_utf8(bytes).map_err(|err| format!("invalid SSE stream: {err}"))?;
    let Some(rest) = line.strip_prefix("data:") else {
        return Ok(());
    };
    let payload = rest.trim();
    if payload.is_empty() || payload == "[DONE]" {
        return Ok(());
    }
    let job: Value =
        serde_json::from_str(payload).map_err(|err| format!("invalid SSE data: {err}"))?;
    if json_output {
        println!("{payload}");
        return Ok(());
    }
    let id = required_str(&job, "id")?;
    let status = required_str(&job, "status")?;
    let percent = required_progress_percent(&job)?;
    if let Some(error) = nullable_str(&job, "error") {
        let line = format!("job {id}: {status} progress={percent}% error: {error}");
        println!("{}", terminal_safe(&line));
    } else {
        let line = format!("job {id}: {status} progress={percent}%");
        println!("{}", terminal_safe(&line));
    }
    Ok(())
}

async fn stream_events(
    response: reqwest::Response,
    url: &Url,
    json_output: bool,
) -> Result<(), String> {
    let mut stream = response.bytes_stream();
    let mut buffer = Vec::new();
    let mut percent_marks: HashMap<String, u64> = HashMap::new();
    let mut byte_marks: HashMap<String, u64> = HashMap::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|err| format!("request to {url} failed: {err}"))?;
        buffer.extend_from_slice(&chunk);
        while let Some(position) = buffer.iter().position(|byte| *byte == b'\n') {
            let mut line: Vec<u8> = buffer.drain(..=position).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.is_empty() {
                continue;
            }
            handle_event_line(&line, json_output, &mut percent_marks, &mut byte_marks)?;
        }
    }
    if !buffer.is_empty() {
        if buffer.last() == Some(&b'\r') {
            buffer.pop();
        }
        if !buffer.is_empty() {
            handle_event_line(&buffer, json_output, &mut percent_marks, &mut byte_marks)?;
        }
    }
    Ok(())
}

fn handle_event_line(
    bytes: &[u8],
    json_output: bool,
    percent_marks: &mut HashMap<String, u64>,
    byte_marks: &mut HashMap<String, u64>,
) -> Result<(), String> {
    let line = std::str::from_utf8(bytes).map_err(|err| format!("invalid NDJSON stream: {err}"))?;
    if json_output {
        println!("{line}");
    }
    let event: Value =
        serde_json::from_str(line).map_err(|err| format!("invalid NDJSON event: {err}"))?;
    let kind = required_str(&event, "event")?;
    if kind == "error" {
        return Err(required_str(&event, "message")?.to_string());
    }
    if json_output {
        return Ok(());
    }
    match kind {
        "file_start" => print_file_start(&event)?,
        "progress" => print_progress(&event, percent_marks, byte_marks)?,
        "file_done" => print_file_done(&event)?,
        "complete" => print_complete(&event)?,
        _ => {}
    }
    Ok(())
}

fn print_file_start(event: &Value) -> Result<(), String> {
    let path = required_str(event, "path")?;
    let line = match event.get("size").and_then(Value::as_u64) {
        Some(size) => format!("fetching {path} ({size} bytes)"),
        None => format!("fetching {path}"),
    };
    println!("{}", terminal_safe(&line));
    Ok(())
}

fn print_progress(
    event: &Value,
    percent_marks: &mut HashMap<String, u64>,
    byte_marks: &mut HashMap<String, u64>,
) -> Result<(), String> {
    let path = required_str(event, "path")?;
    let downloaded = event
        .get("downloaded")
        .and_then(Value::as_u64)
        .ok_or_else(|| "invalid server response: missing `downloaded`".to_string())?;
    match event.get("total").and_then(Value::as_u64) {
        Some(total) => {
            let percent = downloaded
                .saturating_mul(100)
                .checked_div(total)
                .unwrap_or(0);
            if percent_marks.get(path).copied() != Some(percent) {
                println!(
                    "{}",
                    terminal_safe(&format!(
                        "progress {path}: {percent}% ({downloaded}/{total})"
                    ))
                );
                percent_marks.insert(path.to_string(), percent);
            }
        }
        None => {
            let should_print = match byte_marks.get(path).copied() {
                None => true,
                Some(mark) => downloaded >= mark.saturating_add(UNKNOWN_PROGRESS_THRESHOLD),
            };
            if should_print {
                println!(
                    "{}",
                    terminal_safe(&format!("progress {path}: {downloaded} bytes"))
                );
                byte_marks.insert(path.to_string(), downloaded);
            }
        }
    }
    Ok(())
}

fn print_file_done(event: &Value) -> Result<(), String> {
    let path = required_str(event, "path")?;
    let sha256 = required_str(event, "sha256")?;
    let size = event
        .get("size")
        .and_then(Value::as_u64)
        .ok_or_else(|| "invalid server response: missing `size`".to_string())?;
    let reused = event
        .get("reused")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if reused {
        println!(
            "{}",
            terminal_safe(&format!("reused {path} ({size} bytes, sha256:{sha256})"))
        );
    } else {
        println!(
            "{}",
            terminal_safe(&format!("stored {path} ({size} bytes, sha256:{sha256})"))
        );
    }
    Ok(())
}

fn print_complete(event: &Value) -> Result<(), String> {
    let model = required_str(event, "model")?;
    let engine = required_str(event, "engine")?;
    let engine_version = required_str(event, "engine_version")?;
    let variant = required_str(event, "variant")?;
    let package = required_str(event, "package")?;
    let package_version = required_str(event, "package_version")?;
    if let Some(driver) = event.get("driver").filter(|value| !value.is_null()) {
        let driver_name = required_str(driver, "name")?;
        let driver_version = required_str(driver, "version")?;
        let line = format!(
            "pulled {model} ({engine} {engine_version}, variant {variant}, package {package} {package_version}, driver {driver_name} {driver_version})"
        );
        println!("{}", terminal_safe(&line));
    } else {
        let line = format!(
            "pulled {model} ({engine} {engine_version}, variant {variant}, package {package} {package_version})"
        );
        println!("{}", terminal_safe(&line));
    }
    Ok(())
}

fn print_json(value: &Value) -> Result<(), String> {
    let output = serde_json::to_string_pretty(value)
        .map_err(|err| format!("failed to serialize response: {err}"))?;
    println!("{output}");
    Ok(())
}

fn required_str<'a>(value: &'a Value, key: &str) -> Result<&'a str, String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("invalid server response: missing string field `{key}`"))
}

fn required_u64(value: &Value, key: &str) -> Result<u64, String> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("invalid server response: missing number field `{key}`"))
}

fn nullable_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn dash(value: Option<&str>) -> &str {
    value.unwrap_or("-")
}
