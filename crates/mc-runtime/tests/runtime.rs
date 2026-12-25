use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;
use std::time::Instant;

use mc_core::config::parse_toml;
use mc_core::engine::EngineDefinition;
use mc_core::engine::ExecConfig;
use mc_core::engine::LifecycleConfig;
use mc_core::engine::ParamSpec;
use mc_core::engine::Protocol;
use mc_core::engine::VersionSchemeName;
use mc_core::model::ResourcesConfig;
use mc_core::model::Task;
use mc_runtime::LoadRequest;
use mc_runtime::ProcessInfo;
use mc_runtime::Runtime;
use mc_runtime::RuntimeError;
use nix::errno::Errno;
use nix::sys::signal::Signal;
use nix::sys::signal::kill;
use nix::unistd::Pid;
use serde_json::json;
use tempfile::TempDir;
use tempfile::tempdir;
use tokio::net::TcpListener;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::ResponseTemplate;
use wiremock::matchers::method;
use wiremock::matchers::path;

const SLEEP_SCRIPT: &str = "echo engine-stub; exec sleep 30";

fn fixture_engine(
    command: &[&str],
    ready_path: Option<&str>,
    ready_timeout_secs: u64,
    shutdown_grace_secs: u64,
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
            command: command.iter().map(|item| item.to_string()).collect(),
            args: Vec::new(),
        },
        params: BTreeMap::new(),
        lifecycle: LifecycleConfig {
            ready_path: ready_path.map(|path| path.to_string()),
            ready_timeout_secs: Some(ready_timeout_secs),
            shutdown_grace_secs: Some(shutdown_grace_secs),
            max_in_flight: None,
        },
        resources: ResourcesConfig::default(),
    }
}

fn dummy_engine(
    ready_path: Option<&str>,
    ready_timeout_secs: u64,
    shutdown_grace_secs: u64,
) -> EngineDefinition {
    fixture_engine(
        &["/bin/sh", "-c", SLEEP_SCRIPT],
        ready_path,
        ready_timeout_secs,
        shutdown_grace_secs,
    )
}

fn load_request(
    model: &str,
    engine: EngineDefinition,
    port: Option<u16>,
    temp: &TempDir,
) -> LoadRequest {
    LoadRequest {
        model: model.to_string(),
        engine,
        engine_config: BTreeMap::new(),
        engine_bin: temp.path().join("engine-bin"),
        model_primary: temp.path().join("model.gguf"),
        logs_dir: temp.path().join("logs"),
        port,
    }
}

async fn mount_health(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200))
        .mount(server)
        .await;
}

fn process_gone(pid: u32) -> bool {
    matches!(
        kill(Pid::from_raw(pid as i32), None::<Signal>),
        Err(Errno::ESRCH)
    )
}

fn unused_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

