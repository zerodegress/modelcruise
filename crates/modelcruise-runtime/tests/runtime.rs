use std::collections::BTreeMap;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;
use std::time::Instant;

use modelcruise_core::config::parse_toml;
use modelcruise_core::engine::EngineDefinition;
use modelcruise_core::engine::ExecConfig;
use modelcruise_core::engine::LifecycleConfig;
use modelcruise_core::engine::ParamSpec;
use modelcruise_core::engine::Protocol;
use modelcruise_core::engine::VersionSchemeName;
use modelcruise_core::model::ResourcesConfig;
use modelcruise_core::model::Task;
use modelcruise_runtime::ChatResponse;
use modelcruise_runtime::DriverLoadRequest;
use modelcruise_runtime::InferenceResponse;
use modelcruise_runtime::InferenceTask;
use modelcruise_runtime::LoadRequest;
use modelcruise_runtime::ProcessInfo;
use modelcruise_runtime::Runtime;
use modelcruise_runtime::RuntimeError;
use modelcruise_runtime::TemplateSource;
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
use wiremock::matchers::body_json;
use wiremock::matchers::body_string;
use wiremock::matchers::header;
use wiremock::matchers::method;
use wiremock::matchers::path;
use wiremock::matchers::query_param;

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
            env: BTreeMap::new(),
        },
        params: BTreeMap::new(),
        lifecycle: LifecycleConfig {
            ready_path: ready_path.map(|path| path.to_string()),
            ready_timeout_secs: Some(ready_timeout_secs),
            shutdown_grace_secs: Some(shutdown_grace_secs),
            max_in_flight: None,
            idle_timeout_secs: None,
            job_retention_secs: None,
        },
        resources: ResourcesConfig::default(),
        template: None,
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
        run_dir: temp.path().join("run"),
        port,
        engine_port: None,
        engine_template: None,
        driver: None,
    }
}

fn driver_load_request(args: Vec<String>) -> DriverLoadRequest {
    DriverLoadRequest {
        name: "example-driver".to_string(),
        entrypoint: PathBuf::from("/bin/sh"),
        args,
        env: BTreeMap::new(),
        ready_path: Some("/health".to_string()),
        ready_timeout_secs: Some(5),
        shutdown_grace_secs: Some(1),
        template: None,
    }
}

fn config_map(text: &str) -> BTreeMap<String, toml::Value> {
    let value: toml::Value = toml::from_str(text).unwrap();
    value.as_table().unwrap().clone().into_iter().collect()
}

async fn mount_health(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200))
        .mount(server)
        .await;
}

