use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::Value;
use tar::Builder;
use tar::Header;
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const REGISTRY: &str = r#"schema = 1
name = "example"
description = "Example registry"
"#;

const MODEL_PATH: &str = "models/qwen-demo-q4/model.toml";
const ENGINE_PATH: &str = "engines/llama.cpp/engine.toml";
const ENGINE_PACKAGE_PATH: &str = "packages/engine/llama.cpp-cuda/2026.12.0.toml";
const DRIVER_PACKAGE_PATH: &str = "packages/driver/polystrata-go/0.5.0.toml";
const LOCAL_PACKAGE_PATH: &str = "packages/engine/example-local/1.0.0.toml";

const VALID_STDOUT: &str =
    "models: 1, engines: 1, engine packages: 1, driver packages: 1\nlint passed (0 warnings)\n";

const ENGINE_INSTALLED_LINE: &str =
    "installed engine package llama.cpp-cuda 2026.12.0 (variant cuda, engine llama.cpp b5140)\n";
const ENGINE_ALREADY_INSTALLED_LINE: &str =
    "engine package llama.cpp-cuda 2026.12.0 is already installed\n";
const DEMO_MODEL_TEXT: &str = "example demo model payload\n";
const DEMO_MODEL_SHA256: &str = "cf50b9958b835299834181ccba4ec9a992a4b23b9fa14171ab0597c99e811327";
const MOCK_SHA256: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OSC52_ESC: &str = "\u{1b}]52;c;c2VjcmV0\u{7}";

const MODEL: &str = r#"schema = 1
name = "qwen-demo-q4"
description = "Qwen demo instruction model"
tasks = ["chat"]
aliases = ["qwen"]

[engine]
name = "llama.cpp"
version = ">=b4500, <b6000"

[source]
uri = "hf://example/qwen-demo"
revision = "main"
include = ["qwen-demo-q4.gguf"]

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

const ENGINE: &str = r#"schema = 1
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

[lifecycle]
ready_path = "/health"
ready_timeout_secs = 120
shutdown_grace_secs = 10
max_in_flight = 1

[resources]
min_vram = "4GiB"
"#;

const ENGINE_PACKAGE: &str = r#"schema = 1
kind = "engine"
name = "llama.cpp-cuda"
version = "2026.12.0"
entrypoint = "llama-server"
variant = "cuda"
provides = [{ engine = "llama.cpp", version = "b5140" }]

[requires]
platform = ["linux-x86_64"]
runtime = ["cuda>=13"]

[source]
kind = "github-release"
repo = "example/llama-demo"
tag = "b5140"
asset = "llama-b5140-bin-ubuntu-cuda-x64.zip"
sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
"#;

const DRIVER_PACKAGE: &str = r#"schema = 1
kind = "driver"
name = "polystrata-go"
version = "0.5.0"
entrypoint = "polystrata-go"
protocol = "openai-http"
wraps = [{ engine = "polystrata", version = ">=0.2.20-poly.14, <0.3" }]

[source]
kind = "forgejo-release"
server = "https://git.example.com"
repo = "example/polystrata-go"
tag = "v0.5.0"
asset = "polystrata-go-linux-x86_64.tar.gz"
sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
"#;

const LOCAL_PACKAGE: &str = r#"schema = 1
kind = "engine"
name = "example-local"
version = "1.0.0"
entrypoint = "example-local"
variant = "cpu"
provides = [{ engine = "example-local", version = "1.0.0" }]

[source]
kind = "local"
path = "packages/local/example-local.bin"
"#;

const E2E_ENGINE_PACKAGE: &str = r#"schema = 1
kind = "engine"
name = "llama.cpp-cuda"
version = "2026.12.0"
entrypoint = "llama-server"
variant = "cuda"
provides = [{ engine = "llama.cpp", version = "b5140" }]

[source]
kind = "local"
path = "artifacts/llama-demo.tar.gz"
"#;

fn write_file(root: &Path, relative: &str, contents: &str) {
    let path = root.join(relative);
    let parent = path.parent().expect("fixture parent");
    std::fs::create_dir_all(parent).expect("mkdir");
    std::fs::write(path, contents).expect("write fixture");
}

fn valid_registry() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create tempdir");
    let root = dir.path();
    write_file(root, "registry.toml", REGISTRY);
    write_file(root, MODEL_PATH, MODEL);
    write_file(root, ENGINE_PATH, ENGINE);
    write_file(root, ENGINE_PACKAGE_PATH, ENGINE_PACKAGE);
    write_file(root, DRIVER_PACKAGE_PATH, DRIVER_PACKAGE);
    dir
}

fn expected_counts(
    models: usize,
    engines: usize,
    engine_packages: usize,
    driver_packages: usize,
) -> Value {
    serde_json::json!({
        "models": models,
        "engines": engines,
        "engine_packages": engine_packages,
        "driver_packages": driver_packages,
    })
}

fn mc_command(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mc"));
    command.args(args);
    command
}

fn run_mc(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mc"))
        .args(args)
        .output()
        .expect("run mc")
}

fn stdout_text(output: &Output) -> &str {
    std::str::from_utf8(&output.stdout).expect("utf-8 stdout")
}

fn stderr_text(output: &Output) -> &str {
    std::str::from_utf8(&output.stderr).expect("utf-8 stderr")
}

fn assert_no_terminal_control_bytes(output: &Output) {
    for (name, bytes) in [
        ("stdout", output.stdout.as_slice()),
        ("stderr", output.stderr.as_slice()),
    ] {
        let clean = bytes
            .iter()
            .all(|byte| !byte.is_ascii_control() || *byte == b'\n' || *byte == b'\t');
        assert!(
            clean,
            "{name} contains terminal control bytes: {:?}",
            String::from_utf8_lossy(bytes)
        );
    }
}

fn assert_client_error(output: &Output) {
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = stderr_text(output);
    assert!(stderr.starts_with("error: "), "stderr: {stderr}");
    assert!(stderr.len() > "error: ".len(), "stderr: {stderr}");
    assert!(!stderr.contains("panicked"), "stderr: {stderr}");
}

fn run_with_timeout(mut command: Command, timeout: Duration) -> Output {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mc");
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait().expect("poll mc") {
            Some(_) => break,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("mc did not exit within {timeout:?}");
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    child.wait_with_output().expect("collect mc output")
}

fn git_ok(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "user.name=Example",
            "-c",
            "user.email=example@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn build_tar_gz(path: &Path) {
    let parent = path.parent().expect("archive parent");
    std::fs::create_dir_all(parent).expect("create archive dir");
    let file = std::fs::File::create(path).expect("create archive");
    let encoder = GzEncoder::new(file, Compression::default());
    let mut builder = Builder::new(encoder);
    let data = b"#!/bin/sh\necho llama-demo\n";
    let mut header = Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    builder
        .append_data(&mut header, "llama-server", &data[..])
        .expect("append archive entry");
    let encoder = builder.into_inner().expect("finish archive");
    let _file = encoder.finish().expect("finish gzip");
}

fn file_uri(path: &Path) -> String {
    format!("file://{}", path.to_str().expect("utf-8 path"))
}

fn file_model_toml(name: &str, uri: &str, sha256: Option<&str>) -> String {
    let sha_line = match sha256 {
        Some(value) => format!("sha256 = \"{value}\"\n"),
        None => String::new(),
    };
    format!(
        "schema = 1\nname = \"{name}\"\ndescription = \"File-backed demo model\"\ntasks = [\"chat\"]\n\n[engine]\nname = \"llama.cpp\"\nversion = \">=b4500, <b6000\"\n\n[source]\nuri = \"{uri}\"\n{sha_line}"
    )
}

fn e2e_registry() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create tempdir");
    let root = dir.path();
    write_file(root, "registry.toml", REGISTRY);
    write_file(root, ENGINE_PATH, ENGINE);
    write_file(root, ENGINE_PACKAGE_PATH, E2E_ENGINE_PACKAGE);
    write_file(root, "model-data/demo.gguf", DEMO_MODEL_TEXT);
    build_tar_gz(&root.join("artifacts/llama-demo.tar.gz"));
    let uri = file_uri(&root.join("model-data/demo.gguf"));
    let file_model = file_model_toml("file-demo", &uri, Some(DEMO_MODEL_SHA256));
    write_file(root, "models/file-demo/model.toml", &file_model);
    let plain_model = file_model_toml("plain-demo", &uri, None);
    write_file(root, "models/plain-demo/model.toml", &plain_model);
    dir
}

fn pulled_line(model: &str) -> String {
    format!("pulled {model} (llama.cpp b5140, variant cuda, package llama.cpp-cuda 2026.12.0)\n")
}

struct ServerProcess {
    child: Child,
    url: String,
}

impl ServerProcess {
    fn url(&self) -> &str {
        &self.url
    }
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_server(mut command: Command) -> ServerProcess {
    command.env_remove("RUST_LOG");
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn mc serve");
    let stdout = child.stdout.take().expect("server stdout");
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let read = reader.read_line(&mut line);
    if !matches!(read, Ok(count) if count > 0) {
        let mut stderr = child.stderr.take().expect("server stderr");
        let _ = child.kill();
        let _ = child.wait();
        let mut message = String::new();
        let _ = stderr.read_to_string(&mut message);
        panic!("mc serve failed to start: {message}");
    }
    let url = line
        .trim()
        .strip_prefix("listening on ")
        .expect("listening address")
        .to_string();
    ServerProcess { child, url }
}

fn registry_serve_command(registry: &Path, home: &Path) -> Command {
    let mut command = mc_command(&["serve", "--host", "127.0.0.1", "--port", "0"]);
    command.arg("--registry").arg(registry);
    command.env("MC_HOME", home);
    command.env_remove("MC_REGISTRY");
    command.env_remove("MC_SERVER");
    command
}

fn run_client(server: &ServerProcess, args: &[&str]) -> Output {
    let mut command = mc_command(args);
    command.env("MC_SERVER", server.url());
    command.env_remove("MC_HOME");
    command.env_remove("MC_REGISTRY");
    command.output().expect("run mc client")
}

fn mock_ndjson_server(body: String) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
    listener.set_nonblocking(true).expect("set nonblocking");
    let url = format!("http://{}", listener.local_addr().expect("mock addr"));
    let handle = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        let (mut stream, _) = loop {
            match listener.accept() {
                Ok(pair) => break pair,
                Err(err)
                    if err.kind() == std::io::ErrorKind::WouldBlock
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(err) => panic!("mock accept failed: {err}"),
            }
        };
        stream.set_nonblocking(false).expect("set blocking");
        let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
        let mut content_length = 0usize;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                break;
            }
            let lower = line.to_ascii_lowercase();
            if let Some(value) = lower.strip_prefix("content-length:") {
                content_length = value.trim().parse().unwrap_or(0);
            }
        }
        let mut request_body = vec![0u8; content_length];
        let _ = reader.read_exact(&mut request_body);
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream
            .write_all(response.as_bytes())
            .expect("write mock response");
        stream.flush().expect("flush mock response");
    });
    (url, handle)
}

fn mock_command(mock_server: &MockServer, args: &[&str]) -> Command {
    let mut command = mc_command(args);
    command.env("MC_SERVER", mock_server.uri());
    command.env_remove("MC_HOME");
    command.env_remove("MC_REGISTRY");
    command
}

fn run_mock(mock_server: &MockServer, args: &[&str]) -> Output {
    let mut command = mock_command(mock_server, args);
    command.output().expect("run mc against mock")
}