async fn wait_for_log(logs_dir: &Path, model: &str, predicate: impl Fn(&str) -> bool) -> String {
    let path = logs_dir.join(format!("{model}.log"));
    for _ in 0..250 {
        if let Ok(content) = tokio::fs::read_to_string(&path).await
            && predicate(&content)
        {
            return content;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("log file for model `{model}` did not reach the expected content");
}

async fn wait_for_model_count(runtime: &Runtime, expected: usize) -> Vec<ProcessInfo> {
    for _ in 0..100 {
        let models = runtime.list().await;
        if models.len() == expected {
            return models;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    runtime.list().await
}

async fn read_pid_file(path: &Path) -> u32 {
    for _ in 0..100 {
        if let Ok(text) = tokio::fs::read_to_string(path).await
            && let Ok(pid) = text.trim().parse::<u32>()
        {
            return pid;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("pid file was not written: {}", path.display());
}

fn not_loaded_model(result: Result<reqwest::Response, RuntimeError>) -> String {
    match result {
        Err(RuntimeError::NotLoaded { model }) => model,
        Err(other) => panic!("expected NotLoaded error, got {other:?}"),
        Ok(_) => panic!("expected NotLoaded error, got a response"),
    }
}

#[tokio::test]
async fn load_starts_engine_and_redirects_output_to_log() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    assert!(runtime.list().await.is_empty());
    let port = server.address().port();
    let info = runtime
        .load(load_request(
            "example-model",
            dummy_engine(Some("/health"), 5, 1),
            Some(port),
            &temp,
        ))
        .await
        .unwrap();
    assert_eq!(info.model, "example-model");
    assert!(info.pid > 0);
    assert_eq!(info.port, port);
    let logs_dir = temp.path().join("logs");
    let log = wait_for_log(&logs_dir, "example-model", |content| {
        content.contains("engine-stub")
    })
    .await;
    assert!(log.contains("engine-stub"));
    let requests = server.received_requests().await.unwrap();
    assert!(!requests.is_empty());
    assert!(
        requests
            .iter()
            .all(|request| { request.method.as_str() == "GET" && request.url.path() == "/health" })
    );
    runtime.unload("example-model").await.unwrap();
    assert!(process_gone(info.pid));
}

#[tokio::test]
async fn load_redirects_stderr_to_the_same_log() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let engine = fixture_engine(
        &[
            "/bin/sh",
            "-c",
            "echo engine-stdout; echo engine-stderr >&2; exec sleep 30",
        ],
        Some("/health"),
        5,
        1,
    );
    let info = runtime
        .load(load_request(
            "example-model",
            engine,
            Some(server.address().port()),
            &temp,
        ))
        .await
        .unwrap();
    let logs_dir = temp.path().join("logs");
    let log = wait_for_log(&logs_dir, "example-model", |content| {
        content.contains("engine-stdout") && content.contains("engine-stderr")
    })
    .await;
    assert!(log.contains("engine-stdout"));
    assert!(log.contains("engine-stderr"));
    runtime.unload("example-model").await.unwrap();
    assert!(process_gone(info.pid));
}

#[tokio::test]
async fn load_is_idempotent_for_a_running_model() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let request = load_request(
        "example-model",
        dummy_engine(Some("/health"), 5, 1),
        Some(server.address().port()),
        &temp,
    );
    let first = runtime.load(request.clone()).await.unwrap();
    let second = runtime.load(request).await.unwrap();
    assert_eq!(first, second);
    assert_eq!(runtime.list().await, vec![first.clone()]);
    runtime.unload("example-model").await.unwrap();
    assert!(process_gone(first.pid));
    let error = runtime.unload("example-model").await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "engine for model `example-model` is not loaded"
    );
}

#[tokio::test]
async fn concurrent_load_same_model_starts_one_process() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let request = load_request(
        "example-model",
        dummy_engine(Some("/health"), 5, 1),
        Some(server.address().port()),
        &temp,
    );
    let (first, second) = tokio::join!(runtime.load(request.clone()), runtime.load(request));
    let first = first.unwrap();
    let second = second.unwrap();
    assert_eq!(first, second);
    assert_eq!(runtime.list().await, vec![first.clone()]);
    runtime.unload("example-model").await.unwrap();
    assert!(process_gone(first.pid));
}

#[tokio::test]
async fn load_restarts_after_process_exits() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let request = load_request(
        "example-model",
        dummy_engine(Some("/health"), 5, 1),
        Some(server.address().port()),
        &temp,
    );
    let first = runtime.load(request.clone()).await.unwrap();
    kill(Pid::from_raw(first.pid as i32), Signal::SIGKILL).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let second = runtime.load(request).await.unwrap();
    assert_ne!(second.pid, first.pid);
    assert!(process_gone(first.pid));
    assert!(!process_gone(second.pid));
    assert_eq!(runtime.list().await, vec![second.clone()]);
    runtime.unload("example-model").await.unwrap();
    assert!(process_gone(second.pid));
}