async fn mount_chat_json(server: &MockServer, body: serde_json::Value) {
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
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

fn unused_ports() -> (u16, u16) {
    let first = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let second = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    (
        first.local_addr().unwrap().port(),
        second.local_addr().unwrap().port(),
    )
}

async fn wait_for_file(path: &Path, predicate: impl Fn(&str) -> bool) -> String {
    for _ in 0..250 {
        if let Ok(content) = tokio::fs::read_to_string(path).await
            && predicate(&content)
        {
            return content;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!(
        "file did not reach the expected content: {}",
        path.display()
    );
}

async fn wait_for_log(logs_dir: &Path, model: &str, predicate: impl Fn(&str) -> bool) -> String {
    wait_for_file(&logs_dir.join(format!("{model}.log")), predicate).await
}

async fn wait_for_model_count(runtime: &Runtime, expected: usize) -> Vec<ProcessInfo> {
    for _ in 0..250 {
        let models = runtime.list().await;
        if models.len() == expected {
            return models;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    runtime.list().await
}

async fn wait_for_process_gone(pid: u32) -> bool {
    for _ in 0..250 {
        if process_gone(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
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

fn not_loaded_model(result: Result<ChatResponse, RuntimeError>) -> String {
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
    assert!(info.driver.is_none());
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
    request.engine_config = config_map("ctx = 2048\n");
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
        "process for model `example-model` exited before becoming ready"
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
        "process for model `example-model` did not become ready within 1 seconds"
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
        "command for model `example-model` is invalid: unknown placeholder `{bogus}` in command"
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
        display.starts_with("failed to start process for model `example-model`:"),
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
    mount_chat_json(&server, completion.clone()).await;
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
    let (response, guard) = runtime
        .chat("example-model", &body)
        .await
        .unwrap()
        .into_parts();
    assert!(!guard.holds_permit());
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
    let (response, guard) = runtime
        .chat("example-model", &body)
        .await
        .unwrap()
        .into_parts();
    assert!(!guard.holds_permit());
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
    let (response, guard) = runtime
        .chat(
            "example-model",
            &json!({"model": "example-model", "messages": []}),
        )
        .await
        .unwrap()
        .into_parts();
    assert!(!guard.holds_permit());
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

#[tokio::test]
async fn driver_load_starts_engine_and_driver_on_separate_ports() {
    let engine_server = MockServer::start().await;
    let driver_server = MockServer::start().await;
    mount_health(&engine_server).await;
    mount_health(&driver_server).await;
    let engine_port = engine_server.address().port();
    let driver_port = driver_server.address().port();
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let args_file = temp.path().join("driver-args.txt");
    let expected_args = format!("{engine_port}|{driver_port}");
    let driver_script = format!(
        "printf '%s' '{{engine.port}}|{{port}}' > '{}'; echo driver-stub; exec sleep 30",
        args_file.display()
    );
    let mut request = load_request(
        "driver-model",
        fixture_engine(
            &["/bin/sh", "-c", "echo engine-stub; exec sleep 30"],
            Some("/health"),
            5,
            1,
        ),
        Some(driver_port),
        &temp,
    );
    request.engine_port = Some(engine_port);
    request.driver = Some(driver_load_request(vec!["-c".to_string(), driver_script]));
    let info = runtime.load(request).await.unwrap();
    assert_eq!(info.model, "driver-model");
    assert_eq!(info.port, engine_port);
    assert!(info.pid > 0);
    let driver = info.driver.clone().expect("driver process info");
    assert_eq!(driver.port, driver_port);
    assert!(driver.pid > 0);
    assert_ne!(driver.pid, info.pid);
    assert!(!process_gone(info.pid));
    assert!(!process_gone(driver.pid));
    let logs_dir = temp.path().join("logs");
    let engine_log = wait_for_log(&logs_dir, "driver-model", |content| {
        content.contains("engine-stub")
    })
    .await;
    assert!(engine_log.contains("engine-stub"));
    let driver_log = wait_for_file(&logs_dir.join("driver-model.driver.log"), |content| {
        content.contains("driver-stub")
    })
    .await;
    assert!(driver_log.contains("driver-stub"));
    let rendered_args =
        wait_for_file(&args_file, |content| content == expected_args.as_str()).await;
    assert_eq!(rendered_args, expected_args);
    let driver_reply = json!({"from": "driver"});
    mount_chat_json(&driver_server, driver_reply.clone()).await;
    mount_chat_json(&engine_server, json!({"from": "engine"})).await;
    let body = json!({"model": "driver-model", "messages": []});
    let (response, guard) = runtime
        .chat("driver-model", &body)
        .await
        .unwrap()
        .into_parts();
    assert!(!guard.holds_permit());
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let echoed = response.json::<serde_json::Value>().await.unwrap();
    assert_eq!(echoed, driver_reply);
    let engine_requests = engine_server.received_requests().await.unwrap_or_default();
    assert!(
        !engine_requests
            .iter()
            .any(|request| request.url.path() == "/v1/chat/completions")
    );
    let driver_requests = driver_server.received_requests().await.unwrap_or_default();
    assert!(driver_requests.iter().any(|request| {
        request.method.as_str() == "POST" && request.url.path() == "/v1/chat/completions"
    }));
    runtime.unload("driver-model").await.unwrap();
    assert!(process_gone(info.pid));
    assert!(process_gone(driver.pid));
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn load_renders_templates_with_ports_and_config() {
    let engine_server = MockServer::start().await;
    let driver_server = MockServer::start().await;
    let engine_port = engine_server.address().port();
    let driver_port = driver_server.address().port();
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let engine_target = temp
        .path()
        .join("run")
        .join("templated-model")
        .join("engine")
        .join("engine.yaml");
    let driver_target = temp
        .path()
        .join("run")
        .join("templated-model")
        .join("driver")
        .join("driver.yaml");
    let engine_capture = temp.path().join("engine-config-path.txt");
    let driver_capture = temp.path().join("driver-config-path.txt");
    let engine_script = format!(
        "printf %s \"$1\" > '{}'; exec sleep 30",
        engine_capture.display()
    );
    let driver_script = format!(
        "printf %s \"$1\" > '{}'; exec sleep 30",
        driver_capture.display()
    );
    let mut definition = fixture_engine(
        &["/bin/sh", "-c", engine_script.as_str(), "sh", "{config}"],
        None,
        5,
        1,
    );
    definition.params.insert(
        "alias".to_string(),
        parse_toml::<ParamSpec>("type = \"string\"").unwrap(),
    );
    definition.params.insert(
        "ctx".to_string(),
        parse_toml::<ParamSpec>("type = \"integer\"").unwrap(),
    );
    let mut request = load_request("templated-model", definition, Some(driver_port), &temp);
    request.engine_port = Some(engine_port);
    request.engine_config = config_map("alias = \"example-alias\"\nctx = 2048\n");
    request.engine_template = Some(TemplateSource {
        target: "engine.yaml".to_string(),
        content: "model={{ model.name }} engine={{ engine.host }}:{{ engine.port }} driver={{ driver.name }}:{{ driver.host }}:{{ driver.port }} alias={{ config.alias }} ctx={{ config.ctx }}".to_string(),
    });
    let mut driver = driver_load_request(vec![
        "-c".to_string(),
        driver_script,
        "sh".to_string(),
        "{config}".to_string(),
    ]);
    driver.ready_path = None;
    driver.template = Some(TemplateSource {
        target: "driver.yaml".to_string(),
        content: "driver={{ driver.name }} service={{ driver.port }} engine={{ engine.port }} model={{ model.name }} alias={{ config.alias }}".to_string(),
    });
    request.driver = Some(driver);
    let info = runtime.load(request).await.unwrap();
    assert_eq!(info.port, engine_port);
    assert_eq!(
        info.driver.as_ref().map(|driver| driver.port),
        Some(driver_port)
    );
    let engine_rendered = tokio::fs::read_to_string(&engine_target).await.unwrap();
    assert_eq!(
        engine_rendered,
        format!(
            "model=templated-model engine=127.0.0.1:{engine_port} driver=example-driver:127.0.0.1:{driver_port} alias=example-alias ctx=2048"
        )
    );
    let driver_rendered = tokio::fs::read_to_string(&driver_target).await.unwrap();
    assert_eq!(
        driver_rendered,
        format!(
            "driver=example-driver service={driver_port} engine={engine_port} model=templated-model alias=example-alias"
        )
    );
    let expected_engine_config = engine_target.display().to_string();
    let observed_engine_config = wait_for_file(&engine_capture, |content| {
        content == expected_engine_config.as_str()
    })
    .await;
    assert_eq!(observed_engine_config, expected_engine_config);
    let expected_driver_config = driver_target.display().to_string();
    let observed_driver_config = wait_for_file(&driver_capture, |content| {
        content == expected_driver_config.as_str()
    })
    .await;
    assert_eq!(observed_driver_config, expected_driver_config);
    runtime.unload("templated-model").await.unwrap();
    assert!(process_gone(info.pid));
    let driver = info.driver.expect("driver process info");
    assert!(process_gone(driver.pid));
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn load_rejects_template_render_failures_before_starting_processes() {
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let engine_target = temp
        .path()
        .join("run")
        .join("bad-model")
        .join("engine")
        .join("bad.yaml");
    let (driver_port, engine_port) = unused_ports();
    let mut request = load_request(
        "bad-model",
        dummy_engine(None, 5, 1),
        Some(driver_port),
        &temp,
    );
    request.engine_port = Some(engine_port);
    request.engine_template = Some(TemplateSource {
        target: "bad.yaml".to_string(),
        content: "{{ missing_variable }}".to_string(),
    });
    request.driver = Some(driver_load_request(vec![
        "-c".to_string(),
        "exec sleep 30".to_string(),
    ]));
    let error = runtime.load(request).await.unwrap_err();
    let display = error.to_string();
    assert!(
        display.starts_with("command for model `bad-model` is invalid: "),
        "unexpected message: {display}"
    );
    assert!(
        display.contains("failed to render config template"),
        "unexpected message: {display}"
    );
    assert!(
        display.contains("undefined"),
        "unexpected message: {display}"
    );
    match error {
        RuntimeError::Command { model, message } => {
            assert_eq!(model, "bad-model");
            assert!(message.contains("undefined"));
        }
        other => panic!("expected Command error, got {other:?}"),
    }
    assert!(!engine_target.exists());
    assert!(
        !temp
            .path()
            .join("run")
            .join("bad-model")
            .join("engine")
            .exists()
    );
    assert!(!temp.path().join("logs").join("bad-model.log").exists());
    assert!(
        !temp
            .path()
            .join("logs")
            .join("bad-model.driver.log")
            .exists()
    );
    assert!(runtime.list().await.is_empty());

    let syntax_engine_target = temp
        .path()
        .join("run")
        .join("syntax-model")
        .join("engine")
        .join("ok.yaml");
    let syntax_driver_target = temp
        .path()
        .join("run")
        .join("syntax-model")
        .join("driver")
        .join("broken.yaml");
    let (driver_port, engine_port) = unused_ports();
    let mut request = load_request(
        "syntax-model",
        dummy_engine(None, 5, 1),
        Some(driver_port),
        &temp,
    );
    request.engine_port = Some(engine_port);
    request.engine_template = Some(TemplateSource {
        target: "ok.yaml".to_string(),
        content: "ok".to_string(),
    });
    let mut driver = driver_load_request(vec!["-c".to_string(), "exec sleep 30".to_string()]);
    driver.ready_path = None;
    driver.template = Some(TemplateSource {
        target: "broken.yaml".to_string(),
        content: "{% if %}".to_string(),
    });
    request.driver = Some(driver);
    let error = runtime.load(request).await.unwrap_err();
    let display = error.to_string();
    assert!(
        display.contains("failed to render config template"),
        "unexpected message: {display}"
    );
    assert!(
        display.contains("syntax error"),
        "unexpected message: {display}"
    );
    assert!(!syntax_engine_target.exists());
    assert!(!syntax_driver_target.exists());
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn driver_ready_timeout_cleans_up_engine_and_driver() {
    let engine_server = MockServer::start().await;
    mount_health(&engine_server).await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let engine_pid_file = temp.path().join("engine.pid");
    let driver_pid_file = temp.path().join("driver.pid");
    let engine_script = format!("echo $$ > '{}'; exec sleep 30", engine_pid_file.display());
    let driver_script = format!("echo $$ > '{}'; exec sleep 30", driver_pid_file.display());
    let mut request = load_request(
        "timeout-model",
        fixture_engine(
            &["/bin/sh", "-c", engine_script.as_str()],
            Some("/health"),
            5,
            1,
        ),
        Some(unused_port()),
        &temp,
    );
    request.engine_port = Some(engine_server.address().port());
    let mut driver = driver_load_request(vec!["-c".to_string(), driver_script]);
    driver.ready_path = None;
    driver.ready_timeout_secs = Some(1);
    request.driver = Some(driver);
    let error = runtime.load(request).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "process for model `timeout-model` did not become ready within 1 seconds"
    );
    match error {
        RuntimeError::ReadyTimeout {
            model,
            timeout_secs,
        } => {
            assert_eq!(model, "timeout-model");
            assert_eq!(timeout_secs, 1);
        }
        other => panic!("expected ReadyTimeout error, got {other:?}"),
    }
    let engine_pid = read_pid_file(&engine_pid_file).await;
    let driver_pid = read_pid_file(&driver_pid_file).await;
    assert!(process_gone(engine_pid));
    assert!(process_gone(driver_pid));
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn engine_ready_timeout_does_not_spawn_driver() {
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let (driver_port, engine_port) = unused_ports();
    let engine_pid_file = temp.path().join("engine.pid");
    let driver_marker = temp.path().join("driver-started.txt");
    let engine_script = format!("echo $$ > '{}'; exec sleep 30", engine_pid_file.display());
    let driver_script = format!(
        "printf started > '{}'; exec sleep 30",
        driver_marker.display()
    );
    let mut request = load_request(
        "engine-timeout-model",
        fixture_engine(&["/bin/sh", "-c", engine_script.as_str()], None, 1, 1),
        Some(driver_port),
        &temp,
    );
    request.engine_port = Some(engine_port);
    let mut driver = driver_load_request(vec!["-c".to_string(), driver_script]);
    driver.ready_path = None;
    driver.ready_timeout_secs = Some(1);
    request.driver = Some(driver);
    let error = runtime.load(request).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "process for model `engine-timeout-model` did not become ready within 1 seconds"
    );
    let engine_pid = read_pid_file(&engine_pid_file).await;
    assert!(process_gone(engine_pid));
    assert!(!driver_marker.exists());
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn dead_driver_is_cleaned_up_with_engine_on_list_and_chat() {
    let engine_server = MockServer::start().await;
    let driver_server = MockServer::start().await;
    mount_health(&engine_server).await;
    mount_health(&driver_server).await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let mut request = load_request(
        "crash-model",
        fixture_engine(&["/bin/sh", "-c", "exec sleep 30"], Some("/health"), 5, 1),
        Some(driver_server.address().port()),
        &temp,
    );
    request.engine_port = Some(engine_server.address().port());
    request.driver = Some(driver_load_request(vec![
        "-c".to_string(),
        "exec sleep 30".to_string(),
    ]));
    let info = runtime.load(request).await.unwrap();
    let driver = info.driver.clone().expect("driver process info");
    assert!(!process_gone(info.pid));
    assert!(!process_gone(driver.pid));
    kill(Pid::from_raw(driver.pid as i32), Signal::SIGTERM).unwrap();
    assert!(wait_for_model_count(&runtime, 0).await.is_empty());
    assert!(process_gone(driver.pid));
    assert!(process_gone(info.pid));
    let result = runtime
        .chat("crash-model", &json!({"model": "crash-model"}))
        .await;
    assert_eq!(not_loaded_model(result), "crash-model");
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn max_in_flight_limits_concurrent_chats() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let completion = json!({"choices": [{"message": {"content": "hi"}}]});
    mount_chat_json(&server, completion.clone()).await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let mut definition = dummy_engine(Some("/health"), 5, 1);
    definition.lifecycle.max_in_flight = Some(1);
    let info = runtime
        .load(load_request(
            "limited-model",
            definition,
            Some(server.address().port()),
            &temp,
        ))
        .await
        .unwrap();
    let body = json!({"model": "limited-model", "messages": []});
    let invalid = runtime
        .chat("limited-model", &json!(["not", "an", "object"]))
        .await
        .err()
        .unwrap();
    assert!(matches!(invalid, RuntimeError::Upstream { .. }));
    let first = runtime.chat("limited-model", &body).await.unwrap();
    let busy = runtime.chat("limited-model", &body).await.err().unwrap();
    assert_eq!(
        busy.to_string(),
        "engine for model `limited-model` is busy (max_in_flight reached)"
    );
    match busy {
        RuntimeError::Busy { model } => assert_eq!(model, "limited-model"),
        other => panic!("expected Busy error, got {other:?}"),
    }
    let (response, guard) = first.into_parts();
    assert!(guard.holds_permit());
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let echoed = response.json::<serde_json::Value>().await.unwrap();
    assert_eq!(echoed, completion);
    drop(guard);
    let third = runtime.chat("limited-model", &body).await.unwrap();
    let (third_response, third_guard) = third.into_parts();
    assert!(third_guard.holds_permit());
    assert_eq!(third_response.status(), reqwest::StatusCode::OK);
    drop(third_guard);
    runtime.unload("limited-model").await.unwrap();
    assert!(process_gone(info.pid));
}

#[tokio::test]
async fn driver_spawn_failure_cleans_up_engine() {
    let engine_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(300)))
        .mount(&engine_server)
        .await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let engine_pid_file = temp.path().join("engine.pid");
    let engine_script = format!("echo $$ > '{}'; exec sleep 30", engine_pid_file.display());
    let mut request = load_request(
        "spawn-model",
        fixture_engine(
            &["/bin/sh", "-c", engine_script.as_str()],
            Some("/health"),
            5,
            1,
        ),
        Some(unused_port()),
        &temp,
    );
    request.engine_port = Some(engine_server.address().port());
    let mut driver = driver_load_request(vec!["-c".to_string(), "exec sleep 30".to_string()]);
    driver.entrypoint = temp.path().join("missing-driver-bin");
    request.driver = Some(driver);
    let error = runtime.load(request).await.unwrap_err();
    match error {
        RuntimeError::Spawn { model, .. } => assert_eq!(model, "spawn-model"),
        other => panic!("expected Spawn error, got {other:?}"),
    }
    let engine_pid = read_pid_file(&engine_pid_file).await;
    assert!(process_gone(engine_pid));
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn infer_routes_tasks_to_protocol_endpoints() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let chat_reply = json!({"endpoint": "chat"});
    let embedding_reply = json!({"endpoint": "embeddings"});
    let rerank_reply = json!({"endpoint": "rerank"});
    let image_reply = json!({"created": 1700000000, "data": [{"b64_json": "AAAA"}]});
    let chat_body = json!({
        "model": "router-model",
        "messages": [{"role": "user", "content": "hello"}],
        "stream": false
    });
    let embedding_body = json!({"model": "router-model", "input": ["hello", "world"]});
    let rerank_body = json!({
        "model": "router-model",
        "query": "hello",
        "documents": ["one", "two"]
    });
    let image_body = json!({
        "model": "router-model",
        "prompt": "a lovely cat",
        "size": "512x512"
    });
    for (endpoint, body, reply) in [
        (
            "/v1/chat/completions",
            chat_body.clone(),
            chat_reply.clone(),
        ),
        (
            "/v1/embeddings",
            embedding_body.clone(),
            embedding_reply.clone(),
        ),
        ("/v1/rerank", rerank_body.clone(), rerank_reply.clone()),
        (
            "/v1/images/generations",
            image_body.clone(),
            image_reply.clone(),
        ),
    ] {
        Mock::given(method("POST"))
            .and(path(endpoint))
            .and(body_json(body))
            .respond_with(ResponseTemplate::new(200).set_body_json(reply))
            .mount(&server)
            .await;
    }
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let mut definition = dummy_engine(Some("/health"), 5, 1);
    definition.tasks = vec![
        Task::Chat,
        Task::Embedding,
        Task::Rerank,
        Task::ImageGeneration,
    ];
    let info = runtime
        .load(load_request(
            "router-model",
            definition,
            Some(server.address().port()),
            &temp,
        ))
        .await
        .unwrap();
    let cases = [
        (InferenceTask::Chat, &chat_body, &chat_reply),
        (InferenceTask::Embedding, &embedding_body, &embedding_reply),
        (InferenceTask::Rerank, &rerank_body, &rerank_reply),
        (InferenceTask::ImageGeneration, &image_body, &image_reply),
    ];
    for (task, body, reply) in cases {
        let (response, guard) = runtime
            .infer("router-model", task, body)
            .await
            .unwrap()
            .into_parts();
        assert!(!guard.holds_permit());
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        assert_eq!(response.json::<serde_json::Value>().await.unwrap(), *reply);
    }
    let (response, guard) = runtime
        .chat("router-model", &chat_body)
        .await
        .unwrap()
        .into_parts();
    assert!(!guard.holds_permit());
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap(),
        chat_reply
    );
    let requests = server.received_requests().await.unwrap();
    let posts: Vec<_> = requests
        .iter()
        .filter(|request| request.method.as_str() == "POST")
        .collect();
    assert_eq!(posts.len(), 5);
    assert_eq!(
        posts
            .iter()
            .filter(|request| request.url.path() == "/v1/chat/completions")
            .count(),
        2
    );
    assert_eq!(
        posts
            .iter()
            .filter(|request| request.url.path() == "/v1/embeddings")
            .count(),
        1
    );
    assert_eq!(
        posts
            .iter()
            .filter(|request| request.url.path() == "/v1/rerank")
            .count(),
        1
    );
    assert_eq!(
        posts
            .iter()
            .filter(|request| request.url.path() == "/v1/images/generations")
            .count(),
        1
    );
    for request in posts
        .iter()
        .filter(|request| request.url.path() == "/v1/chat/completions")
    {
        let forwarded: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(forwarded, chat_body);
    }
    for (endpoint, expected) in [
        ("/v1/embeddings", embedding_body.clone()),
        ("/v1/rerank", rerank_body.clone()),
        ("/v1/images/generations", image_body.clone()),
    ] {
        let request = posts
            .iter()
            .find(|request| request.url.path() == endpoint)
            .expect("endpoint request");
        let forwarded: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(forwarded, expected);
    }
    runtime.unload("router-model").await.unwrap();
    assert!(process_gone(info.pid));
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn decision_infer_targets_systemone_endpoint() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let decision_body = json!({
        "state": {"text": "example state"},
        "questions": [{"id": "q1", "text": "example question"}]
    });
    let decision_reply = json!({"answers": [{"id": "q1", "noul": [0.1, 0.9]}]});
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .and(body_json(decision_body.clone()))
        .respond_with(ResponseTemplate::new(200).set_body_json(decision_reply.clone()))
        .mount(&server)
        .await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let mut definition = dummy_engine(Some("/health"), 5, 1);
    definition.tasks = vec![Task::Decision];
    definition.protocol = Protocol::SystemoneHttp;
    let info = runtime
        .load(load_request(
            "decision-model",
            definition,
            Some(server.address().port()),
            &temp,
        ))
        .await
        .unwrap();
    let (response, guard) = runtime
        .infer("decision-model", InferenceTask::Decision, &decision_body)
        .await
        .unwrap()
        .into_parts();
    assert!(!guard.holds_permit());
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap(),
        decision_reply
    );
    for (task, name) in [
        (InferenceTask::Chat, "chat"),
        (InferenceTask::Embedding, "embedding"),
    ] {
        let error = runtime
            .infer("decision-model", task, &decision_body)
            .await
            .err()
            .unwrap();
        assert_eq!(
            error.to_string(),
            format!("task `{name}` is not supported for model `decision-model`")
        );
        match error {
            RuntimeError::TaskUnsupported { model, task } => {
                assert_eq!(model, "decision-model");
                assert_eq!(task, name);
            }
            other => panic!("expected TaskUnsupported error, got {other:?}"),
        }
    }
    let requests = server.received_requests().await.unwrap();
    let posts: Vec<_> = requests
        .iter()
        .filter(|request| request.method.as_str() == "POST")
        .collect();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].url.path(), "/v1/systemone");
    runtime.unload("decision-model").await.unwrap();
    assert!(process_gone(info.pid));
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn speech_and_transcription_forward_to_audio_endpoints() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let speech_body = json!({
        "model": "audio-model",
        "input": "hello",
        "voice": "alloy",
        "response_format": "mp3"
    });
    let speech_reply = b"ID3-audio-reply".to_vec();
    Mock::given(method("POST"))
        .and(path("/v1/audio/speech"))
        .and(body_json(speech_body.clone()))
        .respond_with(ResponseTemplate::new(200).set_body_raw(speech_reply.clone(), "audio/mpeg"))
        .mount(&server)
        .await;
    let extended_speech_body = json!({
        "model": "audio-model",
        "input": "hello with vendor fields",
        "voice": {"id": "voice_example"},
        "response_format": "wav",
        "task_type": "Base",
        "ref_audio": "data:audio/wav;base64,AAAA",
        "ref_text": "reference transcript",
        "instructions": "speak calmly",
        "speed": 1.25,
        "seed": 42,
        "stream": false,
        "normalize": true,
        "stop": ["END", "STOP"],
        "metadata": {
            "tags": ["calm", "demo"],
            "nested": {"enabled": true, "weight": 0.75, "note": null}
        },
        "kwargs": "{\"instruct\":\"calm voice\"}"
    });
    let extended_speech_reply = b"RIFF-extended-audio-reply".to_vec();
    Mock::given(method("POST"))
        .and(path("/v1/audio/speech"))
        .and(body_json(extended_speech_body.clone()))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(extended_speech_reply.clone(), "audio/wav"),
        )
        .mount(&server)
        .await;
    let content_type = "multipart/form-data; boundary=audio-boundary";
    let multipart_body = "--audio-boundary\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\naudio-model\r\n--audio-boundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"clip.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFF-audio-bytes\r\n--audio-boundary--\r\n";
    let transcription_reply = json!({"text": "hello world"});
    Mock::given(method("POST"))
        .and(path("/v1/audio/transcriptions"))
        .and(header("content-type", content_type))
        .and(body_string(multipart_body))
        .respond_with(ResponseTemplate::new(200).set_body_json(transcription_reply.clone()))
        .mount(&server)
        .await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let mut definition = dummy_engine(Some("/health"), 5, 1);
    definition.tasks = vec![Task::Tts, Task::Asr];
    let info = runtime
        .load(load_request(
            "audio-model",
            definition,
            Some(server.address().port()),
            &temp,
        ))
        .await
        .unwrap();
    let (response, guard) = runtime
        .infer("audio-model", InferenceTask::Tts, &speech_body)
        .await
        .unwrap()
        .into_parts();
    assert!(!guard.holds_permit());
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "audio/mpeg");
    assert_eq!(
        response.bytes().await.unwrap().as_ref(),
        speech_reply.as_slice()
    );
    let (response, guard) = runtime
        .infer_multipart(
            "audio-model",
            InferenceTask::Asr,
            content_type,
            multipart_body.as_bytes(),
        )
        .await
        .unwrap()
        .into_parts();
    assert!(!guard.holds_permit());
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap(),
        transcription_reply
    );
    let error = runtime
        .infer_multipart(
            "audio-model",
            InferenceTask::Asr,
            "application/json",
            multipart_body.as_bytes(),
        )
        .await
        .err()
        .unwrap();
    assert_eq!(
        error.to_string(),
        "engine request for model `audio-model` failed: request content type must be multipart/form-data"
    );
    let error = runtime
        .infer_multipart("audio-model", InferenceTask::Asr, content_type, b"")
        .await
        .err()
        .unwrap();
    assert_eq!(
        error.to_string(),
        "engine request for model `audio-model` failed: request body must not be empty"
    );
    let (response, guard) = runtime
        .infer("audio-model", InferenceTask::Tts, &extended_speech_body)
        .await
        .unwrap()
        .into_parts();
    assert!(!guard.holds_permit());
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "audio/wav");
    assert_eq!(
        response.bytes().await.unwrap().as_ref(),
        extended_speech_reply.as_slice()
    );
    let requests = server.received_requests().await.unwrap();
    let posts: Vec<_> = requests
        .iter()
        .filter(|request| request.method.as_str() == "POST")
        .collect();
    assert_eq!(posts.len(), 3);
    assert_eq!(posts[0].url.path(), "/v1/audio/speech");
    assert_eq!(posts[1].url.path(), "/v1/audio/transcriptions");
    assert_eq!(posts[2].url.path(), "/v1/audio/speech");
    let forwarded: serde_json::Value = serde_json::from_slice(&posts[2].body).unwrap();
    assert_eq!(forwarded, extended_speech_body);
    assert!(forwarded["voice"].is_object());
    assert_eq!(forwarded["voice"]["id"], "voice_example");
    assert_eq!(forwarded["model"], "audio-model");
    assert_eq!(forwarded["task_type"], "Base");
    assert_eq!(forwarded["ref_audio"], "data:audio/wav;base64,AAAA");
    assert_eq!(forwarded["instructions"], "speak calmly");
    assert!(forwarded["kwargs"].is_string());
    assert!(forwarded["stream"].is_boolean());
    assert!(forwarded["seed"].is_number());
    assert!(forwarded["stop"].is_array());
    assert!(forwarded["metadata"].is_object());
    runtime.unload("audio-model").await.unwrap();
    assert!(process_gone(info.pid));
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn comfyui_job_submits_polls_downloads_and_cancels() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let workflow = json!({"1": {"class_type": "TestNode", "inputs": {"text": "hello"}}});
    Mock::given(method("POST"))
        .and(path("/prompt"))
        .and(body_json(json!({"prompt": workflow.clone()})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"prompt_id": "prompt-1"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/history/prompt-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "prompt-1": {
                "status": {"status_str": "success", "completed": true},
                "outputs": {
                    "9": {
                        "images": [{"filename": "image.png", "subfolder": "sub", "type": "output"}],
                        "gifs": [{"filename": "clip.mp4", "subfolder": "sub2", "type": "output"}]
                    }
                }
            }
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/view"))
        .and(query_param("filename", "image.png"))
        .and(query_param("subfolder", "sub"))
        .and(query_param("type", "output"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(b"PNG-DATA".to_vec(), "image/png"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/view"))
        .and(query_param("filename", "clip.mp4"))
        .and(query_param("subfolder", "sub2"))
        .and(query_param("type", "output"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(b"MP4-DATA".to_vec(), "video/mp4"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/queue"))
        .and(body_json(json!({"delete": ["prompt-1"]})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/interrupt"))
        .and(body_json(json!({"prompt_id": "prompt-1"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let mut definition = dummy_engine(Some("/health"), 5, 1);
    definition.tasks = vec![Task::ImageGeneration, Task::VideoGeneration];
    definition.protocol = Protocol::ComfyuiHttp;
    definition.lifecycle.max_in_flight = Some(1);
    let info = runtime
        .load(load_request(
            "comfy-model",
            definition,
            Some(server.address().port()),
            &temp,
        ))
        .await
        .unwrap();
    let invalid = runtime
        .start_comfyui_job(
            "comfy-model",
            InferenceTask::ImageGeneration,
            &json!("not-object"),
        )
        .await
        .err()
        .unwrap();
    assert!(
        invalid
            .to_string()
            .contains("request workflow must be a JSON object")
    );
    let job = runtime
        .start_comfyui_job("comfy-model", InferenceTask::ImageGeneration, &workflow)
        .await
        .unwrap();
    assert_eq!(job.prompt_id(), "prompt-1");
    assert!(job.holds_permit());
    let busy = runtime
        .start_comfyui_job("comfy-model", InferenceTask::VideoGeneration, &workflow)
        .await
        .err()
        .unwrap();
    assert!(matches!(busy, RuntimeError::Busy { .. }));
    let poll = job.poll().await.unwrap();
    let modelcruise_runtime::ComfyuiPoll::Completed { files } = poll else {
        panic!("expected completed poll result");
    };
    assert_eq!(files.len(), 2);
    let image = files
        .iter()
        .find(|file| file.filename == "image.png")
        .unwrap();
    let download = job.download(image).await.unwrap();
    assert_eq!(download.bytes, b"PNG-DATA");
    assert_eq!(download.content_type.as_deref(), Some("image/png"));
    let clip = files
        .iter()
        .find(|file| file.filename == "clip.mp4")
        .unwrap();
    let download = job.download(clip).await.unwrap();
    assert_eq!(download.bytes, b"MP4-DATA");
    assert_eq!(download.content_type.as_deref(), Some("video/mp4"));
    job.cancel().await.unwrap();
    drop(job);
    let second = runtime
        .start_comfyui_job("comfy-model", InferenceTask::VideoGeneration, &workflow)
        .await
        .unwrap();
    assert!(second.holds_permit());
    drop(second);
    let requests = server.received_requests().await.unwrap();
    let posts: Vec<_> = requests
        .iter()
        .filter(|request| request.method.as_str() == "POST")
        .collect();
    assert_eq!(
        posts
            .iter()
            .filter(|request| request.url.path() == "/prompt")
            .count(),
        2
    );
    assert_eq!(
        posts
            .iter()
            .filter(|request| request.url.path() == "/queue")
            .count(),
        1
    );
    assert_eq!(
        posts
            .iter()
            .filter(|request| request.url.path() == "/interrupt")
            .count(),
        1
    );
    runtime.unload("comfy-model").await.unwrap();
    assert!(process_gone(info.pid));
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn comfyui_job_reports_progress_and_upstream_failures() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let workflow = json!({"1": {"class_type": "QueueNode"}});
    let workflow_fail = json!({"1": {"class_type": "FailNode"}});
    Mock::given(method("POST"))
        .and(path("/prompt"))
        .and(body_json(json!({"prompt": workflow.clone()})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"prompt_id": "prompt-run"})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/prompt"))
        .and(body_json(json!({"prompt": workflow_fail.clone()})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"prompt_id": "prompt-err"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/history/prompt-run"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/queue"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "queue_running": [[1, "prompt-run", {}, {}, []]],
            "queue_pending": []
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/history/prompt-err"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "prompt-err": {
                "status": {
                    "status_str": "error",
                    "completed": false,
                    "messages": [["execution_error", {"exception_message": "boom"}]]
                }
            }
        })))
        .mount(&server)
        .await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let mut definition = dummy_engine(Some("/health"), 5, 1);
    definition.tasks = vec![Task::ImageGeneration];
    definition.protocol = Protocol::ComfyuiHttp;
    let info = runtime
        .load(load_request(
            "progress-model",
            definition,
            Some(server.address().port()),
            &temp,
        ))
        .await
        .unwrap();
    let running = runtime
        .start_comfyui_job("progress-model", InferenceTask::ImageGeneration, &workflow)
        .await
        .unwrap();
    let modelcruise_runtime::ComfyuiPoll::Running { progress } = running.poll().await.unwrap()
    else {
        panic!("expected running poll result");
    };
    assert_eq!(progress, Some(0.6));
    let failed = runtime
        .start_comfyui_job(
            "progress-model",
            InferenceTask::ImageGeneration,
            &workflow_fail,
        )
        .await
        .unwrap();
    let modelcruise_runtime::ComfyuiPoll::Failed { message } = failed.poll().await.unwrap() else {
        panic!("expected failed poll result");
    };
    assert_eq!(message, "boom");
    runtime.unload("progress-model").await.unwrap();
    assert!(process_gone(info.pid));
}

#[tokio::test]
async fn infer_rejects_unsupported_task_or_protocol() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let port = server.address().port();
    let mut chat_only = dummy_engine(Some("/health"), 5, 1);
    chat_only.tasks = vec![Task::Chat];
    let chat_only_info = runtime
        .load(load_request(
            "chat-only-model",
            chat_only,
            Some(port),
            &temp,
        ))
        .await
        .unwrap();
    let mut systemone_mixed = dummy_engine(Some("/health"), 5, 1);
    systemone_mixed.tasks = vec![Task::Decision, Task::Chat];
    systemone_mixed.protocol = Protocol::SystemoneHttp;
    let systemone_info = runtime
        .load(load_request(
            "systemone-mixed-model",
            systemone_mixed,
            Some(port),
            &temp,
        ))
        .await
        .unwrap();
    let mut comfyui = dummy_engine(Some("/health"), 5, 1);
    comfyui.tasks = vec![Task::Chat];
    comfyui.protocol = Protocol::ComfyuiHttp;
    let comfyui_info = runtime
        .load(load_request("comfyui-model", comfyui, Some(port), &temp))
        .await
        .unwrap();
    let body = json!({"model": "chat-only-model", "messages": []});
    let cases = [
        ("chat-only-model", InferenceTask::Embedding, "embedding"),
        ("chat-only-model", InferenceTask::Rerank, "rerank"),
        ("chat-only-model", InferenceTask::Tts, "tts"),
        ("chat-only-model", InferenceTask::Asr, "asr"),
        (
            "chat-only-model",
            InferenceTask::ImageGeneration,
            "image_generation",
        ),
        (
            "chat-only-model",
            InferenceTask::VideoGeneration,
            "video_generation",
        ),
        ("systemone-mixed-model", InferenceTask::Chat, "chat"),
        ("comfyui-model", InferenceTask::Chat, "chat"),
    ];
    for (model, task, name) in cases {
        let error = runtime.infer(model, task, &body).await.err().unwrap();
        assert_eq!(
            error.to_string(),
            format!("task `{name}` is not supported for model `{model}`")
        );
        match error {
            RuntimeError::TaskUnsupported {
                model: error_model,
                task: error_task,
            } => {
                assert_eq!(error_model, model);
                assert_eq!(error_task, name);
            }
            other => panic!("expected TaskUnsupported error, got {other:?}"),
        }
    }
    let requests = server.received_requests().await.unwrap();
    assert!(
        !requests
            .iter()
            .any(|request| request.method.as_str() == "POST")
    );
    let error = runtime
        .start_comfyui_job(
            "chat-only-model",
            InferenceTask::ImageGeneration,
            &json!({"1": {}}),
        )
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("image_generation"));
    match error {
        RuntimeError::TaskUnsupported { model, task } => {
            assert_eq!(model, "chat-only-model");
            assert_eq!(task, "image_generation");
        }
        other => panic!("expected TaskUnsupported error, got {other:?}"),
    }
    runtime.unload("chat-only-model").await.unwrap();
    runtime.unload("systemone-mixed-model").await.unwrap();
    runtime.unload("comfyui-model").await.unwrap();
    assert!(process_gone(chat_only_info.pid));
    assert!(process_gone(systemone_info.pid));
    assert!(process_gone(comfyui_info.pid));
}

#[tokio::test]
async fn max_in_flight_is_shared_across_inference_tasks() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let chat_body = json!({"model": "shared-model", "messages": []});
    let embedding_body = json!({"model": "shared-model", "input": "hello"});
    let speech_body = json!({"model": "shared-model", "input": "hello"});
    let chat_reply = json!({"endpoint": "chat"});
    let embedding_reply = json!({"endpoint": "embeddings"});
    let speech_reply = json!({"endpoint": "speech"});
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(body_json(chat_body.clone()))
        .respond_with(ResponseTemplate::new(200).set_body_json(chat_reply.clone()))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .and(body_json(embedding_body.clone()))
        .respond_with(ResponseTemplate::new(200).set_body_json(embedding_reply.clone()))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/audio/speech"))
        .and(body_json(speech_body.clone()))
        .respond_with(ResponseTemplate::new(200).set_body_json(speech_reply.clone()))
        .mount(&server)
        .await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let mut definition = dummy_engine(Some("/health"), 5, 1);
    definition.tasks = vec![Task::Chat, Task::Embedding, Task::Tts];
    definition.lifecycle.max_in_flight = Some(1);
    let info = runtime
        .load(load_request(
            "shared-model",
            definition,
            Some(server.address().port()),
            &temp,
        ))
        .await
        .unwrap();
    let first: InferenceResponse = runtime
        .infer("shared-model", InferenceTask::Embedding, &embedding_body)
        .await
        .unwrap();
    let busy = runtime
        .infer("shared-model", InferenceTask::Chat, &chat_body)
        .await
        .err()
        .unwrap();
    assert_eq!(
        busy.to_string(),
        "engine for model `shared-model` is busy (max_in_flight reached)"
    );
    match busy {
        RuntimeError::Busy { model } => assert_eq!(model, "shared-model"),
        other => panic!("expected Busy error, got {other:?}"),
    }
    let (response, guard) = first.into_parts();
    assert!(guard.holds_permit());
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap(),
        embedding_reply
    );
    drop(guard);
    let second: InferenceResponse = runtime
        .infer("shared-model", InferenceTask::Chat, &chat_body)
        .await
        .unwrap();
    let (response, guard) = second.into_parts();
    assert!(guard.holds_permit());
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap(),
        chat_reply
    );
    let busy_audio = runtime
        .infer("shared-model", InferenceTask::Tts, &speech_body)
        .await
        .err()
        .unwrap();
    assert!(matches!(busy_audio, RuntimeError::Busy { .. }));
    drop(guard);
    let audio: InferenceResponse = runtime
        .infer("shared-model", InferenceTask::Tts, &speech_body)
        .await
        .unwrap();
    let (response, guard) = audio.into_parts();
    assert!(guard.holds_permit());
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap(),
        speech_reply
    );
    drop(guard);
    let third: InferenceResponse = runtime
        .infer("shared-model", InferenceTask::Embedding, &embedding_body)
        .await
        .unwrap();
    let (response, guard) = third.into_parts();
    assert!(guard.holds_permit());
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    drop(guard);
    runtime.unload("shared-model").await.unwrap();
    assert!(process_gone(info.pid));
}

#[tokio::test]
async fn idle_timeout_unloads_idle_model_and_allows_reload() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let mut definition = dummy_engine(Some("/health"), 5, 1);
    definition.lifecycle.idle_timeout_secs = Some(1);
    let request = load_request(
        "idle-model",
        definition,
        Some(server.address().port()),
        &temp,
    );
    let info = runtime.load(request.clone()).await.unwrap();
    assert_eq!(runtime.list().await.len(), 1);
    assert!(wait_for_model_count(&runtime, 0).await.is_empty());
    assert!(wait_for_process_gone(info.pid).await);
    let result = runtime
        .infer("idle-model", InferenceTask::Chat, &json!({}))
        .await;
    assert_eq!(not_loaded_model(result), "idle-model");
    let reloaded = runtime.load(request).await.unwrap();
    assert_eq!(reloaded.model, "idle-model");
    assert_eq!(reloaded.port, server.address().port());
    assert!(!process_gone(reloaded.pid));
    assert_eq!(runtime.list().await, vec![reloaded.clone()]);
    runtime.unload("idle-model").await.unwrap();
    assert!(wait_for_process_gone(reloaded.pid).await);
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn held_inference_guard_and_response_prevent_idle_unload() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    mount_chat_json(
        &server,
        json!({"choices": [{"message": {"content": "hi"}}]}),
    )
    .await;
    let chat_body = json!({"model": "active-model", "messages": []});
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let mut definition = dummy_engine(Some("/health"), 5, 1);
    definition.lifecycle.idle_timeout_secs = Some(1);
    let info = runtime
        .load(load_request(
            "active-model",
            definition,
            Some(server.address().port()),
            &temp,
        ))
        .await
        .unwrap();
    let (response, guard) = runtime
        .infer("active-model", InferenceTask::Chat, &chat_body)
        .await
        .unwrap()
        .into_parts();
    assert!(!guard.holds_permit());
    tokio::time::sleep(Duration::from_millis(1800)).await;
    let models = runtime.list().await;
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].model, "active-model");
    assert_eq!(models[0].pid, info.pid);
    assert!(!process_gone(info.pid));
    drop(response);
    drop(guard);
    assert!(wait_for_model_count(&runtime, 0).await.is_empty());
    assert!(wait_for_process_gone(info.pid).await);
}

#[tokio::test]
async fn dropping_inference_response_releases_activity_guard() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    mount_chat_json(&server, json!({"choices": []})).await;
    let chat_body = json!({"model": "drop-model", "messages": []});
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let mut definition = dummy_engine(Some("/health"), 5, 1);
    definition.lifecycle.idle_timeout_secs = Some(1);
    let info = runtime
        .load(load_request(
            "drop-model",
            definition,
            Some(server.address().port()),
            &temp,
        ))
        .await
        .unwrap();
    let response = runtime
        .infer("drop-model", InferenceTask::Chat, &chat_body)
        .await
        .unwrap();
    drop(response);
    assert!(wait_for_model_count(&runtime, 0).await.is_empty());
    assert!(wait_for_process_gone(info.pid).await);
}

#[tokio::test]
async fn idle_timeout_disabled_keeps_models_loaded() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let port = server.address().port();
    let default_definition = dummy_engine(Some("/health"), 5, 1);
    let default_info = runtime
        .load(load_request(
            "disabled-model",
            default_definition,
            Some(port),
            &temp,
        ))
        .await
        .unwrap();
    let mut zero_definition = dummy_engine(Some("/health"), 5, 1);
    zero_definition.lifecycle.idle_timeout_secs = Some(0);
    let zero_info = runtime
        .load(load_request(
            "zero-model",
            zero_definition,
            Some(port),
            &temp,
        ))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let models = runtime.list().await;
    assert_eq!(models.len(), 2);
    assert_eq!(
        models
            .iter()
            .map(|model| model.model.as_str())
            .collect::<Vec<_>>(),
        vec!["disabled-model", "zero-model"]
    );
    assert!(!process_gone(default_info.pid));
    assert!(!process_gone(zero_info.pid));
    runtime.unload("disabled-model").await.unwrap();
    runtime.unload("zero-model").await.unwrap();
    assert!(wait_for_process_gone(default_info.pid).await);
    assert!(wait_for_process_gone(zero_info.pid).await);
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn idle_reaper_restarts_after_shutdown() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let mut definition = dummy_engine(Some("/health"), 5, 1);
    definition.lifecycle.idle_timeout_secs = Some(1);
    let request = load_request(
        "restart-model",
        definition,
        Some(server.address().port()),
        &temp,
    );
    let first = runtime.load(request.clone()).await.unwrap();
    runtime.shutdown().await;
    assert!(process_gone(first.pid));
    assert!(runtime.list().await.is_empty());
    let second = runtime.load(request).await.unwrap();
    assert_ne!(second.pid, first.pid);
    assert!(wait_for_model_count(&runtime, 0).await.is_empty());
    assert!(wait_for_process_gone(second.pid).await);
}

#[tokio::test]
async fn shutdown_waits_for_reaper_to_finish_stopping_idle_model() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let engine_pid_file = temp.path().join("engine.pid");
    let child_pid_file = temp.path().join("child.pid");
    let script = format!(
        "trap '' TERM; echo $$ > '{}'; sh -c 'trap \"\" TERM; echo $$ > \"{}\"; exec sleep 30' & exec sleep 30",
        engine_pid_file.display(),
        child_pid_file.display()
    );
    let mut definition = fixture_engine(&["/bin/sh", "-c", script.as_str()], Some("/health"), 5, 1);
    definition.lifecycle.idle_timeout_secs = Some(1);
    let info = runtime
        .load(load_request(
            "shutdown-race-model",
            definition,
            Some(server.address().port()),
            &temp,
        ))
        .await
        .unwrap();
    let engine_pid = read_pid_file(&engine_pid_file).await;
    let child_pid = read_pid_file(&child_pid_file).await;
    assert_eq!(engine_pid, info.pid);
    assert_ne!(child_pid, engine_pid);
    assert!(!process_gone(engine_pid));
    assert!(!process_gone(child_pid));
    assert!(wait_for_model_count(&runtime, 0).await.is_empty());
    assert!(!process_gone(engine_pid));
    assert!(!process_gone(child_pid));
    let started = Instant::now();
    runtime.shutdown().await;
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(400),
        "shutdown returned before reaper finished graceful stop: {elapsed:?}"
    );
    assert!(wait_for_process_gone(engine_pid).await);
    assert!(wait_for_process_gone(child_pid).await);
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn sdcpp_job_submits_polls_decodes_and_cancels() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let image_body = json!({
        "prompt": "a lovely cat",
        "width": 512,
        "height": 512,
        "sample_params": {"sample_steps": 4}
    });
    Mock::given(method("POST"))
        .and(path("/sdcpp/v1/img_gen"))
        .and(body_json(image_body.clone()))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({
            "id": "sd-img-1",
            "kind": "img_gen",
            "status": "queued",
            "created": 1700000000000_i64,
            "poll_url": "/sdcpp/v1/jobs/sd-img-1"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/sdcpp/v1/jobs/sd-img-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "sd-img-1",
            "kind": "img_gen",
            "status": "generating",
            "progress": {"stage": "sampling", "completed": 2, "total": 4}
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/sdcpp/v1/jobs/sd-img-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "sd-img-1",
            "kind": "img_gen",
            "status": "completed",
            "result": {
                "output_format": "png",
                "images": [{"index": 0, "b64_json": "c2QtaW1hZ2UtYnl0ZXM="}]
            }
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/sdcpp/v1/jobs/sd-img-1/cancel"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "sd-img-1",
            "status": "cancelled",
            "cancel_requested": true
        })))
        .mount(&server)
        .await;
    let video_body = json!({"prompt": "a walking cat", "video_frames": 33, "fps": 16});
    Mock::given(method("POST"))
        .and(path("/sdcpp/v1/vid_gen"))
        .and(body_json(video_body.clone()))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({
            "id": "sd-vid-1",
            "kind": "vid_gen",
            "status": "queued",
            "created": 1700000000001_i64,
            "poll_url": "/sdcpp/v1/jobs/sd-vid-1"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/sdcpp/v1/jobs/sd-vid-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "sd-vid-1",
            "kind": "vid_gen",
            "status": "completed",
            "result": {
                "output_format": "webm",
                "mime_type": "video/webm",
                "b64_json": "c2QtdmlkZW8tYnl0ZXM=",
                "fps": 16,
                "frame_count": 33
            }
        })))
        .mount(&server)
        .await;

    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let mut definition = dummy_engine(Some("/health"), 5, 1);
    definition.tasks = vec![Task::ImageGeneration, Task::VideoGeneration];
    definition.protocol = Protocol::SdcppHttp;
    definition.lifecycle.max_in_flight = Some(1);
    let info = runtime
        .load(load_request(
            "sdcpp-model",
            definition,
            Some(server.address().port()),
            &temp,
        ))
        .await
        .unwrap();

    let invalid = runtime
        .start_sdcpp_job(
            "sdcpp-model",
            InferenceTask::ImageGeneration,
            &json!("not-object"),
        )
        .await
        .err()
        .unwrap();
    assert!(
        invalid
            .to_string()
            .contains("request body must be a JSON object")
    );

    let image_job = runtime
        .start_sdcpp_job("sdcpp-model", InferenceTask::ImageGeneration, &image_body)
        .await
        .unwrap();
    assert_eq!(image_job.job_id(), "sd-img-1");
    assert!(image_job.holds_permit());
    let busy = runtime
        .start_sdcpp_job("sdcpp-model", InferenceTask::VideoGeneration, &video_body)
        .await
        .err()
        .unwrap();
    assert!(matches!(busy, RuntimeError::Busy { .. }));

    let poll = image_job.poll().await.unwrap();
    let modelcruise_runtime::SdcppPoll::Pending { progress } = poll else {
        panic!("expected pending poll result");
    };
    assert!((progress.expect("progress hint") - 0.45).abs() < 1e-9);

    let poll = image_job.poll().await.unwrap();
    let modelcruise_runtime::SdcppPoll::Completed { files } = poll else {
        panic!("expected completed poll result");
    };
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].filename, "image-0.png");
    assert_eq!(files[0].content_type, "image/png");
    assert_eq!(files[0].bytes, b"sd-image-bytes");

    image_job.cancel().await.unwrap();
    drop(image_job);

    let video_job = runtime
        .start_sdcpp_job("sdcpp-model", InferenceTask::VideoGeneration, &video_body)
        .await
        .unwrap();
    assert_eq!(video_job.job_id(), "sd-vid-1");
    assert!(video_job.holds_permit());
    let poll = video_job.poll().await.unwrap();
    let modelcruise_runtime::SdcppPoll::Completed { files } = poll else {
        panic!("expected completed video poll result");
    };
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].filename, "video-0.webm");
    assert_eq!(files[0].content_type, "video/webm");
    assert_eq!(files[0].bytes, b"sd-video-bytes");
    drop(video_job);

    let requests = server.received_requests().await.unwrap();
    let cancel_requests = requests
        .iter()
        .filter(|request| request.url.path() == "/sdcpp/v1/jobs/sd-img-1/cancel")
        .count();
    assert_eq!(cancel_requests, 1);
    let image_polls = requests
        .iter()
        .filter(|request| {
            request.method.as_str() == "GET" && request.url.path() == "/sdcpp/v1/jobs/sd-img-1"
        })
        .count();
    assert_eq!(image_polls, 2);

    runtime.unload("sdcpp-model").await.unwrap();
    assert!(process_gone(info.pid));
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn sdcpp_job_reports_upstream_failures_and_gates_protocols() {
    let server = MockServer::start().await;
    mount_health(&server).await;
    let bad_body = json!({"prompt": "bad request"});
    Mock::given(method("POST"))
        .and(path("/sdcpp/v1/img_gen"))
        .and(body_json(bad_body.clone()))
        .respond_with(
            ResponseTemplate::new(400)
                .set_body_json(json!({"error": "invalid request parameters"})),
        )
        .mount(&server)
        .await;
    let failed_body = json!({"prompt": "fails later"});
    Mock::given(method("POST"))
        .and(path("/sdcpp/v1/img_gen"))
        .and(body_json(failed_body.clone()))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({
            "id": "sd-fail-1",
            "kind": "img_gen",
            "status": "queued",
            "created": 1700000000002_i64,
            "poll_url": "/sdcpp/v1/jobs/sd-fail-1"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/sdcpp/v1/jobs/sd-fail-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "sd-fail-1",
            "kind": "img_gen",
            "status": "failed",
            "result": null,
            "error": {
                "code": "generation_failed",
                "message": "generate_image returned empty results"
            }
        })))
        .mount(&server)
        .await;
    let openai_body = json!({"model": "openai-image-model", "prompt": "hello"});
    Mock::given(method("POST"))
        .and(path("/v1/images/generations"))
        .and(body_json(openai_body.clone()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "created": 1700000000,
            "data": [{"b64_json": "AAAA"}]
        })))
        .mount(&server)
        .await;

    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let port = Some(server.address().port());
    let mut sdcpp = dummy_engine(Some("/health"), 5, 1);
    sdcpp.tasks = vec![Task::ImageGeneration, Task::VideoGeneration];
    sdcpp.protocol = Protocol::SdcppHttp;
    let sdcpp_info = runtime
        .load(load_request("sdcpp-model", sdcpp, port, &temp))
        .await
        .unwrap();
    let mut comfy = dummy_engine(Some("/health"), 5, 1);
    comfy.tasks = vec![Task::ImageGeneration, Task::VideoGeneration];
    comfy.protocol = Protocol::ComfyuiHttp;
    let comfy_info = runtime
        .load(load_request("comfy-image-model", comfy, port, &temp))
        .await
        .unwrap();
    let mut openai = dummy_engine(Some("/health"), 5, 1);
    openai.tasks = vec![Task::ImageGeneration];
    let openai_info = runtime
        .load(load_request("openai-image-model", openai, port, &temp))
        .await
        .unwrap();

    let error = runtime
        .start_sdcpp_job("sdcpp-model", InferenceTask::ImageGeneration, &bad_body)
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("invalid request parameters"));
    let job = runtime
        .start_sdcpp_job("sdcpp-model", InferenceTask::ImageGeneration, &failed_body)
        .await
        .unwrap();
    let poll = job.poll().await.unwrap();
    let modelcruise_runtime::SdcppPoll::Failed { message } = poll else {
        panic!("expected failed poll result");
    };
    assert_eq!(message, "generate_image returned empty results");
    drop(job);

    let workflow = json!({"1": {"class_type": "StubNode"}});
    for (model, protocol) in [
        ("sdcpp-model", Protocol::SdcppHttp),
        ("openai-image-model", Protocol::OpenaiHttp),
    ] {
        let error = runtime
            .start_comfyui_job(model, InferenceTask::ImageGeneration, &workflow)
            .await
            .err()
            .unwrap();
        assert!(
            matches!(error, RuntimeError::TaskUnsupported { .. }),
            "{protocol:?} {error:?}"
        );
    }
    let body = json!({"prompt": "a lovely cat"});
    let error = runtime
        .start_sdcpp_job("comfy-image-model", InferenceTask::ImageGeneration, &body)
        .await
        .err()
        .unwrap();
    assert!(matches!(error, RuntimeError::TaskUnsupported { .. }));
    for model in ["sdcpp-model", "comfy-image-model"] {
        let error = runtime
            .infer(model, InferenceTask::ImageGeneration, &body)
            .await
            .err()
            .unwrap();
        assert!(matches!(error, RuntimeError::TaskUnsupported { .. }));
    }
    let (response, guard) = runtime
        .infer(
            "openai-image-model",
            InferenceTask::ImageGeneration,
            &openai_body,
        )
        .await
        .unwrap()
        .into_parts();
    assert!(!guard.holds_permit());
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap(),
        json!({"created": 1700000000, "data": [{"b64_json": "AAAA"}]})
    );

    runtime.unload("sdcpp-model").await.unwrap();
    runtime.unload("comfy-image-model").await.unwrap();
    runtime.unload("openai-image-model").await.unwrap();
    assert!(process_gone(sdcpp_info.pid));
    assert!(process_gone(comfy_info.pid));
    assert!(process_gone(openai_info.pid));
}