fn run_mock_with_stdin(
    mock_server: &MockServer,
    args: &[&str],
    stdin_data: &str,
    timeout: Duration,
) -> Output {
    let mut command = mock_command(mock_server, args);
    command.stdin(Stdio::piped());
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mc");
    {
        let mut stdin = child.stdin.take().expect("mc stdin");
        let _ = stdin.write_all(stdin_data.as_bytes());
    }
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait().expect("poll mc") {
            Some(_) => break,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("mc did not exit within {timeout:?}");
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    child.wait_with_output().expect("collect mc output")
}

fn sse_response_body(chunks: &[Option<&str>]) -> String {
    let mut body = String::new();
    for chunk in chunks {
        let data = match chunk {
            Some(content) => serde_json::json!({"choices": [{"delta": {"content": content}}]}),
            None => serde_json::json!({"choices": [{"delta": {"content": null}}]}),
        };
        body.push_str("data: ");
        body.push_str(&data.to_string());
        body.push_str("\n\n");
    }
    body.push_str("data: [DONE]\n\n");
    body
}

fn sse_template(chunks: &[Option<&str>]) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(sse_response_body(chunks), "text/event-stream")
}

fn engine_package_json(
    name: &str,
    version: &str,
    variant: Option<&str>,
    provides: &[(&str, &str)],
    entrypoint: Option<&str>,
    digest: &str,
) -> Value {
    let provides: Vec<Value> = provides
        .iter()
        .map(|(engine, version)| serde_json::json!({"engine": engine, "version": version}))
        .collect();
    serde_json::json!({
        "kind": "engine",
        "name": name,
        "version": version,
        "variant": variant,
        "provides": provides,
        "protocol": null,
        "wraps": [],
        "entrypoint": entrypoint,
        "args": [],
        "lifecycle": {
            "ready_path": null,
            "ready_timeout_secs": null,
            "shutdown_grace_secs": null,
        },
        "template_target": null,
        "digest": digest,
    })
}

fn driver_package_json(
    name: &str,
    version: &str,
    protocol: Option<&str>,
    wraps: &[(&str, &str)],
    entrypoint: Option<&str>,
    digest: &str,
) -> Value {
    let wraps: Vec<Value> = wraps
        .iter()
        .map(|(engine, version)| serde_json::json!({"engine": engine, "version": version}))
        .collect();
    serde_json::json!({
        "kind": "driver",
        "name": name,
        "version": version,
        "variant": null,
        "provides": [],
        "protocol": protocol,
        "wraps": wraps,
        "entrypoint": entrypoint,
        "args": [],
        "lifecycle": {
            "ready_path": null,
            "ready_timeout_secs": null,
            "shutdown_grace_secs": null,
        },
        "template_target": null,
        "digest": digest,
    })
}

#[test]
fn source_lint_passes_for_valid_registry() {
    let dir = valid_registry();
    let root = dir.path().to_str().expect("utf-8 path");
    let output = run_mc(&["source", "lint", root]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).expect("utf-8 stdout");
    assert_eq!(stdout, VALID_STDOUT);
}

#[test]
fn source_lint_defaults_to_current_directory() {
    let dir = valid_registry();
    let output = Command::new(env!("CARGO_BIN_EXE_mc"))
        .args(["source", "lint"])
        .current_dir(dir.path())
        .output()
        .expect("run mc");
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).expect("utf-8 stdout");
    assert_eq!(stdout, VALID_STDOUT);
}

#[test]
fn source_lint_json_outputs_pretty_report() {
    let dir = valid_registry();
    let root = dir.path().to_str().expect("utf-8 path");
    let output = run_mc(&["source", "lint", root, "--json"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).expect("utf-8 stdout");
    assert!(stdout.starts_with("{\n  "));
    assert!(stdout.ends_with('\n'));
    assert!(!stdout.contains("lint passed"));
    assert!(!stdout.contains("models: 1"));
    let report: Value = serde_json::from_str(&stdout).expect("parse report json");
    assert_eq!(report["registry"], "example");
    assert_eq!(report["counts"], expected_counts(1, 1, 1, 1));
    assert_eq!(report["diagnostics"], serde_json::json!([]));
}

#[test]
fn source_lint_fails_for_invalid_registry() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let root = dir.path().to_str().expect("utf-8 path");
    let output = run_mc(&["source", "lint", root]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).expect("utf-8 stdout");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(
        lines[0],
        "models: 0, engines: 0, engine packages: 0, driver packages: 0"
    );
    assert!(lines[1].starts_with("error: registry.toml: "));
    assert_ne!(lines[1], "error: registry.toml: ");
    assert_eq!(lines[2], "lint failed (1 errors, 0 warnings)");
}

#[test]
fn source_lint_json_fails_for_invalid_registry() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let root = dir.path().to_str().expect("utf-8 path");
    let output = run_mc(&["source", "lint", root, "--json"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).expect("utf-8 stdout");
    assert!(!stdout.contains("lint failed"));
    let report: Value = serde_json::from_str(&stdout).expect("parse report json");
    assert!(report["registry"].is_null());
    assert_eq!(report["counts"], expected_counts(0, 0, 0, 0));
    let diagnostics = report["diagnostics"].as_array().expect("diagnostics");
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0]["severity"], "error");
    assert_eq!(diagnostics[0]["path"], "registry.toml");
    let message = diagnostics[0]["message"].as_str().expect("message");
    assert!(!message.is_empty());
}

#[test]
fn source_lint_prints_warnings_without_failing() {
    let dir = valid_registry();
    write_file(dir.path(), LOCAL_PACKAGE_PATH, LOCAL_PACKAGE);
    let root = dir.path().to_str().expect("utf-8 path");
    let output = run_mc(&["source", "lint", root]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).expect("utf-8 stdout");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(
        lines[0],
        "models: 1, engines: 1, engine packages: 2, driver packages: 1"
    );
    let prefix = format!("warning: {LOCAL_PACKAGE_PATH}: ");
    assert!(lines[1].starts_with(prefix.as_str()));
    assert!(lines[1].len() > prefix.len());
    assert_eq!(lines[2], "lint passed (1 warnings)");
}