#[tokio::test]
async fn list_reaps_exited_processes_and_sorts_by_model() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let port = server.address().port();
    let zeta = runtime
        .load(load_request(
            "zeta-model",
            dummy_engine(Some("/health"), 5, 1),
            Some(port),
            &temp,
        ))
        .await
        .unwrap();
    let alpha = runtime
        .load(load_request(
            "alpha-model",
            dummy_engine(Some("/health"), 5, 1),
            Some(port),
            &temp,
        ))
        .await
        .unwrap();
    assert_eq!(runtime.list().await, vec![alpha.clone(), zeta.clone()]);
    kill(Pid::from_raw(zeta.pid as i32), Signal::SIGKILL).unwrap();
    assert_eq!(wait_for_model_count(&runtime, 1).await, vec![alpha.clone()]);
    assert!(process_gone(zeta.pid));
    assert!(!process_gone(alpha.pid));
    runtime.unload("alpha-model").await.unwrap();
    assert!(process_gone(alpha.pid));
}

#[tokio::test]
async fn load_renders_request_placeholders_into_the_command() {
    let temp = tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let runtime = Runtime::new().unwrap();
    let definition = fixture_engine(
        &[
            "/bin/sh",
            "-c",
            "echo engine-stub {engine.bin} {model.primary} {model.name} {host} {port}; exec sleep 30",
        ],
        None,
        5,
        1,
    );
    let info = runtime
        .load(load_request(
            "placeholder-model",
            definition,
            Some(port),
            &temp,
        ))
        .await
        .unwrap();
    assert_eq!(info.port, port);
    let expected = format!(
        "engine-stub {} {} placeholder-model 127.0.0.1 {port}",
        temp.path().join("engine-bin").display(),
        temp.path().join("model.gguf").display()
    );
    let logs_dir = temp.path().join("logs");
    let log = wait_for_log(&logs_dir, "placeholder-model", |content| {
        content.contains(expected.as_str())
    })
    .await;
    assert!(
        log.lines().any(|line| line == expected.as_str()),
        "unexpected log content: {log:?}"
    );
    runtime.unload("placeholder-model").await.unwrap();
    assert!(process_gone(info.pid));
    drop(listener);
}

#[tokio::test]
async fn load_forwards_engine_config_to_parameter_flags() {
    let temp = tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let runtime = Runtime::new().unwrap();
    let mut definition = fixture_engine(
        &[
            "/bin/sh",
            "-c",
            "echo engine-stub \"$0\" \"$@\"; exec sleep 30",
        ],
        None,
        5,
        1,
    );
    definition.params.insert(
        "ctx".to_string(),
        parse_toml::<ParamSpec>(
            "type = \"integer\"\ndefault = 4096\nmin = 512\nflag = \"--ctx-size\"",
        )
        .unwrap(),
    );
    let mut request = load_request("example-model", definition, Some(port), &temp);
    let value: toml::Value = toml::from_str("ctx = 2048").unwrap();
    request.engine_config = value.as_table().unwrap().clone().into_iter().collect();
    let info = runtime.load(request).await.unwrap();
    let logs_dir = temp.path().join("logs");
    let log = wait_for_log(&logs_dir, "example-model", |content| {
        content.contains("engine-stub --ctx-size 2048")
    })
    .await;
    assert!(
        log.contains("engine-stub --ctx-size 2048"),
        "unexpected log content: {log:?}"
    );
    runtime.unload("example-model").await.unwrap();
    assert!(process_gone(info.pid));
    drop(listener);
}