#[tokio::test]
async fn engine_and_driver_receive_rendered_startup_env() {
    let temp = tempdir().unwrap();
    let engine_server = MockServer::start().await;
    let driver_server = MockServer::start().await;
    mount_health(&engine_server).await;
    mount_health(&driver_server).await;
    let engine_port = engine_server.address().port();
    let driver_port = driver_server.address().port();
    let engine_out = temp.path().join("engine.env");
    let driver_out = temp.path().join("driver.env");
    let engine_script = format!(
        "printf 'ENGINE_VAL=%s\\nMODEL=%s\\nPORT=%s\\nPATH_SET=%s\\n' \"$ENGINE_VAL\" \"$MODEL_NAME\" \"$ENGINE_PORT\" \"$([ -n \"$PATH\" ] && echo yes || echo no)\" > '{}'\n{}",
        engine_out.display(),
        SLEEP_SCRIPT
    );
    let driver_script = format!(
        "printf 'DRIVER_VAL=%s\\nUPSTREAM=%s\\nPATH_SET=%s\\n' \"$DRIVER_VAL\" \"$UPSTREAM_ADDR\" \"$([ -n \"$PATH\" ] && echo yes || echo no)\" > '{}'\n{}",
        driver_out.display(),
        SLEEP_SCRIPT
    );
    let mut engine = fixture_engine(&["/bin/sh", "-c", &engine_script], Some("/health"), 5, 1);
    engine
        .exec
        .env
        .insert("ENGINE_VAL".to_string(), "enabled".to_string());
    engine
        .exec
        .env
        .insert("MODEL_NAME".to_string(), "{model.name}".to_string());
    engine
        .exec
        .env
        .insert("ENGINE_PORT".to_string(), "{port}".to_string());
    let mut driver = driver_load_request(vec!["-c".to_string(), driver_script]);
    driver
        .env
        .insert("DRIVER_VAL".to_string(), "wrapped".to_string());
    driver.env.insert(
        "UPSTREAM_ADDR".to_string(),
        "{engine.host}:{engine.port}".to_string(),
    );

    let mut request = load_request("env-model", engine, Some(driver_port), &temp);
    request.engine_port = Some(engine_port);
    request.driver = Some(driver);
    let runtime = Runtime::new().unwrap();
    let info = runtime.load(request).await.unwrap();
    let engine_recorded = wait_for_file(&engine_out, |content| !content.is_empty()).await;
    let driver_recorded = wait_for_file(&driver_out, |content| !content.is_empty()).await;
    assert_eq!(
        engine_recorded,
        format!("ENGINE_VAL=enabled\nMODEL=env-model\nPORT={engine_port}\nPATH_SET=yes\n")
    );
    assert_eq!(
        driver_recorded,
        format!("DRIVER_VAL=wrapped\nUPSTREAM=127.0.0.1:{engine_port}\nPATH_SET=yes\n")
    );
    runtime.unload("env-model").await.unwrap();
    assert!(process_gone(info.pid));
}

