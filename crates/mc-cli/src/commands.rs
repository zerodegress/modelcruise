use std::collections::HashMap;
use std::path::Path;
use std::process::ExitCode;

use futures_util::StreamExt;
use reqwest::Url;
use serde_json::Value;

use crate::client::ApiClient;
use crate::fail;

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
        println!("added source {id}");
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
        println!(
            "source {id}: {git} ref={} root={} cached={cached} commit={}",
            dash(git_ref),
            dash(root),
            dash(commit)
        );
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
    println!("updated source {id} (commit {commit})");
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
        println!("removed source {id}");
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
        println!("engine package {package_name} {package_version} is already installed");
        return Ok(());
    }
    let package_variant = nullable_str(package, "variant").unwrap_or("-");
    let engine = required_str(&response, "engine")?;
    let engine_version = required_str(&response, "engine_version")?;
    println!(
        "installed engine package {package_name} {package_version} (variant {package_variant}, engine {engine} {engine_version})"
    );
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
        let name = required_str(package, "name")?;
        let version = required_str(package, "version")?;
        let variant = nullable_str(package, "variant").unwrap_or("-");
        let provides = format_provides(package)?;
        let entrypoint = nullable_str(package, "entrypoint").unwrap_or("-");
        let digest = required_str(package, "digest")?;
        println!(
            "package {name} {version} variant={variant} provides={provides} entrypoint={entrypoint} digest={digest}"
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
    println!("model: {model}");
    println!("revision: {revision}");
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
    println!(
        "engine: {engine_name} {engine_version} variant={variant} package={package} {package_version} installed={}",
        if installed { "yes" } else { "no" }
    );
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
        println!("file: {path} size={size} sha256={sha256}");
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
        println!(
            "model {name} ({engine} {engine_version}, variant {variant}, package {package} {package_version})"
        );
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
    println!("name: {model_name}");
    println!("installed: {installed}");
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
        println!("engine: {engine_name} {engine_version}");
        println!("variant: {variant}");
        println!("package: {package_name} {package_version}");
        println!("source: {source_uri}");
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
        println!("files: {files}");
    } else {
        let engine = definition
            .get("engine")
            .ok_or_else(|| "invalid server response: missing `definition.engine`".to_string())?;
        let engine_name = required_str(engine, "name")?;
        println!("engine: {engine_name}");
        println!("source: {source_uri}");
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
        println!("removed model {name}");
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
        println!("loaded model {model} (pid {pid}, port {port})");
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
        println!("unloaded model {name}");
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
        println!(
            "model {name} pid={pid} port={port} engine={engine} {engine_version} variant={variant} package={package} {package_version}"
        );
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
    match event.get("size").and_then(Value::as_u64) {
        Some(size) => println!("fetching {path} ({size} bytes)"),
        None => println!("fetching {path}"),
    }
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
                println!("progress {path}: {percent}% ({downloaded}/{total})");
                percent_marks.insert(path.to_string(), percent);
            }
        }
        None => {
            let should_print = match byte_marks.get(path).copied() {
                None => true,
                Some(mark) => downloaded >= mark.saturating_add(UNKNOWN_PROGRESS_THRESHOLD),
            };
            if should_print {
                println!("progress {path}: {downloaded} bytes");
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
        println!("reused {path} ({size} bytes, sha256:{sha256})");
    } else {
        println!("stored {path} ({size} bytes, sha256:{sha256})");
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
    println!(
        "pulled {model} ({engine} {engine_version}, variant {variant}, package {package} {package_version})"
    );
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