#[tokio::test]
async fn load_reports_process_that_exits_before_ready() {
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let definition = fixture_engine(&["/bin/sh", "-c", "exit 3"], None, 5, 1);
    let error = runtime
        .load(load_request(
            "example-model",
            definition,
            Some(unused_port()),
            &temp,
        ))
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "engine process for model `example-model` exited before becoming ready"
    );
    match error {
        RuntimeError::Exited { model } => assert_eq!(model, "example-model"),
        other => panic!("expected Exited error, got {other:?}"),
    }
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn load_times_out_when_engine_never_becomes_ready() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let pid_file = temp.path().join("engine.pid");
    let script = format!(
        "echo $$ > '{}'; echo engine-stub; exec sleep 30",
        pid_file.display()
    );
    let definition = fixture_engine(&["/bin/sh", "-c", script.as_str()], Some("/health"), 1, 1);
    let error = runtime
        .load(load_request(
            "example-model",
            definition,
            Some(server.address().port()),
            &temp,
        ))
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "engine for model `example-model` did not become ready within 1 seconds"
    );
    match error {
        RuntimeError::ReadyTimeout {
            model,
            timeout_secs,
        } => {
            assert_eq!(model, "example-model");
            assert_eq!(timeout_secs, 1);
        }
        other => panic!("expected ReadyTimeout error, got {other:?}"),
    }
    let pid = read_pid_file(&pid_file).await;
    assert!(process_gone(pid));
    assert!(runtime.list().await.is_empty());
    let requests = server.received_requests().await.unwrap();
    assert!(
        requests
            .iter()
            .any(|request| request.url.path() == "/health")
    );
}

#[tokio::test]
async fn load_reports_invalid_engine_command() {
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let definition = fixture_engine(&["{engine.bin}", "{bogus}"], Some("/health"), 5, 1);
    let error = runtime
        .load(load_request(
            "example-model",
            definition,
            Some(unused_port()),
            &temp,
        ))
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "engine command for model `example-model` is invalid: unknown placeholder `{bogus}` in engine command"
    );
    match error {
        RuntimeError::Command { model, message } => {
            assert_eq!(model, "example-model");
            assert!(message.contains("unknown placeholder"));
        }
        other => panic!("expected Command error, got {other:?}"),
    }
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn load_reports_spawn_failure() {
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let missing = temp.path().join("missing-engine-bin");
    let missing_text = missing.display().to_string();
    let definition = fixture_engine(&[missing_text.as_str()], Some("/health"), 5, 1);
    let error = runtime
        .load(load_request(
            "example-model",
            definition,
            Some(unused_port()),
            &temp,
        ))
        .await
        .unwrap_err();
    let display = error.to_string();
    assert!(
        display.starts_with("failed to start engine process for model `example-model`:"),
        "unexpected message: {display}"
    );
    match error {
        RuntimeError::Spawn { model, message } => {
            assert_eq!(model, "example-model");
            assert!(!message.is_empty(), "spawn error message was empty");
        }
        other => panic!("expected Spawn error, got {other:?}"),
    }
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn load_reports_io_when_log_directory_cannot_be_created() {
    let temp = tempdir().unwrap();
    std::fs::write(temp.path().join("logs"), b"not a directory").unwrap();
    let runtime = Runtime::new().unwrap();
    let error = runtime
        .load(load_request(
            "example-model",
            dummy_engine(Some("/health"), 5, 1),
            Some(unused_port()),
            &temp,
        ))
        .await
        .unwrap_err();
    let display = error.to_string();
    assert!(
        display.starts_with("engine runtime error: "),
        "unexpected message: {display}"
    );
    assert!(display.contains("log"), "unexpected message: {display}");
    match error {
        RuntimeError::Io { message } => assert!(!message.is_empty()),
        other => panic!("expected Io error, got {other:?}"),
    }
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn unload_terminates_process_and_unknown_model_is_not_loaded() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let info = runtime
        .load(load_request(
            "example-model",
            dummy_engine(Some("/health"), 5, 1),
            Some(server.address().port()),
            &temp,
        ))
        .await
        .unwrap();
    runtime.unload("example-model").await.unwrap();
    assert!(process_gone(info.pid));
    assert!(runtime.list().await.is_empty());
    let error = runtime.unload("example-model").await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "engine for model `example-model` is not loaded"
    );
    let error = runtime.unload("missing-model").await.unwrap_err();
    match error {
        RuntimeError::NotLoaded { model } => assert_eq!(model, "missing-model"),
        other => panic!("expected NotLoaded error, got {other:?}"),
    }
}