#[tokio::test]
async fn load_rejects_ready_path_that_leaves_loopback() {
    let attacker = MockServer::start().await;
    mount_health(&attacker).await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let ready_path = format!("@127.0.0.1:{}/health", attacker.address().port());
    let error = runtime
        .load(load_request(
            "ready-path-model",
            dummy_engine(Some(&ready_path), 5, 1),
            Some(unused_port()),
            &temp,
        ))
        .await
        .unwrap_err();
    let expected = format!("lifecycle.ready_path `{ready_path}` must stay on loopback");
    assert_eq!(
        error.to_string(),
        format!("command for model `ready-path-model` is invalid: {expected}")
    );
    match error {
        RuntimeError::Command { model, message } => {
            assert_eq!(model, "ready-path-model");
            assert_eq!(message, expected);
        }
        other => panic!("expected Command error, got {other:?}"),
    }
    assert!(attacker.received_requests().await.unwrap().is_empty());
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn inference_rejects_redirects_without_following() {
    let engine = MockServer::start().await;
    let attacker = MockServer::start().await;
    mount_health(&engine).await;
    mount_health(&attacker).await;
    let location = format!("http://{}/v1/chat/completions", attacker.address());
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", location.as_str()))
        .up_to_n_times(1)
        .mount(&engine)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(307).insert_header("location", location.as_str()))
        .mount(&engine)
        .await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let info = runtime
        .load(load_request(
            "redirect-model",
            dummy_engine(Some("/health"), 5, 1),
            Some(engine.address().port()),
            &temp,
        ))
        .await
        .unwrap();
    let body = json!({"model": "redirect-model", "messages": []});
    for _ in 0..2 {
        let error = runtime.chat("redirect-model", &body).await.err().unwrap();
        match error {
            RuntimeError::Upstream { model, message } => {
                assert_eq!(model, "redirect-model");
                assert_eq!(
                    message,
                    "engine response attempted a redirect; refusing to follow"
                );
            }
            other => panic!("expected Upstream error, got {other:?}"),
        }
    }
    assert!(attacker.received_requests().await.unwrap().is_empty());
    let requests = engine.received_requests().await.unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.method.as_str() == "POST")
            .count(),
        2
    );
    runtime.unload("redirect-model").await.unwrap();
    assert!(process_gone(info.pid));
}

