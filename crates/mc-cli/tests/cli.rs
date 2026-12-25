use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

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

const MODEL: &str = r#"schema = 1
name = "qwen-demo-q4"
description = "Qwen demo instruction model"
tasks = ["chat"]
aliases = ["qwen"]

[engine]
name = "llama.cpp"
version = ">=b4500, <b6000"

[source]
kind = "huggingface"
repo = "example/qwen-demo"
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

fn run_with_timeout(args: &[&str], timeout: Duration) -> Output {
    let mut child = mc_command(args)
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
fn version_flag_reports_mc_and_version() {
    let output = run_mc(&["--version"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).expect("utf-8 stdout");
    assert_eq!(stdout.trim(), "mc 0.1.0");
}

#[test]
fn serve_rejects_non_loopback_host_before_binding() {
    let output = run_with_timeout(
        &["serve", "--host", "0.0.0.0", "--port", "0"],
        Duration::from_secs(5),
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).expect("utf-8 stderr");
    assert!(stderr.contains("non-loopback"));
    assert!(!stderr.contains("panicked"));
}

#[test]
fn serve_reports_bind_failure() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port().to_string();
    let output = run_with_timeout(
        &["serve", "--host", "127.0.0.1", "--port", port.as_str()],
        Duration::from_secs(5),
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).expect("utf-8 stderr");
    assert!(stderr.contains("failed to bind"));
    assert!(!stderr.contains("panicked"));
}