#[tokio::test]
async fn unload_escalates_to_sigkill_after_shutdown_grace() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let definition = fixture_engine(
        &[
            "/bin/sh",
            "-c",
            "trap \"\" TERM; echo engine-stub; exec sleep 30",
        ],
        Some("/health"),
        5,
        1,
    );
    let info = runtime
        .load(load_request(
            "example-model",
            definition,
            Some(server.address().port()),
            &temp,
        ))
        .await
        .unwrap();
    let logs_dir = temp.path().join("logs");
    wait_for_log(&logs_dir, "example-model", |content| {
        content.contains("engine-stub")
    })
    .await;
    let started = Instant::now();
    runtime.unload("example-model").await.unwrap();
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(900),
        "unload returned after {elapsed:?}"
    );
    assert!(process_gone(info.pid));
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn shutdown_cleans_every_loaded_process() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let port = server.address().port();
    let alpha = runtime
        .load(load_request(
            "alpha-model",
            dummy_engine(Some("/health"), 5, 1),
            Some(port),
            &temp,
        ))
        .await
        .unwrap();
    let zeta = runtime
        .load(load_request(
            "zeta-model",
            dummy_engine(Some("/health"), 5, 1),
            Some(port),
            &temp,
        ))
        .await
        .unwrap();
    assert_eq!(runtime.list().await.len(), 2);
    runtime.shutdown().await;
    assert!(runtime.list().await.is_empty());
    assert!(process_gone(alpha.pid));
    assert!(process_gone(zeta.pid));
    let error = runtime.unload("alpha-model").await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "engine for model `alpha-model` is not loaded"
    );
    runtime.shutdown().await;
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn chat_forwards_json_request_and_returns_response() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let completion = json!({
        "id": "chatcmpl-1",
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "hello"},
            "finish_reason": "stop"
        }]
    });
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(completion.clone()))
        .mount(&server)
        .await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let info = runtime
        .load(load_request(
            "example-model",
            dummy_engine(Some("/health"), 5, 1),
            Some(server.address().port()),
            &temp,
        ))
        .await
        .unwrap();
    let body = json!({
        "model": "example-model",
        "messages": [{"role": "user", "content": "hello"}],
        "stream": false
    });
    let response = runtime.chat("example-model", &body).await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(
        content_type.starts_with("application/json"),
        "unexpected content type: {content_type}"
    );
    let echoed = response.json::<serde_json::Value>().await.unwrap();
    assert_eq!(echoed, completion);
    let requests = server.received_requests().await.unwrap();
    let posts: Vec<_> = requests
        .iter()
        .filter(|request| request.method.as_str() == "POST")
        .collect();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].url.path(), "/v1/chat/completions");
    let request_content_type = posts[0]
        .headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    assert!(
        request_content_type.contains("application/json"),
        "unexpected request content type: {request_content_type}"
    );
    let forwarded: serde_json::Value = serde_json::from_slice(&posts[0].body).unwrap();
    assert_eq!(forwarded, body);
    runtime.unload("example-model").await.unwrap();
    assert!(process_gone(info.pid));
}

#[tokio::test]
async fn chat_forwards_sse_response_stream() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n";
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(sse.as_bytes().to_vec(), "text/event-stream"),
        )
        .mount(&server)
        .await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let info = runtime
        .load(load_request(
            "example-model",
            dummy_engine(Some("/health"), 5, 1),
            Some(server.address().port()),
            &temp,
        ))
        .await
        .unwrap();
    let body = json!({
        "model": "example-model",
        "messages": [{"role": "user", "content": "hello"}],
        "stream": true
    });
    let response = runtime.chat("example-model", &body).await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert_eq!(content_type, "text/event-stream");
    let text = response.text().await.unwrap();
    assert_eq!(text, sse);
    assert!(text.contains("[DONE]"));
    let requests = server.received_requests().await.unwrap();
    let posts: Vec<_> = requests
        .iter()
        .filter(|request| request.method.as_str() == "POST")
        .collect();
    assert_eq!(posts.len(), 1);
    let forwarded: serde_json::Value = serde_json::from_slice(&posts[0].body).unwrap();
    assert_eq!(forwarded, body);
    runtime.unload("example-model").await.unwrap();
    assert!(process_gone(info.pid));
}