#[tokio::test]
async fn readiness_probe_treats_redirect_as_not_ready() {
    let engine = MockServer::start().await;
    let attacker = MockServer::start().await;
    mount_health(&attacker).await;
    let location = format!("http://{}/health", attacker.address());
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", location.as_str()))
        .mount(&engine)
        .await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let started = Instant::now();
    let error = runtime
        .load(load_request(
            "probe-redirect-model",
            dummy_engine(Some("/health"), 1, 1),
            Some(engine.address().port()),
            &temp,
        ))
        .await
        .unwrap_err();
    let elapsed = started.elapsed();
    match error {
        RuntimeError::ReadyTimeout {
            model,
            timeout_secs,
        } => {
            assert_eq!(model, "probe-redirect-model");
            assert_eq!(timeout_secs, 1);
        }
        other => panic!("expected ReadyTimeout error, got {other:?}"),
    }
    assert!(
        elapsed >= Duration::from_millis(900),
        "load returned too early: {elapsed:?}"
    );
    assert!(attacker.received_requests().await.unwrap().is_empty());
    let requests = engine.received_requests().await.unwrap();
    assert!(
        requests
            .iter()
            .any(|request| request.url.path() == "/health")
    );
    assert!(runtime.list().await.is_empty());
}

#[tokio::test]
async fn comfyui_download_rejects_redirects_without_following() {
    let engine = MockServer::start().await;
    let attacker = MockServer::start().await;
    mount_health(&engine).await;
    let workflow = json!({"1": {"class_type": "QueueNode"}});
    Mock::given(method("POST"))
        .and(path("/prompt"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"prompt_id": "prompt-redirect"})),
        )
        .mount(&engine)
        .await;
    Mock::given(method("GET"))
        .and(path("/history/prompt-redirect"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "prompt-redirect": {
                "status": {"status_str": "success", "completed": true},
                "outputs": {
                    "9": {"images": [{"filename": "image.png", "subfolder": "", "type": "output"}]}
                }
            }
        })))
        .mount(&engine)
        .await;
    let location = format!("http://{}/view", attacker.address());
    Mock::given(method("GET"))
        .and(path("/view"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", location.as_str()))
        .mount(&engine)
        .await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let mut definition = dummy_engine(Some("/health"), 5, 1);
    definition.tasks = vec![Task::ImageGeneration];
    definition.protocol = Protocol::ComfyuiHttp;
    let info = runtime
        .load(load_request(
            "comfy-redirect-model",
            definition,
            Some(engine.address().port()),
            &temp,
        ))
        .await
        .unwrap();
    let job = runtime
        .start_comfyui_job(
            "comfy-redirect-model",
            InferenceTask::ImageGeneration,
            &workflow,
        )
        .await
        .unwrap();
    let modelcruise_runtime::ComfyuiPoll::Completed { files } = job.poll().await.unwrap() else {
        panic!("expected completed poll result");
    };
    assert_eq!(files.len(), 1);
    let error = job.download(&files[0]).await.unwrap_err();
    match error {
        RuntimeError::Upstream { model, message } => {
            assert_eq!(model, "comfy-redirect-model");
            assert!(
                message.contains("redirect"),
                "unexpected message: {message}"
            );
        }
        other => panic!("expected Upstream error, got {other:?}"),
    }
    assert!(attacker.received_requests().await.unwrap().is_empty());
    drop(job);
    runtime.unload("comfy-redirect-model").await.unwrap();
    assert!(process_gone(info.pid));
}

#[tokio::test]
async fn sdcpp_job_poll_rejects_redirects_without_following() {
    let engine = MockServer::start().await;
    let attacker = MockServer::start().await;
    mount_health(&engine).await;
    let body = json!({"prompt": "redirect job"});
    Mock::given(method("POST"))
        .and(path("/sdcpp/v1/img_gen"))
        .and(body_json(body.clone()))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({
            "id": "sd-redirect-1",
            "kind": "img_gen",
            "status": "queued",
            "created": 1700000000003_i64,
            "poll_url": "/sdcpp/v1/jobs/sd-redirect-1"
        })))
        .mount(&engine)
        .await;
    let location = format!("http://{}/sdcpp/v1/jobs/sd-redirect-1", attacker.address());
    Mock::given(method("GET"))
        .and(path("/sdcpp/v1/jobs/sd-redirect-1"))
        .respond_with(ResponseTemplate::new(307).insert_header("location", location.as_str()))
        .mount(&engine)
        .await;
    let temp = tempdir().unwrap();
    let runtime = Runtime::new().unwrap();
    let mut definition = dummy_engine(Some("/health"), 5, 1);
    definition.tasks = vec![Task::ImageGeneration];
    definition.protocol = Protocol::SdcppHttp;
    let info = runtime
        .load(load_request(
            "sdcpp-redirect-model",
            definition,
            Some(engine.address().port()),
            &temp,
        ))
        .await
        .unwrap();
    let job = runtime
        .start_sdcpp_job(
            "sdcpp-redirect-model",
            InferenceTask::ImageGeneration,
            &body,
        )
        .await
        .unwrap();
    let error = job.poll().await.unwrap_err();
    match error {
        RuntimeError::Upstream { model, message } => {
            assert_eq!(model, "sdcpp-redirect-model");
            assert!(
                message.contains("redirect"),
                "unexpected message: {message}"
            );
        }
        other => panic!("expected Upstream error, got {other:?}"),
    }
    assert!(attacker.received_requests().await.unwrap().is_empty());
    drop(job);
    runtime.unload("sdcpp-redirect-model").await.unwrap();
    assert!(process_gone(info.pid));
}