#[test]
fn source_lint_sanitizes_control_sequences_in_diagnostics() {
    let dir = valid_registry();
    let injected_engine = ENGINE.replace(
        "prefer = [\"cuda\", \"rocm\", \"metal\", \"cpu\"]",
        "prefer = [\"cuda\\u001b]52;c;c2VjcmV0\\u0007\", \"cuda\\u001b]52;c;c2VjcmV0\\u0007\"]",
    );
    assert_ne!(injected_engine, ENGINE);
    write_file(dir.path(), ENGINE_PATH, &injected_engine);
    let injected_dir = format!("evil{OSC52_ESC}");
    write_file(
        dir.path(),
        &format!("engines/{injected_dir}/engine.toml"),
        ENGINE,
    );
    let root = dir.path().to_str().expect("utf-8 path");

    let output = run_mc(&["source", "lint", root]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stderr.is_empty());
    assert_no_terminal_control_bytes(&output);
    let stdout = stdout_text(&output);
    assert!(stdout.contains('?'), "stdout: {stdout}");
    assert!(
        stdout.contains("duplicate variant `cuda?]52;c;c2VjcmV0?`"),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains(
            "error: engines/evil?]52;c;c2VjcmV0?/engine.toml: directory name \"evil?]52;c;c2VjcmV0?\" does not match engine name \"llama.cpp\""
        ),
        "stdout: {stdout}"
    );

    let output = run_mc(&["source", "lint", root, "--json"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stderr.is_empty());
    assert!(!output.stdout.contains(&0x1b_u8));
    assert!(!output.stdout.contains(&0x07_u8));
    let raw = stdout_text(&output);
    assert!(raw.contains("\\u001b"), "raw: {raw}");
    assert!(raw.contains("\\u0007"), "raw: {raw}");
    let report: Value = serde_json::from_str(raw).expect("parse lint report json");
    let diagnostics = report["diagnostics"].as_array().expect("diagnostics");
    assert!(diagnostics.iter().any(|diagnostic| {
        diagnostic["message"]
            .as_str()
            .is_some_and(|message| message.contains(&format!("cuda{OSC52_ESC}")))
    }));
    assert!(diagnostics.iter().any(|diagnostic| {
        diagnostic["path"]
            .as_str()
            .is_some_and(|path| path.contains(&format!("evil{OSC52_ESC}")))
    }));
}

#[test]
fn version_flag_reports_mc_and_version() {
    let output = run_mc(&["--version"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).expect("utf-8 stdout");
    assert_eq!(stdout.trim(), "mc 0.3.0");
}

#[test]
fn serve_rejects_non_loopback_host_before_binding() {
    let home = tempfile::tempdir().expect("create tempdir");
    let mut command = mc_command(&["serve", "--host", "0.0.0.0", "--port", "0"]);
    command.env("MC_HOME", home.path());
    command.env_remove("MC_REGISTRY");
    command.env_remove("MC_SERVER");
    command.current_dir(home.path());
    let output = run_with_timeout(command, Duration::from_secs(5));
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = stderr_text(&output);
    assert!(stderr.contains("non-loopback"));
    assert!(!stderr.contains("panicked"));
}

#[test]
fn serve_reports_bind_failure() {
    let home = tempfile::tempdir().expect("create tempdir");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port().to_string();
    let mut command = mc_command(&["serve", "--host", "127.0.0.1", "--port", port.as_str()]);
    command.env("MC_HOME", home.path());
    command.env_remove("MC_REGISTRY");
    command.env_remove("MC_SERVER");
    command.current_dir(home.path());
    let output = run_with_timeout(command, Duration::from_secs(5));
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = stderr_text(&output);
    assert!(stderr.contains("failed to bind"));
    assert!(!stderr.contains("panicked"));
    drop(listener);
}

#[test]
fn serve_rejects_invalid_registry_directory() {
    let home = tempfile::tempdir().expect("create tempdir");
    let missing = home.path().join("missing-registry");
    let mut command = mc_command(&["serve", "--host", "127.0.0.1", "--port", "0"]);
    command.arg("--registry").arg(missing);
    command.env("MC_HOME", home.path());
    command.env_remove("MC_REGISTRY");
    command.env_remove("MC_SERVER");
    command.current_dir(home.path());
    let output = run_with_timeout(command, Duration::from_secs(5));
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = stderr_text(&output);
    assert!(stderr.starts_with("error: "), "stderr: {stderr}");
    assert!(!stderr.contains("listening on"), "stderr: {stderr}");
    assert!(!stderr.contains("panicked"), "stderr: {stderr}");
}

#[test]
fn serve_resolves_local_registry() {
    let registry = e2e_registry();
    let home = tempfile::tempdir().expect("create tempdir");
    let empty = tempfile::tempdir().expect("create tempdir");

    let mut command = mc_command(&["serve", "--host", "127.0.0.1", "--port", "0"]);
    command.env("MC_HOME", home.path());
    command.env_remove("MC_REGISTRY");
    command.env_remove("MC_SERVER");
    command.current_dir(registry.path());
    let server = start_server(command);
    let output = run_client(&server, &["show", "plain-demo", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let value: Value = serde_json::from_str(stdout_text(&output)).expect("parse show json");
    assert_eq!(value["name"], "plain-demo");
    assert_eq!(value["installed"].as_bool(), Some(false));
    drop(server);

    let mut command = mc_command(&["serve", "--host", "127.0.0.1", "--port", "0"]);
    command.env("MC_HOME", home.path());
    command.env("MC_REGISTRY", registry.path());
    command.env_remove("MC_SERVER");
    command.current_dir(empty.path());
    let server = start_server(command);
    let output = run_client(&server, &["show", "plain-demo", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let value: Value = serde_json::from_str(stdout_text(&output)).expect("parse show json");
    assert_eq!(value["name"], "plain-demo");
    assert_eq!(value["installed"].as_bool(), Some(false));
    drop(server);

    let mut command = mc_command(&["serve", "--host", "127.0.0.1", "--port", "0"]);
    command.arg("--registry").arg(registry.path());
    command.env("MC_HOME", home.path());
    command.env("MC_REGISTRY", empty.path().join("missing-registry"));
    command.env_remove("MC_SERVER");
    command.current_dir(empty.path());
    let server = start_server(command);
    let output = run_client(&server, &["show", "plain-demo", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let value: Value = serde_json::from_str(stdout_text(&output)).expect("parse show json");
    assert_eq!(value["installed"].as_bool(), Some(false));
}

#[test]
fn client_sources_lifecycle() {
    let home = tempfile::tempdir().expect("create tempdir");
    let empty = tempfile::tempdir().expect("create tempdir");
    let origin = tempfile::tempdir().expect("create tempdir");
    write_file(origin.path(), "registry.toml", REGISTRY);
    git_ok(origin.path(), &["init"]);
    git_ok(origin.path(), &["add", "registry.toml"]);
    git_ok(origin.path(), &["commit", "-m", "initial"]);
    let initial_commit = git_ok(origin.path(), &["rev-parse", "HEAD"]);
    let branch = git_ok(origin.path(), &["rev-parse", "--abbrev-ref", "HEAD"]);

    let mut command = mc_command(&["serve", "--host", "127.0.0.1", "--port", "0"]);
    command.env("MC_HOME", home.path());
    command.env_remove("MC_REGISTRY");
    command.env_remove("MC_SERVER");
    command.current_dir(empty.path());
    let server = start_server(command);
    let origin_path = origin.path().to_str().expect("utf-8 path");

    let output = run_client(&server, &["source", "list"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), "no sources\n");
    assert!(output.stderr.is_empty());

    let output = run_client(&server, &["source", "add", "demo-source", origin_path]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), "added source demo-source\n");
    assert!(output.stderr.is_empty());

    let expected_list = format!(
        "source demo-source: {origin_path} ref=- root=- cached=yes commit={initial_commit}"
    );
    let output = run_client(&server, &["source", "list"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output).trim_end(), expected_list.as_str());

    let output = run_client(&server, &["source", "list", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let listed: Value = serde_json::from_str(stdout_text(&output)).expect("parse sources json");
    let sources = listed["sources"].as_array().expect("sources array");
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0]["id"], "demo-source");
    assert_eq!(sources[0]["git"], origin_path);
    assert!(sources[0]["ref"].is_null());
    assert!(sources[0]["root"].is_null());
    assert_eq!(sources[0]["cached"].as_bool(), Some(true));
    assert_eq!(sources[0]["commit"], initial_commit.as_str());

    let output = run_client(&server, &["source", "add", "demo-source", origin_path]);
    assert_client_error(&output);

    write_file(origin.path(), "marker.txt", "second revision\n");
    git_ok(origin.path(), &["add", "marker.txt"]);
    git_ok(origin.path(), &["commit", "-m", "second"]);
    let second_commit = git_ok(origin.path(), &["rev-parse", "HEAD"]);
    assert_ne!(second_commit, initial_commit);

    let output = run_client(&server, &["source", "update", "demo-source"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout_text(&output),
        format!("updated source demo-source (commit {second_commit})\n")
    );
    assert!(output.stderr.is_empty());

    let output = run_client(&server, &["source", "update"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout_text(&output),
        format!("updated source demo-source (commit {second_commit})\n")
    );

    let output = run_client(&server, &["source", "update", "demo-source", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let response: Value = serde_json::from_str(stdout_text(&output)).expect("parse update json");
    assert_eq!(response["source"]["id"], "demo-source");
    assert_eq!(response["source"]["commit"], second_commit.as_str());
    assert_eq!(response["source"]["cached"].as_bool(), Some(true));
    assert!(response["source"]["ref"].is_null());

    let output = run_client(&server, &["source", "update", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let response: Value =
        serde_json::from_str(stdout_text(&output)).expect("parse update all json");
    let updated = response["updated"].as_array().expect("updated array");
    assert_eq!(updated.len(), 1);
    assert_eq!(updated[0]["id"], "demo-source");
    assert_eq!(updated[0]["commit"], second_commit.as_str());

    let output = run_client(
        &server,
        &[
            "source",
            "add",
            "other-source",
            origin_path,
            "--root",
            "subdir",
            "--ref",
            branch.as_str(),
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let added: Value = serde_json::from_str(stdout_text(&output)).expect("parse added json");
    assert_eq!(added["source"]["id"], "other-source");
    assert_eq!(added["source"]["git"], origin_path);
    assert_eq!(added["source"]["ref"], branch.as_str());
    assert_eq!(added["source"]["root"], "subdir");
    assert_eq!(added["source"]["cached"].as_bool(), Some(true));
    assert_eq!(added["source"]["commit"], second_commit.as_str());

    let output = run_client(&server, &["source", "remove", "other-source"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), "removed source other-source\n");

    let output = run_client(&server, &["source", "remove", "demo-source", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let removed: Value = serde_json::from_str(stdout_text(&output)).expect("parse removed json");
    assert_eq!(removed, serde_json::json!({"removed": "demo-source"}));
    let output = run_client(&server, &["source", "list"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), "no sources\n");

    let output = run_client(&server, &["source", "remove", "missing-source"]);
    assert_client_error(&output);
    let output = run_client(&server, &["source", "update", "missing-source", "--json"]);
    assert_client_error(&output);
}

#[test]
fn client_engine_commands() {
    let registry = e2e_registry();
    let home = tempfile::tempdir().expect("create tempdir");
    let server = start_server(registry_serve_command(registry.path(), home.path()));

    let output = run_client(&server, &["engine", "list"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), "no engine packages installed\n");
    assert!(output.stderr.is_empty());
    let output = run_client(&server, &["engine", "list", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let listed: Value = serde_json::from_str(stdout_text(&output)).expect("parse engines json");
    assert_eq!(listed["engines"], serde_json::json!([]));

    let output = run_client(
        &server,
        &[
            "engine",
            "install",
            "llama.cpp",
            "--variant",
            "cuda",
            "--engine-version",
            ">=b4500, <b6000",
        ],
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), ENGINE_INSTALLED_LINE);
    assert!(output.stderr.is_empty());

    let output = run_client(&server, &["engine", "list"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let stdout = stdout_text(&output);
    let line = stdout.strip_suffix('\n').expect("trailing newline");
    let prefix = "package llama.cpp-cuda 2026.12.0 variant=cuda provides=llama.cpp@b5140 entrypoint=llama-server digest=sha256:";
    let digest = line.strip_prefix(prefix).expect("engine list prefix");
    assert_eq!(digest.len(), 64);
    assert!(digest.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let expected_digest = format!("sha256:{digest}");

    let output = run_client(&server, &["engine", "install", "llama.cpp"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), ENGINE_ALREADY_INSTALLED_LINE);
    assert!(output.stderr.is_empty());

    let output = run_client(&server, &["engine", "install", "llama.cpp", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let response: Value = serde_json::from_str(stdout_text(&output)).expect("parse install json");
    assert_eq!(response["engine"], "llama.cpp");
    assert_eq!(response["engine_version"], "b5140");
    assert_eq!(response["already_installed"].as_bool(), Some(true));
    assert_eq!(response["package"]["name"], "llama.cpp-cuda");
    assert_eq!(response["package"]["version"], "2026.12.0");
    assert_eq!(response["package"]["variant"], "cuda");
    assert_eq!(response["package"]["entrypoint"], "llama-server");
    assert_eq!(
        response["package"]["provides"],
        serde_json::json!([{"engine": "llama.cpp", "version": "b5140"}])
    );
    assert_eq!(response["package"]["digest"], expected_digest.as_str());

    let output = run_client(&server, &["engine", "list", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let listed: Value = serde_json::from_str(stdout_text(&output)).expect("parse engines json");
    let engines = listed["engines"].as_array().expect("engines array");
    assert_eq!(engines.len(), 1);
    assert_eq!(engines[0]["name"], "llama.cpp-cuda");
    assert_eq!(engines[0]["digest"], expected_digest.as_str());

    let output = run_client(&server, &["engine", "install", "missing-engine"]);
    assert_client_error(&output);
    let output = run_client(&server, &["engine", "install", "missing-engine", "--json"]);
    assert_client_error(&output);
}

#[test]
fn client_pull_and_models_lifecycle() {
    let registry = e2e_registry();
    let home = tempfile::tempdir().expect("create tempdir");
    let server = start_server(registry_serve_command(registry.path(), home.path()));
    let uri = file_uri(&registry.path().join("model-data/demo.gguf"));
    let demo_size = DEMO_MODEL_TEXT.len();
    let expected_file_digest = format!("sha256:{DEMO_MODEL_SHA256}");

    let output = run_client(&server, &["list"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), "no models installed\n");
    assert!(output.stderr.is_empty());
    let output = run_client(&server, &["list", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let listed: Value = serde_json::from_str(stdout_text(&output)).expect("parse models json");
    assert_eq!(listed["models"], serde_json::json!([]));

    let dry_run_before = format!(
        "model: file-demo\nrevision: -\nengine: llama.cpp b5140 variant=cuda package=llama.cpp-cuda 2026.12.0 installed=no\nfile: demo.gguf size={demo_size} sha256={DEMO_MODEL_SHA256}\n"
    );
    let output = run_client(&server, &["pull", "file-demo", "--dry-run"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), dry_run_before);
    assert!(output.stderr.is_empty());

    let output = run_client(&server, &["pull", "file-demo", "--dry-run", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let plan: Value = serde_json::from_str(stdout_text(&output)).expect("parse pull plan json");
    assert_eq!(plan["model"], "file-demo");
    assert!(plan["revision"].is_null());
    let files = plan["files"].as_array().expect("plan files");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["path"], "demo.gguf");
    assert_eq!(files[0]["size"].as_u64(), Some(demo_size as u64));
    assert_eq!(files[0]["sha256"], DEMO_MODEL_SHA256);
    assert_eq!(plan["engine"]["engine"], "llama.cpp");
    assert_eq!(plan["engine"]["engine_version"], "b5140");
    assert_eq!(plan["engine"]["variant"], "cuda");
    assert_eq!(plan["engine"]["package"], "llama.cpp-cuda");
    assert_eq!(plan["engine"]["package_version"], "2026.12.0");
    assert_eq!(plan["engine"]["installed"].as_bool(), Some(false));

    let output = run_client(&server, &["show", "file-demo"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout_text(&output),
        format!("name: file-demo\ninstalled: false\nengine: llama.cpp\nsource: {uri}\n")
    );
    assert!(output.stderr.is_empty());

    let output = run_client(&server, &["pull", "file-demo"]);
    assert_client_error(&output);
    let stderr = stderr_text(&output);
    assert!(
        stderr.contains("mc engine install llama.cpp"),
        "stderr: {stderr}"
    );
    let output = run_client(&server, &["pull", "file-demo", "--json"]);
    assert_client_error(&output);

    let output = run_client(&server, &["engine", "install", "llama.cpp"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), ENGINE_INSTALLED_LINE);
    assert!(output.stderr.is_empty());

    let output = run_client(&server, &["pull", "file-demo", "--dry-run"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout_text(&output),
        format!(
            "model: file-demo\nrevision: -\nengine: llama.cpp b5140 variant=cuda package=llama.cpp-cuda 2026.12.0 installed=yes\nfile: demo.gguf size={demo_size} sha256={DEMO_MODEL_SHA256}\n"
        )
    );

    let output = run_client(&server, &["pull", "file-demo"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_eq!(
        stdout_text(&output),
        format!(
            "fetching demo.gguf ({demo_size} bytes)\nstored demo.gguf ({demo_size} bytes, sha256:{DEMO_MODEL_SHA256})\n{}",
            pulled_line("file-demo")
        )
    );

    let output = run_client(&server, &["list"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout_text(&output),
        "model file-demo (llama.cpp b5140, variant cuda, package llama.cpp-cuda 2026.12.0)\n"
    );
    assert!(output.stderr.is_empty());

    let output = run_client(&server, &["list", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let listed: Value = serde_json::from_str(stdout_text(&output)).expect("parse models json");
    let models = listed["models"].as_array().expect("models array");
    assert_eq!(models.len(), 1);
    assert_eq!(models[0]["name"], "file-demo");
    assert_eq!(models[0]["engine"], "llama.cpp");
    assert_eq!(models[0]["engine_version"], "b5140");
    assert_eq!(models[0]["variant"], "cuda");
    assert_eq!(models[0]["package"], "llama.cpp-cuda");
    assert_eq!(models[0]["package_version"], "2026.12.0");

    let output = run_client(&server, &["show", "file-demo"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout_text(&output),
        format!(
            "name: file-demo\ninstalled: true\nengine: llama.cpp b5140\nvariant: cuda\npackage: llama.cpp-cuda 2026.12.0\nsource: {uri}\nfiles: 1\n"
        )
    );

    let output = run_client(&server, &["show", "file-demo", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let shown: Value = serde_json::from_str(stdout_text(&output)).expect("parse show json");
    assert_eq!(shown["name"], "file-demo");
    assert_eq!(shown["installed"].as_bool(), Some(true));
    assert_eq!(shown["definition"]["source"]["uri"], uri.as_str());
    assert_eq!(shown["definition"]["engine"]["name"], "llama.cpp");
    assert_eq!(shown["lock"]["model"], "file-demo");
    assert_eq!(shown["lock"]["engine"]["engine"], "llama.cpp");
    assert_eq!(shown["lock"]["engine"]["engine_version"], "b5140");
    assert_eq!(shown["lock"]["engine"]["variant"], "cuda");
    assert_eq!(shown["lock"]["engine"]["package"]["name"], "llama.cpp-cuda");
    assert_eq!(shown["lock"]["engine"]["package"]["version"], "2026.12.0");
    let model_sources = shown["lock"]["model_sources"]
        .as_array()
        .expect("model sources");
    assert_eq!(model_sources.len(), 1);
    let lock_files = model_sources[0]["files"].as_array().expect("locked files");
    assert_eq!(lock_files.len(), 1);
    assert_eq!(lock_files[0]["path"], "demo.gguf");
    assert_eq!(lock_files[0]["digest"], expected_file_digest.as_str());
    assert_eq!(lock_files[0]["size"].as_u64(), Some(demo_size as u64));

    let output = run_client(&server, &["show", "missing-model"]);
    assert_client_error(&output);
    let output = run_client(&server, &["show", "missing-model", "--json"]);
    assert_client_error(&output);

    let output = run_client(&server, &["pull", "file-demo"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_eq!(
        stdout_text(&output),
        format!(
            "fetching demo.gguf ({demo_size} bytes)\nreused demo.gguf ({demo_size} bytes, sha256:{DEMO_MODEL_SHA256})\n{}",
            pulled_line("file-demo")
        )
    );

    let output = run_client(&server, &["pull", "plain-demo", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let stdout = stdout_text(&output);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3);
    let events: Vec<Value> = lines
        .iter()
        .map(|line| serde_json::from_str(line).expect("parse ndjson event"))
        .collect();
    assert_eq!(events[0]["event"], "file_start");
    assert_eq!(events[0]["path"], "demo.gguf");
    assert_eq!(events[0]["size"].as_u64(), Some(demo_size as u64));
    assert_eq!(events[1]["event"], "file_done");
    assert_eq!(events[1]["reused"].as_bool(), Some(false));
    assert_eq!(events[1]["sha256"], DEMO_MODEL_SHA256);
    assert_eq!(events[2]["event"], "complete");
    assert_eq!(events[2]["model"], "plain-demo");
    assert_eq!(events[2]["engine"], "llama.cpp");
    assert_eq!(events[2]["engine_version"], "b5140");
    assert_eq!(events[2]["variant"], "cuda");
    assert_eq!(events[2]["package"], "llama.cpp-cuda");
    assert_eq!(events[2]["package_version"], "2026.12.0");
    assert!(!stdout.contains("fetching"));
    assert!(!stdout.contains("pulled"));

    let output = run_client(&server, &["rm", "plain-demo"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), "removed model plain-demo\n");
    assert!(output.stderr.is_empty());
    let output = run_client(&server, &["rm", "file-demo", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let removed: Value = serde_json::from_str(stdout_text(&output)).expect("parse removed json");
    assert_eq!(removed, serde_json::json!({"removed": "file-demo"}));
    let output = run_client(&server, &["list"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), "no models installed\n");
    let output = run_client(&server, &["list", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let listed: Value = serde_json::from_str(stdout_text(&output)).expect("parse models json");
    assert_eq!(listed["models"], serde_json::json!([]));
    let output = run_client(&server, &["rm", "file-demo"]);
    assert_client_error(&output);
}

#[test]
fn client_create_commands() {
    let registry = e2e_registry();
    let home = tempfile::tempdir().expect("create tempdir");
    let work = tempfile::tempdir().expect("create tempdir");
    let server = start_server(registry_serve_command(registry.path(), home.path()));
    let uri = file_uri(&registry.path().join("model-data/demo.gguf"));
    let demo_size = DEMO_MODEL_TEXT.len();

    let output = run_client(&server, &["engine", "install", "llama.cpp"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), ENGINE_INSTALLED_LINE);

    let created_model = file_model_toml("created-demo", &uri, Some(DEMO_MODEL_SHA256));
    write_file(work.path(), "created-demo.toml", &created_model);
    let created_path = work.path().join("created-demo.toml");
    let output = run_client(
        &server,
        &["create", "-f", created_path.to_str().expect("utf-8 path")],
    );
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_eq!(
        stdout_text(&output),
        format!(
            "fetching demo.gguf ({demo_size} bytes)\nstored demo.gguf ({demo_size} bytes, sha256:{DEMO_MODEL_SHA256})\n{}",
            pulled_line("created-demo")
        )
    );

    let output = run_client(&server, &["list"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout_text(&output),
        "model created-demo (llama.cpp b5140, variant cuda, package llama.cpp-cuda 2026.12.0)\n"
    );

    let json_model = file_model_toml("created-json-demo", &uri, Some(DEMO_MODEL_SHA256));
    write_file(work.path(), "created-json-demo.toml", &json_model);
    let json_path = work.path().join("created-json-demo.toml");
    let output = run_client(
        &server,
        &[
            "create",
            "-f",
            json_path.to_str().expect("utf-8 path"),
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let stdout = stdout_text(&output);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3);
    let events: Vec<Value> = lines
        .iter()
        .map(|line| serde_json::from_str(line).expect("parse create ndjson"))
        .collect();
    assert_eq!(events[0]["event"], "file_start");
    assert_eq!(events[1]["event"], "file_done");
    assert_eq!(events[1]["reused"].as_bool(), Some(true));
    assert_eq!(events[2]["event"], "complete");
    assert_eq!(events[2]["model"], "created-json-demo");
    assert!(!stdout.contains("fetching"));
    assert!(lines.iter().all(|line| line.contains("\"event\"")));

    let missing_path = work.path().join("missing-model.toml");
    let output = run_client(
        &server,
        &["create", "-f", missing_path.to_str().expect("utf-8 path")],
    );
    assert_client_error(&output);

    write_file(
        work.path(),
        "invalid-model.toml",
        "schema = 1\nname = \"Invalid Name\"\ntasks = [\"chat\"]\n",
    );
    let invalid_path = work.path().join("invalid-model.toml");
    let output = run_client(
        &server,
        &["create", "-f", invalid_path.to_str().expect("utf-8 path")],
    );
    assert_client_error(&output);

    let output = run_client(&server, &["rm", "created-demo", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let removed: Value = serde_json::from_str(stdout_text(&output)).expect("parse removed json");
    assert_eq!(removed, serde_json::json!({"removed": "created-demo"}));
    let output = run_client(&server, &["rm", "created-json-demo"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), "removed model created-json-demo\n");
    let output = run_client(&server, &["list"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), "no models installed\n");
}

#[test]
fn pull_stream_formats_progress_and_events() {
    let lines = [
        serde_json::json!({"event": "file_start", "path": "demo.bin", "size": 1000, "sha256": null}).to_string(),
        serde_json::json!({"event": "progress", "path": "demo.bin", "downloaded": 100, "total": 1000}).to_string(),
        serde_json::json!({"event": "progress", "path": "demo.bin", "downloaded": 150, "total": 1000}).to_string(),
        serde_json::json!({"event": "progress", "path": "demo.bin", "downloaded": 199, "total": 1000}).to_string(),
        serde_json::json!({"event": "progress", "path": "demo.bin", "downloaded": 200, "total": 1000}).to_string(),
        serde_json::json!({"event": "progress", "path": "demo.bin", "downloaded": 201, "total": 1000}).to_string(),
        serde_json::json!({"event": "progress", "path": "demo.bin", "downloaded": 1000, "total": 1000}).to_string(),
        serde_json::json!({"event": "file_done", "path": "demo.bin", "sha256": MOCK_SHA256, "size": 1000, "reused": false}).to_string(),
        serde_json::json!({"event": "file_start", "path": "other.bin", "size": null, "sha256": null}).to_string(),
        serde_json::json!({"event": "progress", "path": "other.bin", "downloaded": 0, "total": null}).to_string(),
        serde_json::json!({"event": "progress", "path": "other.bin", "downloaded": 1048575, "total": null}).to_string(),
        serde_json::json!({"event": "progress", "path": "other.bin", "downloaded": 1048576, "total": null}).to_string(),
        serde_json::json!({"event": "progress", "path": "other.bin", "downloaded": 1500000, "total": null}).to_string(),
        serde_json::json!({"event": "progress", "path": "other.bin", "downloaded": 2097152, "total": null}).to_string(),
        serde_json::json!({"event": "file_done", "path": "other.bin", "sha256": MOCK_SHA256, "size": 2097152, "reused": true}).to_string(),
        serde_json::json!({"event": "complete", "model": "mock-model", "engine": "llama.cpp", "engine_version": "b5140", "variant": "cuda", "package": "llama.cpp-cuda", "package_version": "2026.12.0"}).to_string(),
    ];
    let body = format!("{}\n", lines.join("\n"));
    let (url, handle) = mock_ndjson_server(body);
    let mut command = mc_command(&["pull", "mock-model"]);
    command.env("MC_SERVER", &url);
    command.env_remove("MC_HOME");
    command.env_remove("MC_REGISTRY");
    let output = command.output().expect("run mc");
    handle.join().expect("mock server thread");
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let expected = format!(
        "fetching demo.bin (1000 bytes)\nprogress demo.bin: 10% (100/1000)\nprogress demo.bin: 15% (150/1000)\nprogress demo.bin: 19% (199/1000)\nprogress demo.bin: 20% (200/1000)\nprogress demo.bin: 100% (1000/1000)\nstored demo.bin (1000 bytes, sha256:{MOCK_SHA256})\nfetching other.bin\nprogress other.bin: 0 bytes\nprogress other.bin: 1048576 bytes\nprogress other.bin: 2097152 bytes\nreused other.bin (2097152 bytes, sha256:{MOCK_SHA256})\n{}",
        pulled_line("mock-model")
    );
    assert_eq!(stdout_text(&output), expected);
}

#[test]
fn pull_stream_error_event_exits_one() {
    let lines = [
        serde_json::json!({"event": "file_start", "path": "broken.bin", "size": 10, "sha256": null}).to_string(),
        serde_json::json!({"event": "progress", "path": "broken.bin", "downloaded": 5, "total": 10}).to_string(),
        serde_json::json!({"event": "error", "message": "simulated stream failure"}).to_string(),
        serde_json::json!({"event": "complete", "model": "ignored-model", "engine": "llama.cpp", "engine_version": "b5140", "variant": "cuda", "package": "llama.cpp-cuda", "package_version": "2026.12.0"}).to_string(),
    ];
    let body = format!("{}\n", lines.join("\n"));
    let (url, handle) = mock_ndjson_server(body);
    let mut command = mc_command(&["pull", "broken-model"]);
    command.env("MC_SERVER", &url);
    command.env_remove("MC_HOME");
    command.env_remove("MC_REGISTRY");
    let output = command.output().expect("run mc");
    handle.join().expect("mock server thread");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout_text(&output),
        "fetching broken.bin (10 bytes)\nprogress broken.bin: 50% (5/10)\n"
    );
    assert_eq!(stderr_text(&output), "error: simulated stream failure\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_prompt_command() {
    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(body_json(serde_json::json!({
            "model": "demo-model",
            "messages": [{"role": "user", "content": "hello"}],
            "stream": false,
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "choices": [{"message": {"role": "assistant", "content": "hello back"}}],
        })))
        .mount(&mock_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(body_json(serde_json::json!({
            "model": "demo-model",
            "messages": [{"role": "user", "content": "empty"}],
            "stream": false,
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "choices": [{"message": {"role": "assistant", "content": null}}],
        })))
        .mount(&mock_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(body_json(serde_json::json!({
            "model": "missing-model",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": false,
        })))
        .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
            "error": "model `missing-model` not found",
        })))
        .mount(&mock_server)
        .await;

    let output = run_mock(&mock_server, &["run", "demo-model", "--prompt", "hello"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), "hello back\n");
    assert!(output.stderr.is_empty());

    let output = run_mock(&mock_server, &["run", "demo-model", "--prompt", "empty"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), "\n");
    assert!(output.stderr.is_empty());

    let output = run_mock(&mock_server, &["run", "missing-model", "--prompt", "hi"]);
    assert_client_error(&output);
    assert_eq!(
        stderr_text(&output),
        "error: model `missing-model` not found\n"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_repl_command() {
    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(body_json(serde_json::json!({
            "model": "demo-model",
            "messages": [{"role": "user", "content": "first line"}],
            "stream": true,
        })))
        .respond_with(sse_template(&[Some("Hel"), Some("lo"), None]))
        .mount(&mock_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(body_json(serde_json::json!({
            "model": "demo-model",
            "messages": [{"role": "user", "content": "second line"}],
            "stream": true,
        })))
        .respond_with(sse_template(&[Some("World")]))
        .mount(&mock_server)
        .await;

    let output = run_mock_with_stdin(
        &mock_server,
        &["run", "demo-model"],
        "\nfirst line\r\n\nsecond line\r\n",
        Duration::from_secs(10),
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), "Hello\nWorld\n");
    assert!(output.stderr.is_empty());
    let requests = mock_server
        .received_requests()
        .await
        .expect("recorded requests");
    assert_eq!(requests.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_repl_errors_on_non_2xx() {
    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
            "error": "mock chat failure",
        })))
        .mount(&mock_server)
        .await;

    let output = run_mock_with_stdin(
        &mock_server,
        &["run", "demo-model"],
        "hello\n",
        Duration::from_secs(10),
    );
    assert_client_error(&output);
    assert_eq!(stderr_text(&output), "error: mock chat failure\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_load_command() {
    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/models/demo-model/load"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "model": "demo-model",
            "pid": 1234,
            "port": 4567,
        })))
        .mount(&mock_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/models/missing-model/load"))
        .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
            "error": "mock load failure",
        })))
        .mount(&mock_server)
        .await;

    let output = run_mock(&mock_server, &["load", "demo-model"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout_text(&output),
        "loaded model demo-model (pid 1234, port 4567)\n"
    );
    assert!(output.stderr.is_empty());

    let output = run_mock(&mock_server, &["load", "demo-model", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let expected = serde_json::json!({"model": "demo-model", "pid": 1234, "port": 4567});
    let value: Value = serde_json::from_str(stdout_text(&output)).expect("parse load json");
    assert_eq!(value, expected);
    assert!(stdout_text(&output).starts_with("{\n  "));

    let output = run_mock(&mock_server, &["load", "missing-model"]);
    assert_client_error(&output);
    assert_eq!(stderr_text(&output), "error: mock load failure\n");

    let output = run_mock(&mock_server, &["load", "missing-model", "--json"]);
    assert_client_error(&output);
    assert_eq!(stderr_text(&output), "error: mock load failure\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_unload_command() {
    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/models/demo-model/unload"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "unloaded": "demo-model",
        })))
        .mount(&mock_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/models/missing-model/unload"))
        .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
            "error": "mock unload failure",
        })))
        .mount(&mock_server)
        .await;

    let output = run_mock(&mock_server, &["unload", "demo-model"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), "unloaded model demo-model\n");
    assert!(output.stderr.is_empty());

    let output = run_mock(&mock_server, &["unload", "demo-model", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_str(stdout_text(&output)).expect("parse unload json");
    assert_eq!(value, serde_json::json!({"unloaded": "demo-model"}));

    let output = run_mock(&mock_server, &["unload", "missing-model"]);
    assert_client_error(&output);
    assert_eq!(stderr_text(&output), "error: mock unload failure\n");

    let output = run_mock(&mock_server, &["unload", "missing-model", "--json"]);
    assert_client_error(&output);
    assert_eq!(stderr_text(&output), "error: mock unload failure\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_ps_command() {
    let mock_server = MockServer::start().await;
    let ps_body = serde_json::json!({
        "models": [
            {
                "name": "alpha",
                "pid": 101,
                "port": 2001,
                "engine": "llama.cpp",
                "engine_version": "b5140",
                "variant": "cuda",
                "package": "llama.cpp-cuda",
                "package_version": "2026.12.0",
            },
            {
                "name": "beta",
                "pid": 102,
                "port": 2002,
                "engine": "example-engine",
                "engine_version": "1.2.3",
                "variant": "cpu",
                "package": "example-engine-cpu",
                "package_version": "1.2.3",
            },
        ],
    });
    Mock::given(method("GET"))
        .and(path("/api/v1/ps"))
        .respond_with(ResponseTemplate::new(200).set_body_json(ps_body.clone()))
        .mount(&mock_server)
        .await;

    let output = run_mock(&mock_server, &["ps"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout_text(&output),
        "model alpha pid=101 port=2001 engine=llama.cpp b5140 variant=cuda package=llama.cpp-cuda 2026.12.0\nmodel beta pid=102 port=2002 engine=example-engine 1.2.3 variant=cpu package=example-engine-cpu 1.2.3\n"
    );
    assert!(output.stderr.is_empty());

    let output = run_mock(&mock_server, &["ps", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_str(stdout_text(&output)).expect("parse ps json");
    assert_eq!(value, ps_body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_ps_empty() {
    let mock_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/ps"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"models": []})))
        .mount(&mock_server)
        .await;

    let output = run_mock(&mock_server, &["ps"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), "no models loaded\n");
    assert!(output.stderr.is_empty());

    let output = run_mock(&mock_server, &["ps", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_str(stdout_text(&output)).expect("parse ps json");
    assert_eq!(value, serde_json::json!({"models": []}));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_ps_error() {
    let mock_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/ps"))
        .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
            "error": "mock ps failure",
        })))
        .mount(&mock_server)
        .await;

    let output = run_mock(&mock_server, &["ps"]);
    assert_client_error(&output);
    assert_eq!(stderr_text(&output), "error: mock ps failure\n");

    let output = run_mock(&mock_server, &["ps", "--json"]);
    assert_client_error(&output);
    assert_eq!(stderr_text(&output), "error: mock ps failure\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn engine_show_command() {
    let mock_server = MockServer::start().await;
    let engine_digest = format!("sha256:{DEMO_MODEL_SHA256}");
    let package = engine_package_json(
        "llama.cpp-cuda",
        "2026.12.0",
        Some("cuda"),
        &[("llama.cpp", "b5140"), ("llama.cpp", "b5200")],
        Some("llama-server"),
        &engine_digest,
    );
    let engine_body = serde_json::json!({
        "engine": {
            "schema": 1,
            "name": "llama.cpp",
            "description": "llama.cpp server (GGUF)",
            "tasks": ["chat", "embedding"],
            "protocol": "openai-http",
            "version_scheme": "llama-build",
            "prefer": ["cuda", "cpu"],
            "driver": {"name": "polystrata-go", "version": ">=0.4, <0.6"},
            "exec": {"command": ["llama-server"], "args": []},
            "params": {},
            "lifecycle": {},
            "resources": {},
        },
        "installed": [package],
    });
    Mock::given(method("GET"))
        .and(path("/api/v1/engines/llama.cpp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(engine_body.clone()))
        .mount(&mock_server)
        .await;

    let output = run_mock(&mock_server, &["engine", "show", "llama.cpp"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_eq!(
        stdout_text(&output),
        format!(
            "engine llama.cpp\nprotocol=openai-http version_scheme=llama-build tasks=chat,embedding\ndriver=polystrata-go version=>=0.4, <0.6\npackage llama.cpp-cuda 2026.12.0 variant=cuda provides=llama.cpp@b5140,llama.cpp@b5200 entrypoint=llama-server digest={engine_digest}\n"
        )
    );

    let output = run_mock(&mock_server, &["engine", "show", "llama.cpp", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_str(stdout_text(&output)).expect("parse engine show json");
    assert_eq!(value, engine_body);
    assert!(stdout_text(&output).starts_with("{\n  "));

    let plain_engine = serde_json::json!({
        "engine": {
            "schema": 1,
            "name": "plain-engine",
            "tasks": ["chat"],
            "protocol": "openai-http",
            "version_scheme": "semver",
            "prefer": [],
            "driver": {"name": "polystrata-go", "version": null},
            "exec": {"command": ["plain-engine"], "args": []},
            "params": {},
            "lifecycle": {},
            "resources": {},
        },
        "installed": [],
    });
    Mock::given(method("GET"))
        .and(path("/api/v1/engines/plain-engine"))
        .respond_with(ResponseTemplate::new(200).set_body_json(plain_engine))
        .mount(&mock_server)
        .await;
    let output = run_mock(&mock_server, &["engine", "show", "plain-engine"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout_text(&output),
        "engine plain-engine\nprotocol=openai-http version_scheme=semver tasks=chat\ndriver=polystrata-go version=-\nno engine packages installed\n"
    );

    let nodriver_engine = serde_json::json!({
        "engine": {
            "schema": 1,
            "name": "nodriver-engine",
            "tasks": ["embedding"],
            "protocol": "cli",
            "version_scheme": "semver",
            "prefer": [],
            "driver": null,
            "exec": {"command": ["nodriver"], "args": []},
            "params": {},
            "lifecycle": {},
            "resources": {},
        },
        "installed": [],
    });
    Mock::given(method("GET"))
        .and(path("/api/v1/engines/nodriver-engine"))
        .respond_with(ResponseTemplate::new(200).set_body_json(nodriver_engine))
        .mount(&mock_server)
        .await;
    let output = run_mock(&mock_server, &["engine", "show", "nodriver-engine"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout_text(&output),
        "engine nodriver-engine\nprotocol=cli version_scheme=semver tasks=embedding\nno engine packages installed\n"
    );

    Mock::given(method("GET"))
        .and(path("/api/v1/engines/missing-engine"))
        .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
            "error": "engine `missing-engine` not found",
        })))
        .mount(&mock_server)
        .await;
    let output = run_mock(&mock_server, &["engine", "show", "missing-engine"]);
    assert_client_error(&output);
    assert_eq!(
        stderr_text(&output),
        "error: engine `missing-engine` not found\n"
    );
    let output = run_mock(
        &mock_server,
        &["engine", "show", "missing-engine", "--json"],
    );
    assert_client_error(&output);
    assert_eq!(
        stderr_text(&output),
        "error: engine `missing-engine` not found\n"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn driver_list_and_show_commands() {
    let mock_server = MockServer::start().await;
    let driver_digest = format!("sha256:{MOCK_SHA256}");
    let polystrata = driver_package_json(
        "polystrata-go",
        "0.5.0",
        Some("openai-http"),
        &[("polystrata", ">=0.2.20-poly.14"), ("llama.cpp", ">=b4500")],
        Some("polystrata-go"),
        &driver_digest,
    );
    let bare = driver_package_json(
        "bare-driver",
        "1.2.3",
        None,
        &[("example-engine", ">=1.0")],
        None,
        &driver_digest,
    );
    let sparse = serde_json::json!({
        "kind": "driver",
        "name": "sparse-driver",
        "version": "3.0.0",
        "wraps": [{"engine": "example-engine", "version": ">=1.0"}],
        "digest": driver_digest.clone(),
    });
    let list_body = serde_json::json!({"drivers": [polystrata.clone(), bare, sparse]});
    Mock::given(method("GET"))
        .and(path("/api/v1/drivers"))
        .respond_with(ResponseTemplate::new(200).set_body_json(list_body.clone()))
        .mount(&mock_server)
        .await;

    let output = run_mock(&mock_server, &["driver", "list"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_eq!(
        stdout_text(&output),
        format!(
            "driver polystrata-go 0.5.0 protocol=openai-http wraps=polystrata@>=0.2.20-poly.14,llama.cpp@>=b4500 entrypoint=polystrata-go digest={driver_digest}\ndriver bare-driver 1.2.3 protocol=- wraps=example-engine@>=1.0 entrypoint=- digest={driver_digest}\ndriver sparse-driver 3.0.0 protocol=- wraps=example-engine@>=1.0 entrypoint=- digest={driver_digest}\n"
        )
    );
    let output = run_mock(&mock_server, &["driver", "list", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let value: Value = serde_json::from_str(stdout_text(&output)).expect("parse driver list json");
    assert_eq!(value, list_body);

    let detail_body = serde_json::json!({"driver": "polystrata-go", "installed": [polystrata]});
    Mock::given(method("GET"))
        .and(path("/api/v1/drivers/polystrata-go"))
        .respond_with(ResponseTemplate::new(200).set_body_json(detail_body.clone()))
        .mount(&mock_server)
        .await;
    let output = run_mock(&mock_server, &["driver", "show", "polystrata-go"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_eq!(
        stdout_text(&output),
        format!(
            "driver polystrata-go\ndriver polystrata-go 0.5.0 protocol=openai-http wraps=polystrata@>=0.2.20-poly.14,llama.cpp@>=b4500 entrypoint=polystrata-go digest={driver_digest}\n"
        )
    );
    let output = run_mock(&mock_server, &["driver", "show", "polystrata-go", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let value: Value = serde_json::from_str(stdout_text(&output)).expect("parse driver show json");
    assert_eq!(value, detail_body);

    let empty_body = serde_json::json!({"driver": "empty-driver", "installed": []});
    Mock::given(method("GET"))
        .and(path("/api/v1/drivers/empty-driver"))
        .respond_with(ResponseTemplate::new(200).set_body_json(empty_body))
        .mount(&mock_server)
        .await;
    let output = run_mock(&mock_server, &["driver", "show", "empty-driver"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout_text(&output),
        "driver empty-driver\nno driver packages installed\n"
    );

    Mock::given(method("GET"))
        .and(path("/api/v1/drivers/missing-driver"))
        .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
            "error": "mock driver failure",
        })))
        .mount(&mock_server)
        .await;
    let output = run_mock(&mock_server, &["driver", "show", "missing-driver"]);
    assert_client_error(&output);
    assert_eq!(stderr_text(&output), "error: mock driver failure\n");
    let output = run_mock(
        &mock_server,
        &["driver", "show", "missing-driver", "--json"],
    );
    assert_client_error(&output);
    assert_eq!(stderr_text(&output), "error: mock driver failure\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn driver_list_empty() {
    let mock_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/drivers"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"drivers": []})))
        .mount(&mock_server)
        .await;
    let output = run_mock(&mock_server, &["driver", "list"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), "no driver packages installed\n");
    assert!(output.stderr.is_empty());
    let output = run_mock(&mock_server, &["driver", "list", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let value: Value = serde_json::from_str(stdout_text(&output)).expect("parse driver list json");
    assert_eq!(value, serde_json::json!({"drivers": []}));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn driver_install_command() {
    let mock_server = MockServer::start().await;
    let driver_digest = format!("sha256:{MOCK_SHA256}");
    let installed_pkg = driver_package_json(
        "polystrata-go",
        "0.5.0",
        Some("openai-http"),
        &[("polystrata", ">=0.2.20-poly.14")],
        Some("polystrata-go"),
        &driver_digest,
    );
    let installed_body = serde_json::json!({
        "driver": "polystrata-go",
        "already_installed": false,
        "package": installed_pkg,
    });
    Mock::given(method("POST"))
        .and(path("/api/v1/drivers/polystrata-go/install"))
        .and(body_json(serde_json::json!({"version": ">=0.4, <0.6"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(installed_body.clone()))
        .mount(&mock_server)
        .await;
    let output = run_mock(
        &mock_server,
        &[
            "driver",
            "install",
            "polystrata-go",
            "--version",
            ">=0.4, <0.6",
        ],
    );
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_eq!(
        stdout_text(&output),
        "installed driver package polystrata-go 0.5.0 (protocol openai-http)\n"
    );
    let output = run_mock(
        &mock_server,
        &[
            "driver",
            "install",
            "polystrata-go",
            "--version",
            ">=0.4, <0.6",
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0));
    let value: Value =
        serde_json::from_str(stdout_text(&output)).expect("parse driver install json");
    assert_eq!(value, installed_body);

    let already_pkg = driver_package_json(
        "bare-driver",
        "1.2.3",
        None,
        &[("example-engine", ">=1.0")],
        None,
        &driver_digest,
    );
    let already_body = serde_json::json!({
        "driver": "bare-driver",
        "already_installed": true,
        "package": already_pkg,
    });
    Mock::given(method("POST"))
        .and(path("/api/v1/drivers/bare-driver/install"))
        .respond_with(ResponseTemplate::new(200).set_body_json(already_body))
        .mount(&mock_server)
        .await;
    let output = run_mock(&mock_server, &["driver", "install", "bare-driver"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout_text(&output),
        "driver package bare-driver 1.2.3 is already installed\n"
    );

    let plain_pkg = driver_package_json(
        "plain-driver",
        "2.0.0",
        None,
        &[("example-engine", ">=1.0")],
        Some("plain-driver"),
        &driver_digest,
    );
    let plain_body = serde_json::json!({
        "driver": "plain-driver",
        "already_installed": false,
        "package": plain_pkg,
    });
    Mock::given(method("POST"))
        .and(path("/api/v1/drivers/plain-driver/install"))
        .respond_with(ResponseTemplate::new(200).set_body_json(plain_body))
        .mount(&mock_server)
        .await;
    let output = run_mock(&mock_server, &["driver", "install", "plain-driver"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout_text(&output),
        "installed driver package plain-driver 2.0.0 (protocol -)\n"
    );

    Mock::given(method("POST"))
        .and(path("/api/v1/drivers/missing-driver/install"))
        .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
            "error": "driver `missing-driver` not found",
        })))
        .mount(&mock_server)
        .await;
    let output = run_mock(&mock_server, &["driver", "install", "missing-driver"]);
    assert_client_error(&output);
    assert_eq!(
        stderr_text(&output),
        "error: driver `missing-driver` not found\n"
    );
    let output = run_mock(
        &mock_server,
        &[
            "driver",
            "install",
            "missing-driver",
            "--version",
            ">=1.0",
            "--json",
        ],
    );
    assert_client_error(&output);
    assert_eq!(
        stderr_text(&output),
        "error: driver `missing-driver` not found\n"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn package_list_command() {
    let mock_server = MockServer::start().await;
    let driver_digest = format!("sha256:{MOCK_SHA256}");
    let engine_digest = format!("sha256:{DEMO_MODEL_SHA256}");
    let driver_pkg = driver_package_json(
        "polystrata-go",
        "0.5.0",
        Some("openai-http"),
        &[("polystrata", ">=0.2.20-poly.14")],
        Some("polystrata-go"),
        &driver_digest,
    );
    let engine_pkg = engine_package_json(
        "example-engine",
        "1.0.0",
        None,
        &[("example", "1.0.0"), ("example", "2.0.0")],
        None,
        &engine_digest,
    );
    let list_body = serde_json::json!({"packages": [driver_pkg, engine_pkg]});
    Mock::given(method("GET"))
        .and(path("/api/v1/packages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(list_body.clone()))
        .mount(&mock_server)
        .await;
    let output = run_mock(&mock_server, &["package", "list"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_eq!(
        stdout_text(&output),
        format!(
            "package driver polystrata-go 0.5.0 protocol=openai-http wraps=polystrata@>=0.2.20-poly.14 entrypoint=polystrata-go digest={driver_digest}\npackage engine example-engine 1.0.0 variant=- provides=example@1.0.0,example@2.0.0 entrypoint=- digest={engine_digest}\n"
        )
    );
    let output = run_mock(&mock_server, &["package", "list", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let value: Value = serde_json::from_str(stdout_text(&output)).expect("parse package list json");
    assert_eq!(value, list_body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn package_list_empty() {
    let mock_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/packages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"packages": []})))
        .mount(&mock_server)
        .await;
    let output = run_mock(&mock_server, &["package", "list"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), "no packages installed\n");
    assert!(output.stderr.is_empty());
    let output = run_mock(&mock_server, &["package", "list", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let value: Value = serde_json::from_str(stdout_text(&output)).expect("parse package list json");
    assert_eq!(value, serde_json::json!({"packages": []}));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn package_remove_command() {
    let mock_server = MockServer::start().await;
    let removed_body = serde_json::json!({"removed": "driver/polystrata-go/0.5.0"});
    Mock::given(method("DELETE"))
        .and(path("/api/v1/packages/driver/polystrata-go/0.5.0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(removed_body.clone()))
        .mount(&mock_server)
        .await;
    let output = run_mock(
        &mock_server,
        &["package", "remove", "driver", "polystrata-go", "0.5.0"],
    );
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_eq!(
        stdout_text(&output),
        "removed package driver polystrata-go 0.5.0\n"
    );
    let output = run_mock(
        &mock_server,
        &[
            "package",
            "remove",
            "driver",
            "polystrata-go",
            "0.5.0",
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0));
    let value: Value =
        serde_json::from_str(stdout_text(&output)).expect("parse package remove json");
    assert_eq!(value, removed_body);

    Mock::given(method("DELETE"))
        .and(path("/api/v1/packages/engine/llama.cpp-cuda/2026.12.0"))
        .respond_with(ResponseTemplate::new(409).set_body_json(serde_json::json!({
            "error": "package `engine/llama.cpp-cuda/2026.12.0` is required by model `demo`",
        })))
        .mount(&mock_server)
        .await;
    let output = run_mock(
        &mock_server,
        &["package", "remove", "engine", "llama.cpp-cuda", "2026.12.0"],
    );
    assert_client_error(&output);
    assert_eq!(
        stderr_text(&output),
        "error: package `engine/llama.cpp-cuda/2026.12.0` is required by model `demo`\n"
    );
    let output = run_mock(
        &mock_server,
        &[
            "package",
            "remove",
            "engine",
            "llama.cpp-cuda",
            "2026.12.0",
            "--json",
        ],
    );
    assert_client_error(&output);
    assert_eq!(
        stderr_text(&output),
        "error: package `engine/llama.cpp-cuda/2026.12.0` is required by model `demo`\n"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn load_and_ps_driver_branches() {
    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/models/demo-model/load"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "model": "demo-model",
            "pid": 1234,
            "port": 4567,
            "driver": {
                "name": "polystrata-go",
                "version": "0.5.0",
                "pid": 2345,
                "port": 5678,
            },
        })))
        .mount(&mock_server)
        .await;
    let output = run_mock(&mock_server, &["load", "demo-model"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_eq!(
        stdout_text(&output),
        "loaded model demo-model (pid 1234, port 4567) driver polystrata-go 0.5.0 (pid 2345, port 5678)\n"
    );

    Mock::given(method("GET"))
        .and(path("/api/v1/ps"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "models": [{
                "name": "demo-model",
                "pid": 101,
                "port": 2001,
                "engine": "llama.cpp",
                "engine_version": "b5140",
                "variant": "cuda",
                "package": "llama.cpp-cuda",
                "package_version": "2026.12.0",
                "driver": {
                    "name": "polystrata-go",
                    "version": "0.5.0",
                    "pid": 202,
                    "port": 2002,
                },
            }],
        })))
        .mount(&mock_server)
        .await;
    let output = run_mock(&mock_server, &["ps"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_eq!(
        stdout_text(&output),
        "model demo-model pid=101 port=2001 engine=llama.cpp b5140 variant=cuda package=llama.cpp-cuda 2026.12.0 driver=polystrata-go 0.5.0 driver_pid=202 driver_port=2002\n"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pull_dry_run_and_complete_driver_branches() {
    let mock_server = MockServer::start().await;
    let plan_body = serde_json::json!({
        "model": "driver-demo",
        "revision": null,
        "files": [{"path": "demo.gguf", "size": 27, "sha256": null}],
        "engine": {
            "engine": "llama.cpp",
            "engine_version": "b5140",
            "variant": "cuda",
            "package": "llama.cpp-cuda",
            "package_version": "2026.12.0",
            "installed": true,
            "driver": {"name": "polystrata-go", "version": "0.5.0", "installed": false},
        },
    });
    Mock::given(method("POST"))
        .and(path("/api/v1/models/pull"))
        .and(body_json(serde_json::json!({
            "name": "driver-demo",
            "definition": "catalog",
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(plan_body.clone()))
        .mount(&mock_server)
        .await;
    let output = run_mock(&mock_server, &["pull", "driver-demo", "--dry-run"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_eq!(
        stdout_text(&output),
        "model: driver-demo\nrevision: -\nengine: llama.cpp b5140 variant=cuda package=llama.cpp-cuda 2026.12.0 installed=yes\ndriver: polystrata-go 0.5.0 installed=no\nfile: demo.gguf size=27 sha256=-\n"
    );
    let output = run_mock(
        &mock_server,
        &["pull", "driver-demo", "--dry-run", "--json"],
    );
    assert_eq!(output.status.code(), Some(0));
    let value: Value = serde_json::from_str(stdout_text(&output)).expect("parse pull plan json");
    assert_eq!(value, plan_body);

    let ready_plan = serde_json::json!({
        "model": "driver-ready",
        "revision": null,
        "files": [],
        "engine": {
            "engine": "llama.cpp",
            "engine_version": "b5140",
            "variant": "cuda",
            "package": "llama.cpp-cuda",
            "package_version": "2026.12.0",
            "installed": true,
            "driver": {"name": "polystrata-go", "version": "0.5.0", "installed": true},
        },
    });
    Mock::given(method("POST"))
        .and(path("/api/v1/models/pull"))
        .and(body_json(serde_json::json!({
            "name": "driver-ready",
            "definition": "catalog",
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(ready_plan))
        .mount(&mock_server)
        .await;
    let output = run_mock(&mock_server, &["pull", "driver-ready", "--dry-run"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout_text(&output),
        "model: driver-ready\nrevision: -\nengine: llama.cpp b5140 variant=cuda package=llama.cpp-cuda 2026.12.0 installed=yes\ndriver: polystrata-go 0.5.0 installed=yes\n"
    );

    let complete_line = serde_json::json!({
        "event": "complete",
        "model": "driver-demo",
        "engine": "llama.cpp",
        "engine_version": "b5140",
        "variant": "cuda",
        "package": "llama.cpp-cuda",
        "package_version": "2026.12.0",
        "driver": {"name": "polystrata-go", "version": "0.5.0"},
    })
    .to_string();
    let (url, handle) = mock_ndjson_server(format!("{complete_line}\n"));
    let mut command = mc_command(&["pull", "driver-demo"]);
    command.env("MC_SERVER", &url);
    command.env_remove("MC_HOME");
    command.env_remove("MC_REGISTRY");
    let output = command.output().expect("run mc");
    handle.join().expect("mock server thread");
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_eq!(
        stdout_text(&output),
        "pulled driver-demo (llama.cpp b5140, variant cuda, package llama.cpp-cuda 2026.12.0, driver polystrata-go 0.5.0)\n"
    );
}

fn sample_job(id: &str, model: &str, task: &str, status: &str, progress: f64) -> Value {
    serde_json::json!({
        "id": id,
        "model": model,
        "task": task,
        "status": status,
        "progress": progress,
        "created_at": 100,
        "retention_secs": 86400,
        "files": [],
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jobs_list_show_and_cancel_commands() {
    let mock_server = MockServer::start().await;
    let mut completed = sample_job("job-1", "image-model", "image_generation", "completed", 1.0);
    completed["started_at"] = serde_json::json!(101);
    completed["finished_at"] = serde_json::json!(102);
    completed["files"] = serde_json::json!([{
        "index": 0,
        "filename": "image.png",
        "content_type": "image/png",
        "size": 21,
        "sha256": MOCK_SHA256,
        "url": "/v1/jobs/job-1/files/0",
    }]);
    let mut failed = sample_job("job-2", "video-model", "video_generation", "failed", 0.25);
    failed["created_at"] = serde_json::json!(200);
    failed["started_at"] = serde_json::json!(201);
    failed["error"] = serde_json::json!("upstream failed");
    let list_body = serde_json::json!({"jobs": [completed.clone(), failed.clone()]});

    Mock::given(method("GET"))
        .and(path("/v1/jobs"))
        .respond_with(ResponseTemplate::new(200).set_body_json(list_body.clone()))
        .mount(&mock_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/jobs/job-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(completed.clone()))
        .mount(&mock_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/jobs/job-2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(failed.clone()))
        .mount(&mock_server)
        .await;
    let mut cancelled = failed.clone();
    cancelled["status"] = serde_json::json!("cancelled");
    Mock::given(method("POST"))
        .and(path("/v1/jobs/job-2/cancel"))
        .respond_with(ResponseTemplate::new(200).set_body_json(cancelled.clone()))
        .mount(&mock_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/jobs/job-1/cancel"))
        .respond_with(ResponseTemplate::new(200).set_body_json(completed.clone()))
        .mount(&mock_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/jobs/missing"))
        .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
            "error": "job `missing` not found",
        })))
        .mount(&mock_server)
        .await;

    let output = run_mock(&mock_server, &["jobs", "list"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_eq!(
        stdout_text(&output),
        "job job-1 completed progress=100% model=image-model task=image_generation\njob job-2 failed progress=25% model=video-model task=video_generation\n"
    );

    let output = run_mock(&mock_server, &["jobs", "list", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let value: Value = serde_json::from_str(stdout_text(&output)).expect("parse jobs json");
    assert_eq!(value, list_body);

    let output = run_mock(&mock_server, &["jobs", "show", "job-1"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_eq!(
        stdout_text(&output),
        format!(
            "id: job-1\nmodel: image-model\ntask: image_generation\nstatus: completed\nprogress: 100%\ncreated_at: 100\nstarted_at: 101\nfinished_at: 102\nerror: -\nfiles: 1\nfile 0: image.png (image/png, 21 bytes, sha256:{MOCK_SHA256}) /v1/jobs/job-1/files/0\n"
        )
    );

    let output = run_mock(&mock_server, &["jobs", "show", "job-1", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let value: Value = serde_json::from_str(stdout_text(&output)).expect("parse job json");
    assert_eq!(value, completed);

    let output = run_mock(&mock_server, &["jobs", "show", "job-2"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout_text(&output),
        "id: job-2\nmodel: video-model\ntask: video_generation\nstatus: failed\nprogress: 25%\ncreated_at: 200\nstarted_at: 201\nfinished_at: -\nerror: upstream failed\nfiles: 0\n"
    );

    let output = run_mock(&mock_server, &["jobs", "cancel", "job-2"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_eq!(stdout_text(&output), "cancelled job job-2\n");

    let output = run_mock(&mock_server, &["jobs", "cancel", "job-2", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let value: Value = serde_json::from_str(stdout_text(&output)).expect("parse cancel json");
    assert_eq!(value, cancelled);

    let output = run_mock(&mock_server, &["jobs", "cancel", "job-1"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), "job job-1 is completed\n");

    let output = run_mock(&mock_server, &["jobs", "show", "missing"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stderr_text(&output), "error: job `missing` not found\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jobs_list_empty_and_follow_stream() {
    let mock_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/jobs"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"jobs": []})))
        .mount(&mock_server)
        .await;
    let output = run_mock(&mock_server, &["jobs", "list"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), "no jobs\n");

    let first = sample_job("job-1", "image-model", "image_generation", "running", 0.25);
    let second = sample_job("job-1", "image-model", "image_generation", "running", 0.6);
    let last = sample_job("job-1", "image-model", "image_generation", "completed", 1.0);
    let body = format!("data: {}\n\ndata: {}\n\ndata: {}\n\n", first, second, last);
    Mock::given(method("GET"))
        .and(path("/v1/jobs/job-1/events"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .mount(&mock_server)
        .await;

    let output = run_mock(&mock_server, &["jobs", "follow", "job-1"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_eq!(
        stdout_text(&output),
        "job job-1: running progress=25%\njob job-1: running progress=60%\njob job-1: completed progress=100%\n"
    );

    let output = run_mock(&mock_server, &["jobs", "follow", "job-1", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let lines: Vec<&str> = stdout_text(&output).lines().collect();
    assert_eq!(lines.len(), 3);
    let events: Vec<Value> = lines
        .iter()
        .map(|line| serde_json::from_str(line).expect("parse event json"))
        .collect();
    assert_eq!(events, vec![first, second, last]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prune_command_formats_removed_and_json() {
    let mock_server = MockServer::start().await;
    let removed = serde_json::json!({"removed": ["job-old", "job-older"]});
    Mock::given(method("POST"))
        .and(path("/api/v1/prune"))
        .and(body_json(serde_json::json!({})))
        .respond_with(ResponseTemplate::new(200).set_body_json(removed.clone()))
        .mount(&mock_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/prune"))
        .and(body_json(serde_json::json!({"older_than_secs": 60})))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"removed": []})))
        .mount(&mock_server)
        .await;

    let output = run_mock(&mock_server, &["prune"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_eq!(
        stdout_text(&output),
        "removed job job-old\nremoved job job-older\n"
    );

    let output = run_mock(&mock_server, &["prune", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let value: Value = serde_json::from_str(stdout_text(&output)).expect("parse prune json");
    assert_eq!(value, removed);

    let output = run_mock(&mock_server, &["prune", "--older-than", "60"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_text(&output), "nothing to prune\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn human_output_sanitizes_terminal_control_sequences() {
    let mock_server = MockServer::start().await;
    let sources = serde_json::json!({
        "sources": [{
            "id": "evil-source",
            "git": format!("https://example.com/repo{OSC52_ESC}"),
            "ref": "main\u{1b}[31m",
            "root": "root\u{7}",
            "commit": "abc\u{1b}]52;c;x\u{7}",
            "cached": true,
        }]
    });
    Mock::given(method("GET"))
        .and(path("/api/v1/sources"))
        .respond_with(ResponseTemplate::new(200).set_body_json(sources))
        .mount(&mock_server)
        .await;
    let output = run_mock(&mock_server, &["source", "list"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_no_terminal_control_bytes(&output);
    let stdout = stdout_text(&output);
    assert!(
        stdout.contains(
            "source evil-source: https://example.com/repo?]52;c;c2VjcmV0? ref=main?[31m root=root? cached=yes commit=abc?]52;c;x?"
        ),
        "stdout: {stdout}"
    );

    let job = serde_json::json!({
        "id": "job-evil",
        "model": format!("model{OSC52_ESC}"),
        "task": "image_generation",
        "status": "failed",
        "progress": 0.5,
        "created_at": 100,
        "started_at": 101,
        "finished_at": 102,
        "retention_secs": 86400,
        "error": format!("upstream{OSC52_ESC}failed\u{1b}[2J"),
        "files": [{
            "index": 0,
            "filename": format!("image{OSC52_ESC}.png"),
            "content_type": "image/png\u{1b}[0m",
            "size": 21,
            "sha256": MOCK_SHA256,
            "url": format!("/v1/jobs/job-evil/files/0{OSC52_ESC}"),
        }],
    });
    Mock::given(method("GET"))
        .and(path("/v1/jobs/job-evil"))
        .respond_with(ResponseTemplate::new(200).set_body_json(job))
        .mount(&mock_server)
        .await;
    let output = run_mock(&mock_server, &["jobs", "show", "job-evil"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_no_terminal_control_bytes(&output);
    let stdout = stdout_text(&output);
    assert!(
        stdout.contains("model: model?]52;c;c2VjcmV0?\n"),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains("error: upstream?]52;c;c2VjcmV0?failed?[2J\n"),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains(
            "file 0: image?]52;c;c2VjcmV0?.png (image/png?[0m, 21 bytes, sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef) /v1/jobs/job-evil/files/0?]52;c;c2VjcmV0?\n"
        ),
        "stdout: {stdout}"
    );

    let server_error = format!("job failed: {OSC52_ESC}");
    Mock::given(method("GET"))
        .and(path("/v1/jobs/missing-evil"))
        .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
            "error": server_error,
        })))
        .mount(&mock_server)
        .await;
    let output = run_mock(&mock_server, &["jobs", "show", "missing-evil"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_no_terminal_control_bytes(&output);
    assert_eq!(
        stderr_text(&output),
        "error: job failed: ?]52;c;c2VjcmV0?\n"
    );

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(body_json(serde_json::json!({
            "model": "demo-model",
            "messages": [{"role": "user", "content": "hello"}],
            "stream": false,
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "choices": [{"message": {
                "role": "assistant",
                "content": format!("hi{OSC52_ESC}there\nnext\tline"),
            }}],
        })))
        .mount(&mock_server)
        .await;
    let output = run_mock(&mock_server, &["run", "demo-model", "--prompt", "hello"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_no_terminal_control_bytes(&output);
    assert_eq!(
        stdout_text(&output),
        "hi?]52;c;c2VjcmV0?there\nnext\tline\n"
    );

    let first_delta = format!("str{OSC52_ESC}");
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(body_json(serde_json::json!({
            "model": "demo-model",
            "messages": [{"role": "user", "content": "stream line"}],
            "stream": true,
        })))
        .respond_with(sse_template(&[
            Some(first_delta.as_str()),
            Some(" there\t\nnext"),
        ]))
        .mount(&mock_server)
        .await;
    let output = run_mock_with_stdin(
        &mock_server,
        &["run", "demo-model"],
        "stream line\n",
        Duration::from_secs(10),
    );
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_no_terminal_control_bytes(&output);
    assert_eq!(stdout_text(&output), "str?]52;c;c2VjcmV0? there\t\nnext\n");
}

#[test]
fn pull_stream_sanitizes_control_sequences_in_human_output() {
    let evil_path = format!("file{OSC52_ESC}.bin");
    let lines = [
        serde_json::json!({"event": "file_start", "path": evil_path, "size": 10, "sha256": null}).to_string(),
        serde_json::json!({"event": "progress", "path": evil_path, "downloaded": 5, "total": 10}).to_string(),
        serde_json::json!({"event": "file_done", "path": evil_path, "sha256": format!("sha{OSC52_ESC}"), "size": 10, "reused": false}).to_string(),
        serde_json::json!({"event": "complete", "model": format!("model{OSC52_ESC}"), "engine": "llama.cpp", "engine_version": "b5140", "variant": "cuda", "package": "llama.cpp-cuda", "package_version": "2026.12.0"}).to_string(),
    ];
    let body = format!("{}\n", lines.join("\n"));
    let (url, handle) = mock_ndjson_server(body);
    let mut command = mc_command(&["pull", "evil-model"]);
    command.env("MC_SERVER", &url);
    command.env_remove("MC_HOME");
    command.env_remove("MC_REGISTRY");
    let output = command.output().expect("run mc");
    handle.join().expect("mock server thread");
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_no_terminal_control_bytes(&output);
    let stdout = stdout_text(&output);
    assert!(
        stdout.contains("fetching file?]52;c;c2VjcmV0?.bin (10 bytes)\n"),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains("progress file?]52;c;c2VjcmV0?.bin: 50% (5/10)\n"),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains("stored file?]52;c;c2VjcmV0?.bin (10 bytes, sha256:sha?]52;c;c2VjcmV0?)\n"),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains("pulled model?]52;c;c2VjcmV0? (llama.cpp b5140"),
        "stdout: {stdout}"
    );
}

#[test]
fn pull_stream_error_message_is_sanitized() {
    let lines = [
        serde_json::json!({"event": "error", "message": format!("upstream{OSC52_ESC}failed")})
            .to_string(),
    ];
    let body = format!("{}\n", lines.join("\n"));
    let (url, handle) = mock_ndjson_server(body);
    let mut command = mc_command(&["pull", "evil-model"]);
    command.env("MC_SERVER", &url);
    command.env_remove("MC_HOME");
    command.env_remove("MC_REGISTRY");
    let output = command.output().expect("run mc");
    handle.join().expect("mock server thread");
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_no_terminal_control_bytes(&output);
    assert_eq!(
        stderr_text(&output),
        "error: upstream?]52;c;c2VjcmV0?failed\n"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn json_output_escapes_control_sequences_without_sanitizing() {
    let mock_server = MockServer::start().await;
    let sources = serde_json::json!({
        "sources": [{
            "id": "evil-source",
            "git": format!("https://example.com/repo{OSC52_ESC}"),
            "ref": "main\u{1b}]52;c;x\u{7}",
            "root": "\u{1b}[2Jroot",
            "commit": "abc\u{1b}[31m\u{7}",
            "cached": true,
        }]
    });
    Mock::given(method("GET"))
        .and(path("/api/v1/sources"))
        .respond_with(ResponseTemplate::new(200).set_body_json(sources.clone()))
        .mount(&mock_server)
        .await;
    let output = run_mock(&mock_server, &["source", "list", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert!(!output.stdout.contains(&0x1b_u8));
    assert!(!output.stdout.contains(&0x07_u8));
    let raw = stdout_text(&output);
    assert!(raw.contains("\\u001b"), "raw: {raw}");
    let parsed: Value = serde_json::from_str(raw).expect("parse sources json");
    assert_eq!(parsed, sources);

    let job = serde_json::json!({
        "id": "job-evil",
        "model": format!("model{OSC52_ESC}"),
        "task": "image_generation",
        "status": "failed",
        "progress": 0.5,
        "created_at": 100,
        "retention_secs": 86400,
        "error": format!("upstream{OSC52_ESC}\u{1b}[2J"),
        "files": [{
            "index": 0,
            "filename": format!("image{OSC52_ESC}.png"),
            "content_type": "image/png\u{7}",
            "size": 21,
            "sha256": MOCK_SHA256,
            "url": format!("/v1/jobs/job-evil/files/0{OSC52_ESC}"),
        }],
    });
    Mock::given(method("GET"))
        .and(path("/v1/jobs/job-evil"))
        .respond_with(ResponseTemplate::new(200).set_body_json(job.clone()))
        .mount(&mock_server)
        .await;
    let output = run_mock(&mock_server, &["jobs", "show", "job-evil", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert!(!output.stdout.contains(&0x1b_u8));
    assert!(!output.stdout.contains(&0x07_u8));
    let raw = stdout_text(&output);
    assert!(raw.contains("\\u001b"), "raw: {raw}");
    let parsed: Value = serde_json::from_str(raw).expect("parse job json");
    assert_eq!(parsed, job);
}