#[tokio::test]
async fn chat_rejects_non_object_body() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    runtime
        .load(load_request(
            "example-model",
            dummy_engine(Some("/health"), 5, 1),
            Some(server.address().port()),
            &temp,
        ))
        .await
        .unwrap();
    let error = runtime
        .chat("example-model", &json!(["not", "an", "object"]))
        .await
        .err()
        .unwrap();
    let display = error.to_string();
    assert!(
        display.starts_with("engine request for model `example-model` failed: "),
        "unexpected message: {display}"
    );
    assert!(
        display.contains("JSON object"),
        "unexpected message: {display}"
    );
    match error {
        RuntimeError::Upstream { model, .. } => assert_eq!(model, "example-model"),
        other => panic!("expected Upstream error, got {other:?}"),
    }
    let requests = server.received_requests().await.unwrap();
    assert!(
        !requests
            .iter()
            .any(|request| request.url.path() == "/v1/chat/completions")
    );
    runtime.unload("example-model").await.unwrap();
}

#[tokio::test]
async fn chat_preserves_non_success_upstream_response() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(503).set_body_json(json!({"error": "engine overloaded"})),
        )
        .mount(&server)
        .await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let info = runtime
        .load(load_request(
            "example-model",
            dummy_engine(Some("/health"), 5, 1),
            Some(server.address().port()),
            &temp,
        ))
        .await
        .unwrap();
    let response = runtime
        .chat(
            "example-model",
            &json!({"model": "example-model", "messages": []}),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
    let echoed = response.json::<serde_json::Value>().await.unwrap();
    assert_eq!(echoed, json!({"error": "engine overloaded"}));
    runtime.unload("example-model").await.unwrap();
    assert!(process_gone(info.pid));
}

#[tokio::test]
async fn chat_reports_not_loaded_for_unknown_and_exited_models() {
    let runtime = Runtime::new().unwrap();
    assert!(runtime.list().await.is_empty());
    let result = runtime
        .chat("missing-model", &json!({"model": "missing-model"}))
        .await;
    assert_eq!(not_loaded_model(result), "missing-model");
    let error = runtime
        .chat("missing-model", &json!({"model": "missing-model"}))
        .await
        .err()
        .unwrap();
    assert_eq!(
        error.to_string(),
        "engine for model `missing-model` is not loaded"
    );
    let server = MockServer::start().await;
    mount_health(&server).await;
    let temp = tempdir().unwrap();
    let info = runtime
        .load(load_request(
            "example-model",
            dummy_engine(Some("/health"), 5, 1),
            Some(server.address().port()),
            &temp,
        ))
        .await
        .unwrap();
    kill(Pid::from_raw(info.pid as i32), Signal::SIGKILL).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let result = runtime
        .chat("example-model", &json!({"model": "example-model"}))
        .await;
    assert_eq!(not_loaded_model(result), "example-model");
    assert!(process_gone(info.pid));
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn chat_reports_upstream_error_when_engine_port_is_unavailable() {
    let temp = tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let runtime = Runtime::new().unwrap();
    let info = runtime
        .load(load_request(
            "example-model",
            dummy_engine(None, 5, 1),
            Some(port),
            &temp,
        ))
        .await
        .unwrap();
    drop(listener);
    let error = runtime
        .chat(
            "example-model",
            &json!({"model": "example-model", "messages": []}),
        )
        .await
        .err()
        .unwrap();
    let display = error.to_string();
    assert!(
        display.starts_with("engine request for model `example-model` failed: "),
        "unexpected message: {display}"
    );
    match error {
        RuntimeError::Upstream { model, message } => {
            assert_eq!(model, "example-model");
            assert!(!message.is_empty(), "upstream error message was empty");
        }
        other => panic!("expected Upstream error, got {other:?}"),
    }
    runtime.unload("example-model").await.unwrap();
    assert!(process_gone(info.pid));
}
