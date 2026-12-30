use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const ENGINE_TOML: &str = "schema = 1\nname = \"llama.cpp\"\ndescription = \"API test engine\"\ntasks = [\"chat\"]\nprotocol = \"openai-http\"\nversion_scheme = \"llama-build\"\n\n[exec]\ncommand = [\"bin/llama-server\"]\n";
const BAD_ENGINE_TOML: &str = "schema = 1\nname = \"bad.engine\"\ndescription = \"Bad engine\"\ntasks = [\"chat\"]\nprotocol = \"openai-http\"\n\n[exec]\ncommand = [\"bin/server\"]\n";
const WRAPPED_ENGINE_TOML: &str = "schema = 1\nname = \"wrapped\"\ndescription = \"Wrapped engine\"\ntasks = [\"chat\"]\nprotocol = \"openai-http\"\nversion_scheme = \"llama-build\"\n\n[driver]\nname = \"http-driver\"\nversion = \">=0.1.0\"\n\n[exec]\ncommand = [\"bin/wrapped\"]\n";
const LLAMA_PACKAGE_TOML: &str = "schema = 1\nkind = \"engine\"\nname = \"llama-cpp-cpu\"\nversion = \"0.1.0\"\nvariant = \"cpu\"\nentrypoint = \"bin/llama-server\"\nprovides = [{ engine = \"llama.cpp\", version = \"b5140\" }]\n\n[source]\nkind = \"local\"\npath = \"artifacts/llama-cpp-cpu-0.1.0.tar.gz\"\n";
const BAD_PACKAGE_TOML: &str = "schema = 1\nkind = \"engine\"\nname = \"bad-pkg\"\nversion = \"0.1.0\"\nvariant = \"cpu\"\nentrypoint = \"bin/llama-server\"\nprovides = [{ engine = \"bad.engine\", version = \"0.1.0\" }]\n\n[source]\nkind = \"local\"\npath = \"artifacts/bad.tar.gz\"\n";
const WRAPPED_PACKAGE_TOML: &str = "schema = 1\nkind = \"engine\"\nname = \"wrapped-pkg\"\nversion = \"0.1.0\"\nvariant = \"cpu\"\nentrypoint = \"bin/llama-server\"\nprovides = [{ engine = \"wrapped\", version = \"b100\" }]\n\n[source]\nkind = \"local\"\npath = \"artifacts/wrapped.tar.gz\"\n";
const DRIVER_PACKAGE_TOML: &str = "schema = 1\nkind = \"driver\"\nname = \"http-driver\"\nversion = \"0.2.0\"\nentrypoint = \"bin/driver\"\nprotocol = \"openai-http\"\nwraps = [{ engine = \"wrapped\", version = \">=b0\" }]\nargs = [\"--port\", \"{port}\"]\n\n[lifecycle]\nready_path = \"/health\"\nready_timeout_secs = 5\nshutdown_grace_secs = 2\n\n[template]\nfile = \"driver.toml.j2\"\ntarget = \"driver.toml\"\n\n[source]\nkind = \"local\"\npath = \"artifacts/http-driver-0.2.0.tar.gz\"\n";

fn write_file(path: &Path, content: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn build_tar_gz(path: &Path, entries: &[(&str, &[u8], u32)]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let file = fs::File::create(path).unwrap();
    let encoder = GzEncoder::new(file, Compression::default());
    let mut builder = tar::Builder::new(encoder);
    for (entry, data, mode) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(*mode);
        header.set_cksum();
        builder.append_data(&mut header, *entry, *data).unwrap();
    }
    let encoder = builder.into_inner().unwrap();
    encoder.finish().unwrap();
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "ModelCruise Tests")
        .env("GIT_AUTHOR_EMAIL", "tests@example.com")
        .env("GIT_COMMITTER_NAME", "ModelCruise Tests")
        .env("GIT_COMMITTER_EMAIL", "tests@example.com")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_repo(path: &Path) {
    fs::create_dir_all(path).unwrap();
    git(path, &["init", "-q"]);
}

fn commit_all(repo: &Path, message: &str) -> String {
    git(repo, &["add", "."]);
    git(
        repo,
        &["-c", "commit.gpgsign=false", "commit", "-q", "-m", message],
    );
    git(repo, &["rev-parse", "HEAD"])
}

struct Fixture {
    registry: PathBuf,
    model_toml: String,
    weights_uri: String,
    weights_bytes: Vec<u8>,
    weights_size: u64,
}

fn setup_registry(temp: &TempDir) -> Fixture {
    let base = temp.path();
    let registry = base.join("registry");
    fs::create_dir_all(&registry).unwrap();
    write_file(
        &registry.join("registry.toml"),
        b"schema = 1\nname = \"fixtures\"\ndescription = \"Test registry\"\n",
    );
    write_file(
        &registry.join("engines/llama.cpp/engine.toml"),
        ENGINE_TOML.as_bytes(),
    );
    write_file(
        &registry.join("engines/bad.engine/engine.toml"),
        BAD_ENGINE_TOML.as_bytes(),
    );
    write_file(
        &registry.join("engines/wrapped/engine.toml"),
        WRAPPED_ENGINE_TOML.as_bytes(),
    );
    write_file(
        &registry.join("packages/engine/llama-cpp-cpu/0.1.0.toml"),
        LLAMA_PACKAGE_TOML.as_bytes(),
    );
    write_file(
        &registry.join("packages/engine/bad-pkg/0.1.0.toml"),
        BAD_PACKAGE_TOML.as_bytes(),
    );
    write_file(
        &registry.join("packages/engine/wrapped-pkg/0.1.0.toml"),
        WRAPPED_PACKAGE_TOML.as_bytes(),
    );
    write_file(
        &registry.join("packages/driver/http-driver/0.2.0.toml"),
        DRIVER_PACKAGE_TOML.as_bytes(),
    );
    write_file(
        &registry.join("packages/driver/http-driver/driver.toml.j2"),
        b"port = {{ port }}\n",
    );
    let engine_script: &[u8] = b"#!/bin/sh\necho api-engine\n";
    let readme: &[u8] = b"api";
    build_tar_gz(
        &registry.join("artifacts/llama-cpp-cpu-0.1.0.tar.gz"),
        &[
            ("bin/llama-server", engine_script, 0o755),
            ("share/readme.txt", readme, 0o644),
        ],
    );
    write_file(&registry.join("artifacts/bad.tar.gz"), b"not an archive");
    build_tar_gz(
        &registry.join("artifacts/wrapped.tar.gz"),
        &[("bin/llama-server", engine_script, 0o755)],
    );
    let driver_script: &[u8] = b"#!/bin/sh\necho api-driver\n";
    build_tar_gz(
        &registry.join("artifacts/http-driver-0.2.0.tar.gz"),
        &[("bin/driver", driver_script, 0o755)],
    );

    let weights_bytes = b"api-model-weights-payload".to_vec();
    let weights_size = weights_bytes.len() as u64;
    let weights_path = base.join("api-model.gguf");
    write_file(&weights_path, &weights_bytes);
    let weights_uri = format!("file://{}", weights_path.to_string_lossy());
    let model_toml = format!(
        "schema = 1\nname = \"api-model\"\ndescription = \"API test model\"\ntasks = [\"chat\"]\n\n[engine]\nname = \"llama.cpp\"\nversion = \">=b3000, <b99999\"\n\n[source]\nuri = \"{weights_uri}\"\n"
    );
    write_file(
        &registry.join("models/api-model/model.toml"),
        model_toml.as_bytes(),
    );
    Fixture {
        registry,
        model_toml,
        weights_uri,
        weights_bytes,
        weights_size,
    }
}

struct ResponseData {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl ResponseData {
    fn content_type(&self) -> Option<&str> {
        self.headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("parse json body")
    }

    fn text(&self) -> String {
        String::from_utf8(self.body.clone()).expect("utf8 body")
    }

    fn assert_error(&self, status: StatusCode) -> String {
        assert_eq!(self.status, status);
        assert_eq!(self.content_type(), Some("application/json"));
        let body = self.json();
        let object = body.as_object().expect("error object");
        assert_eq!(object.len(), 1);
        object["error"].as_str().expect("error message").to_string()
    }
}

struct TestApp {
    router: axum::Router,
    home: PathBuf,
    _temp: TempDir,
}

fn open_app(temp: TempDir, registry: Option<PathBuf>) -> TestApp {
    let home = temp.path().join("home");
    let service = modelcruise_app::Service::open(modelcruise_app::ServiceOptions {
        home: Some(home.clone()),
        local_registry: registry,
        ..Default::default()
    })
    .expect("open service");
    let router = modelcruise_api::router(Arc::new(service));
    TestApp {
        router,
        home,
        _temp: temp,
    }
}

impl TestApp {
    async fn send_request(&self, request: Request<Body>) -> ResponseData {
        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .expect("run router");
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read body");
        ResponseData {
            status,
            headers,
            body: bytes.to_vec(),
        }
    }

    async fn send_with_headers(
        &self,
        method: Method,
        uri: &str,
        headers: &[(&str, &str)],
        body: Body,
    ) -> ResponseData {
        let mut builder = Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let request = builder.body(body).expect("build request");
        self.send_request(request).await
    }

    async fn send(
        &self,
        method: Method,
        uri: &str,
        content_type: Option<&str>,
        body: Body,
    ) -> ResponseData {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, "127.0.0.1:11434");
        if let Some(value) = content_type {
            builder = builder.header(header::CONTENT_TYPE, value);
        }
        let request = builder.body(body).expect("build request");
        self.send_request(request).await
    }

    async fn get(&self, uri: &str) -> ResponseData {
        self.send(Method::GET, uri, None, Body::empty()).await
    }

    async fn delete(&self, uri: &str) -> ResponseData {
        self.send(Method::DELETE, uri, None, Body::empty()).await
    }

    async fn post(&self, uri: &str, body: Body) -> ResponseData {
        self.send(Method::POST, uri, Some("application/json"), body)
            .await
    }

    async fn post_json(&self, uri: &str, body: Value) -> ResponseData {
        let bytes = serde_json::to_vec(&body).expect("encode json");
        self.send(
            Method::POST,
            uri,
            Some("application/json"),
            Body::from(bytes),
        )
        .await
    }

    async fn post_text(&self, uri: &str, text: String) -> ResponseData {
        self.send(Method::POST, uri, Some("text/plain"), Body::from(text))
            .await
    }
}

fn parse_ndjson(text: &str) -> Vec<Value> {
    text.lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).expect("parse ndjson line"))
        .collect()
}

fn is_lower_hex_64(value: &str) -> bool {
    value.len() == 64
        && value
            .chars()
            .all(|character| matches!(character, '0'..='9' | 'a'..='f'))
}

#[tokio::test]
async fn healthz_returns_ok_json() {
    let temp = tempfile::tempdir().unwrap();
    let app = open_app(temp, None);
    let response = app.get("/healthz").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.content_type(), Some("application/json"));
    assert_eq!(response.json(), json!({"status": "ok"}));
}

#[tokio::test]
async fn status_returns_service_metadata() {
    let temp = tempfile::tempdir().unwrap();
    let app = open_app(temp, None);
    let response = app.get("/api/v1/status").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.content_type(), Some("application/json"));
    assert_eq!(
        response.json(),
        json!({
            "service": "modelcruise",
            "version": env!("CARGO_PKG_VERSION"),
            "api_version": 1,
        })
    );
}

#[tokio::test]
async fn unknown_paths_return_not_found() {
    let temp = tempfile::tempdir().unwrap();
    let app = open_app(temp, None);
    app.get("/unknown")
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.get("/api/v1/unknown")
        .await
        .assert_error(StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn sources_crud_with_local_git_repo() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("git-source");
    init_repo(&repo);
    write_file(
        &repo.join("registry.toml"),
        b"schema = 1\nname = \"community\"\ndescription = \"Community registry\"\n",
    );
    let commit1 = commit_all(&repo, "initial");
    let repo_str = repo.to_string_lossy().into_owned();
    let missing_repo = temp
        .path()
        .join("missing-repo")
        .to_string_lossy()
        .into_owned();
    let app = open_app(temp, None);

    let response = app.get("/api/v1/sources").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"sources": []}));

    let expected = json!({
        "id": "community",
        "git": repo_str,
        "ref": null,
        "root": null,
        "cached": true,
        "commit": commit1,
    });
    let response = app
        .post_json(
            "/api/v1/sources",
            json!({"id": "community", "git": repo_str, "ref": null, "root": null}),
        )
        .await;
    assert_eq!(response.status, StatusCode::CREATED);
    assert_eq!(response.json(), json!({"source": expected}));
    assert_eq!(expected.as_object().unwrap().len(), 6);

    let response = app.get("/api/v1/sources").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"sources": [expected]}));

    let duplicate = app
        .post_json(
            "/api/v1/sources",
            json!({"id": "community", "git": repo_str}),
        )
        .await;
    let message = duplicate.assert_error(StatusCode::CONFLICT);
    assert!(message.contains("community"));

    app.post_json(
        "/api/v1/sources",
        json!({"id": "x", "git": repo_str, "extra": 1}),
    )
    .await
    .assert_error(StatusCode::BAD_REQUEST);
    app.post_json("/api/v1/sources", json!({"id": "BadId", "git": repo_str}))
        .await
        .assert_error(StatusCode::BAD_REQUEST);
    app.post_json(
        "/api/v1/sources",
        json!({"id": "broken", "git": missing_repo}),
    )
    .await
    .assert_error(StatusCode::BAD_GATEWAY);

    write_file(&repo.join("extra.txt"), b"extra");
    let commit2 = commit_all(&repo, "second");
    assert_ne!(commit1, commit2);
    let response = app
        .post("/api/v1/sources/community/update", Body::empty())
        .await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.json();
    assert_eq!(body["source"]["commit"], commit2);
    assert_eq!(body["source"]["cached"], Value::Bool(true));
    assert_eq!(body["source"]["id"], "community");
    assert_eq!(body.as_object().unwrap().len(), 1);

    app.post("/api/v1/sources/unknown/update", Body::empty())
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.post("/api/v1/sources/Bad/update", Body::empty())
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.delete("/api/v1/sources/..%2Fescape")
        .await
        .assert_error(StatusCode::NOT_FOUND);

    let response = app.delete("/api/v1/sources/community").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"removed": "community"}));
    let response = app.get("/api/v1/sources").await;
    assert_eq!(response.json(), json!({"sources": []}));
    app.delete("/api/v1/sources/community")
        .await
        .assert_error(StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn engine_routes_install_list_detail_and_errors() {
    let temp = tempfile::tempdir().unwrap();
    let fixture = setup_registry(&temp);
    let app = open_app(temp, Some(fixture.registry));

    let response = app.get("/api/v1/engines").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"engines": []}));

    let response = app.get("/api/v1/engines/llama.cpp").await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.json();
    assert_eq!(body.as_object().unwrap().len(), 2);
    let engine = &body["engine"];
    assert_eq!(engine["schema"], 1);
    assert_eq!(engine["name"], "llama.cpp");
    assert_eq!(engine["description"], "API test engine");
    assert_eq!(engine["tasks"], json!(["chat"]));
    assert_eq!(engine["protocol"], "openai-http");
    assert_eq!(engine["version_scheme"], "llama-build");
    assert_eq!(engine["exec"]["command"], json!(["bin/llama-server"]));
    assert_eq!(body["installed"], json!([]));

    let response = app
        .post("/api/v1/engines/llama.cpp/install", Body::empty())
        .await;
    assert_eq!(response.status, StatusCode::OK);
    let install = response.json();
    assert_eq!(install["engine"], "llama.cpp");
    assert_eq!(install["engine_version"], "b5140");
    assert_eq!(install["already_installed"], Value::Bool(false));
    let package = install["package"].clone();
    let package_object = package.as_object().unwrap();
    assert_eq!(package_object.len(), 12);
    for key in [
        "kind",
        "name",
        "version",
        "variant",
        "provides",
        "protocol",
        "wraps",
        "entrypoint",
        "args",
        "lifecycle",
        "template_target",
        "digest",
    ] {
        assert!(package_object.contains_key(key), "missing field {key}");
    }
    assert_eq!(package["kind"], "engine");
    assert_eq!(package["name"], "llama-cpp-cpu");
    assert_eq!(package["version"], "0.1.0");
    assert_eq!(package["variant"], "cpu");
    assert_eq!(
        package["provides"],
        json!([{"engine": "llama.cpp", "version": "b5140"}])
    );
    assert_eq!(package["entrypoint"], "bin/llama-server");
    assert_eq!(package["protocol"], Value::Null);
    assert_eq!(package["wraps"], json!([]));
    assert_eq!(package["args"], json!([]));
    assert_eq!(
        package["lifecycle"],
        json!({
            "ready_path": null,
            "ready_timeout_secs": null,
            "shutdown_grace_secs": null,
        })
    );
    assert_eq!(package["template_target"], Value::Null);
    let digest = package["digest"].as_str().unwrap().to_string();
    assert!(digest.starts_with("sha256:"));
    assert_eq!(digest.len(), 71);
    let entrypoint = app
        .home
        .join("packages/engine/llama-cpp-cpu/0.1.0/files/bin/llama-server");
    assert!(entrypoint.is_file());

    let response = app
        .post_json("/api/v1/engines/llama.cpp/install", json!({}))
        .await;
    assert_eq!(response.status, StatusCode::OK);
    let second = response.json();
    assert_eq!(second["already_installed"], Value::Bool(true));
    assert_eq!(second["package"], package);

    let response = app.get("/api/v1/engines").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"engines": [package]}));

    let response = app.get("/api/v1/engines/llama.cpp").await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.json();
    assert_eq!(body["engine"]["name"], "llama.cpp");
    assert_eq!(body["installed"], json!([package]));

    app.get("/api/v1/engines/unknown")
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.get("/api/v1/engines/Bad")
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.get("/api/v1/engines/..%2Fescape")
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.post("/api/v1/engines/unknown/install", Body::empty())
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.post("/api/v1/engines/..%2Fescape/install", Body::empty())
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.post_json(
        "/api/v1/engines/llama.cpp/install",
        json!({"variant": "gpu"}),
    )
    .await
    .assert_error(StatusCode::CONFLICT);
    app.post_json(
        "/api/v1/engines/llama.cpp/install",
        json!({"version": ">=b99999"}),
    )
    .await
    .assert_error(StatusCode::CONFLICT);
    app.post_json("/api/v1/engines/llama.cpp/install", json!({"extra": 1}))
        .await
        .assert_error(StatusCode::BAD_REQUEST);
    app.post("/api/v1/engines/llama.cpp/install", Body::from("{"))
        .await
        .assert_error(StatusCode::BAD_REQUEST);
    let response = app
        .post("/api/v1/engines/wrapped/install", Body::empty())
        .await;
    assert_eq!(response.status, StatusCode::OK);
    let wrapped = response.json();
    assert_eq!(wrapped["engine"], "wrapped");
    assert_eq!(wrapped["engine_version"], "b100");
    assert_eq!(wrapped["already_installed"], Value::Bool(false));
    assert_eq!(wrapped["package"]["name"], "wrapped-pkg");
    assert_eq!(wrapped["package"]["kind"], "engine");
    let response = app
        .post("/api/v1/engines/bad.engine/install", Body::empty())
        .await;
    let message = response.assert_error(StatusCode::BAD_REQUEST);
    assert!(message.contains("archive"), "unexpected error: {message}");
}

#[tokio::test]
async fn driver_routes_list_detail_install_and_errors() {
    let temp = tempfile::tempdir().unwrap();
    let fixture = setup_registry(&temp);
    let app = open_app(temp, Some(fixture.registry));

    let response = app.get("/api/v1/drivers").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"drivers": []}));
    let response = app.get("/api/v1/drivers/http-driver").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(
        response.json(),
        json!({"driver": "http-driver", "installed": []})
    );
    app.get("/api/v1/drivers/unknown-driver")
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.get("/api/v1/drivers/Bad")
        .await
        .assert_error(StatusCode::NOT_FOUND);

    let response = app
        .post("/api/v1/drivers/http-driver/install", Body::empty())
        .await;
    assert_eq!(response.status, StatusCode::OK);
    let install = response.json();
    assert_eq!(install["driver"], "http-driver");
    assert_eq!(install["already_installed"], Value::Bool(false));
    let package = install["package"].clone();
    let package_object = package.as_object().expect("package object");
    assert_eq!(package_object.len(), 12);
    for key in [
        "kind",
        "name",
        "version",
        "variant",
        "provides",
        "protocol",
        "wraps",
        "entrypoint",
        "args",
        "lifecycle",
        "template_target",
        "digest",
    ] {
        assert!(package_object.contains_key(key), "missing field {key}");
    }
    assert_eq!(package["kind"], "driver");
    assert_eq!(package["name"], "http-driver");
    assert_eq!(package["version"], "0.2.0");
    assert!(package["variant"].is_null());
    assert_eq!(package["provides"], json!([]));
    assert_eq!(package["protocol"], "openai-http");
    assert_eq!(
        package["wraps"],
        json!([{"engine": "wrapped", "version": ">=b0"}])
    );
    assert_eq!(package["entrypoint"], "bin/driver");
    assert_eq!(package["args"], json!(["--port", "{port}"]));
    assert_eq!(
        package["lifecycle"],
        json!({
            "ready_path": "/health",
            "ready_timeout_secs": 5,
            "shutdown_grace_secs": 2,
        })
    );
    assert_eq!(package["template_target"], "driver.toml");
    let digest = package["digest"].as_str().unwrap().to_string();
    assert!(digest.starts_with("sha256:"));
    assert_eq!(digest.len(), 71);
    assert!(
        app.home
            .join("packages/driver/http-driver/0.2.0/files/bin/driver")
            .is_file()
    );
    let template = app.home.join("packages/driver/http-driver/0.2.0/template");
    assert_eq!(
        fs::read(&template).unwrap().as_slice(),
        b"port = {{ port }}\n".as_slice()
    );

    let response = app
        .post_json(
            "/api/v1/drivers/http-driver/install",
            json!({"version": ">=0.1.0"}),
        )
        .await;
    assert_eq!(response.status, StatusCode::OK);
    let second = response.json();
    assert_eq!(second["already_installed"], Value::Bool(true));
    assert_eq!(second["package"], package);

    let response = app.get("/api/v1/drivers").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"drivers": [package]}));
    let response = app.get("/api/v1/drivers/http-driver").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(
        response.json(),
        json!({"driver": "http-driver", "installed": [package]})
    );
    let response = app.get("/api/v1/engines").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"engines": []}));

    app.post("/api/v1/drivers/unknown-driver/install", Body::empty())
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.post("/api/v1/drivers/Bad/install", Body::empty())
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.post("/api/v1/drivers/..%2Fescape/install", Body::empty())
        .await
        .assert_error(StatusCode::NOT_FOUND);
    let invalid = app
        .post_json(
            "/api/v1/drivers/http-driver/install",
            json!({"version": "not-a-requirement"}),
        )
        .await;
    let message = invalid.assert_error(StatusCode::CONFLICT);
    assert!(message.contains("invalid version requirement"));
    let empty = app
        .post_json(
            "/api/v1/drivers/http-driver/install",
            json!({"version": ""}),
        )
        .await;
    let message = empty.assert_error(StatusCode::CONFLICT);
    assert!(message.contains("invalid version requirement"));
    app.post_json(
        "/api/v1/drivers/http-driver/install",
        json!({"version": ">=9.0.0"}),
    )
    .await
    .assert_error(StatusCode::CONFLICT);
    app.post_json("/api/v1/drivers/http-driver/install", json!({"extra": 1}))
        .await
        .assert_error(StatusCode::BAD_REQUEST);
    app.post("/api/v1/drivers/http-driver/install", Body::from("{"))
        .await
        .assert_error(StatusCode::BAD_REQUEST);
    app.post_json("/api/v1/drivers/http-driver/install", json!({"version": 1}))
        .await
        .assert_error(StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn package_routes_list_remove_and_conflicts() {
    let temp = tempfile::tempdir().unwrap();
    let fixture = setup_registry(&temp);
    let app = open_app(temp, Some(fixture.registry));

    let response = app.get("/api/v1/packages").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"packages": []}));

    let install = app
        .post("/api/v1/engines/llama.cpp/install", Body::empty())
        .await;
    assert_eq!(install.status, StatusCode::OK);
    let engine_package = install.json()["package"].clone();
    let install = app
        .post("/api/v1/drivers/http-driver/install", Body::empty())
        .await;
    assert_eq!(install.status, StatusCode::OK);
    let driver_package = install.json()["package"].clone();

    let response = app.get("/api/v1/packages").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(
        response.json(),
        json!({"packages": [driver_package, engine_package]})
    );

    app.delete("/api/v1/packages/other/x/0.1.0")
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.delete("/api/v1/packages/engine/Bad/0.1.0")
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.delete("/api/v1/packages/engine/llama-cpp-cpu/nope")
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.delete("/api/v1/packages/..%2Fescape/llama-cpp-cpu/0.1.0")
        .await
        .assert_error(StatusCode::NOT_FOUND);

    let response = app
        .post_json(
            "/api/v1/models/pull",
            json!({"name": "api-model", "definition": "catalog"}),
        )
        .await;
    assert_eq!(response.status, StatusCode::OK);
    let referenced = app
        .delete("/api/v1/packages/engine/llama-cpp-cpu/0.1.0")
        .await;
    let message = referenced.assert_error(StatusCode::CONFLICT);
    assert!(message.contains("required by model"));
    assert!(message.contains("api-model"));

    let response = app
        .delete("/api/v1/packages/driver/http-driver/0.2.0")
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(
        response.json(),
        json!({"removed": "driver/http-driver/0.2.0"})
    );
    let response = app.get("/api/v1/packages").await;
    assert_eq!(response.json(), json!({"packages": [engine_package]}));
    app.delete("/api/v1/packages/driver/http-driver/0.2.0")
        .await
        .assert_error(StatusCode::NOT_FOUND);

    let response = app.delete("/api/v1/models/api-model").await;
    assert_eq!(response.status, StatusCode::OK);
    let response = app
        .delete("/api/v1/packages/engine/llama-cpp-cpu/0.1.0")
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(
        response.json(),
        json!({"removed": "engine/llama-cpp-cpu/0.1.0"})
    );
    let response = app.get("/api/v1/packages").await;
    assert_eq!(response.json(), json!({"packages": []}));
    app.delete("/api/v1/packages/engine/llama-cpp-cpu/0.1.0")
        .await
        .assert_error(StatusCode::NOT_FOUND);
}
#[tokio::test]
async fn model_routes_create_show_list_and_delete() {
    let temp = tempfile::tempdir().unwrap();
    let fixture = setup_registry(&temp);
    let app = open_app(temp, Some(fixture.registry.clone()));
    let stored_toml = format!(
        "schema = 1\nname = \"stored-model\"\ndescription = \"Stored model\"\ntasks = [\"chat\"]\n\n[engine]\nname = \"llama.cpp\"\n\n[source]\nuri = \"{}\"\n",
        fixture.weights_uri
    );
    let response = app.post_text("/api/v1/models", stored_toml.clone()).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"name": "stored-model"}));
    let model_dir = app.home.join("models").join("stored-model");
    assert_eq!(
        fs::read(model_dir.join("model.toml")).unwrap().as_slice(),
        stored_toml.as_bytes()
    );

    let response = app.get("/api/v1/models").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"models": []}));

    let response = app.get("/api/v1/models/stored-model").await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.json();
    assert_eq!(body.as_object().unwrap().len(), 4);
    assert_eq!(body["name"], "stored-model");
    assert_eq!(body["installed"], Value::Bool(false));
    assert!(body["lock"].is_null());
    assert_eq!(body["definition"]["name"], "stored-model");
    assert_eq!(body["definition"]["description"], "Stored model");
    assert_eq!(body["definition"]["engine"]["name"], "llama.cpp");
    assert_eq!(body["definition"]["source"]["uri"], fixture.weights_uri);

    write_file(&model_dir.join("model.lock.json"), b"{}");
    let updated_toml = stored_toml.replace("Stored model", "Stored again");
    let response = app.post_text("/api/v1/models", updated_toml.clone()).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"name": "stored-model"}));
    assert!(!model_dir.join("model.lock.json").exists());
    assert_eq!(
        fs::read(model_dir.join("model.toml")).unwrap().as_slice(),
        updated_toml.as_bytes()
    );

    app.post_text("/api/v1/models", "not valid toml at all".to_string())
        .await
        .assert_error(StatusCode::BAD_REQUEST);
    let bad_source = "schema = 1\nname = \"bad-model\"\ndescription = \"Bad\"\ntasks = [\"chat\"]\n\n[engine]\nname = \"llama.cpp\"\n\n[source]\nuri = \"ftp://example/model\"\n".to_string();
    app.post_text("/api/v1/models", bad_source)
        .await
        .assert_error(StatusCode::BAD_REQUEST);
    assert!(!app.home.join("models").join("bad-model").exists());
    app.send(
        Method::POST,
        "/api/v1/models",
        Some("text/plain"),
        Body::from(vec![0xff, 0xfe]),
    )
    .await
    .assert_error(StatusCode::BAD_REQUEST);

    let response = app.get("/api/v1/models/api-model").await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.json();
    assert_eq!(body["name"], "api-model");
    assert_eq!(body["installed"], Value::Bool(false));
    assert!(body["lock"].is_null());
    assert_eq!(body["definition"]["name"], "api-model");
    assert_eq!(body["definition"]["engine"]["name"], "llama.cpp");
    assert_eq!(body["definition"]["engine"]["version"], ">=b3000, <b99999");
    assert_eq!(body["definition"]["source"]["uri"], fixture.weights_uri);

    app.get("/api/v1/models/unknown-model")
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.get("/api/v1/models/Bad")
        .await
        .assert_error(StatusCode::NOT_FOUND);
    let long_name = "a".repeat(101);
    let long_uri = format!("/api/v1/models/{long_name}");
    app.get(&long_uri).await.assert_error(StatusCode::NOT_FOUND);
    app.delete("/api/v1/models/api-model")
        .await
        .assert_error(StatusCode::NOT_FOUND);

    let sentinel = app.home.join("sentinel.txt");
    write_file(&sentinel, b"keep");
    app.delete("/api/v1/models/..%2Fsentinel.txt")
        .await
        .assert_error(StatusCode::NOT_FOUND);
    assert_eq!(fs::read(&sentinel).unwrap().as_slice(), b"keep".as_slice());

    let response = app.delete("/api/v1/models/stored-model").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"removed": "stored-model"}));
    assert!(!model_dir.exists());
    app.get("/api/v1/models/stored-model")
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.delete("/api/v1/models/stored-model")
        .await
        .assert_error(StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn pull_dry_run_streams_ndjson_and_updates_catalog() {
    let temp = tempfile::tempdir().unwrap();
    let fixture = setup_registry(&temp);
    let app = open_app(temp, Some(fixture.registry.clone()));

    let response = app
        .post_json(
            "/api/v1/models/pull?dry_run=true",
            json!({"name": "api-model"}),
        )
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.content_type(), Some("application/json"));
    assert_eq!(
        response.json(),
        json!({
            "model": "api-model",
            "revision": null,
            "files": [{
                "path": "api-model.gguf",
                "size": fixture.weights_size,
                "sha256": null,
            }],
            "engine": {
                "engine": "llama.cpp",
                "engine_version": "b5140",
                "variant": "cpu",
                "package": "llama-cpp-cpu",
                "package_version": "0.1.0",
                "installed": false,
            },
        })
    );
    assert!(!app.home.join("models").join("api-model").exists());
    assert!(!app.home.join("blobs").join("sha256").exists());

    let response = app
        .post_json(
            "/api/v1/models/pull",
            json!({"name": "api-model", "definition": "catalog"}),
        )
        .await;
    let message = response.assert_error(StatusCode::CONFLICT);
    assert!(message.contains("mc engine install llama.cpp"));
    assert!(!app.home.join("models").join("api-model").exists());

    let response = app
        .post("/api/v1/engines/llama.cpp/install", Body::empty())
        .await;
    assert_eq!(response.status, StatusCode::OK);
    let install = response.json();
    let package_digest = install["package"]["digest"].as_str().unwrap().to_string();

    let response = app
        .post_json(
            "/api/v1/models/pull?dry_run=true",
            json!({"name": "api-model"}),
        )
        .await;
    assert_eq!(response.status, StatusCode::OK);
    let plan = response.json();
    assert_eq!(plan["engine"]["installed"], Value::Bool(true));
    assert!(!app.home.join("models").join("api-model").exists());
    assert!(!app.home.join("blobs").join("sha256").exists());

    let response = app
        .post_json(
            "/api/v1/models/pull?dry_run=false",
            json!({"name": "api-model", "definition": "catalog"}),
        )
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.content_type(), Some("application/x-ndjson"));
    let lines = parse_ndjson(&response.text());
    assert_eq!(lines.len(), 3);
    assert_eq!(
        lines[0],
        json!({
            "event": "file_start",
            "path": "api-model.gguf",
            "size": fixture.weights_size,
            "sha256": null,
        })
    );
    assert_eq!(lines[1]["event"], "file_done");
    assert_eq!(lines[1]["path"], "api-model.gguf");
    assert_eq!(lines[1]["size"], fixture.weights_size);
    assert_eq!(lines[1]["reused"], Value::Bool(false));
    let file_sha = lines[1]["sha256"].as_str().unwrap().to_string();
    assert!(is_lower_hex_64(&file_sha));
    assert_eq!(
        lines[2],
        json!({
            "event": "complete",
            "model": "api-model",
            "engine": "llama.cpp",
            "engine_version": "b5140",
            "variant": "cpu",
            "package": "llama-cpp-cpu",
            "package_version": "0.1.0",
        })
    );

    let model_dir = app.home.join("models").join("api-model");
    assert_eq!(
        fs::read(model_dir.join("model.toml")).unwrap().as_slice(),
        fixture.model_toml.as_bytes()
    );
    let lock: Value =
        serde_json::from_slice(&fs::read(model_dir.join("model.lock.json")).unwrap()).unwrap();
    let definition_digest = lock["definition"]["digest"].as_str().unwrap().to_string();
    assert!(definition_digest.starts_with("sha256:"));
    assert_eq!(definition_digest.len(), 71);
    let definition_hex = definition_digest
        .strip_prefix("sha256:")
        .expect("digest prefix");
    assert!(is_lower_hex_64(definition_hex));
    let expected_lock = json!({
        "schema": 1,
        "model": "api-model",
        "definition": {
            "source": "local",
            "commit": null,
            "digest": definition_digest,
        },
        "model_sources": [{
            "source": {
                "uri": fixture.weights_uri,
                "revision": null,
                "include": [],
                "exclude": [],
                "sha256": null,
            },
            "revision": null,
            "files": [{
                "path": "api-model.gguf",
                "digest": format!("sha256:{file_sha}"),
                "size": fixture.weights_size,
            }],
        }],
        "engine": {
            "engine": "llama.cpp",
            "engine_version": "b5140",
            "variant": "cpu",
            "package": {
                "name": "llama-cpp-cpu",
                "version": "0.1.0",
                "digest": package_digest,
            },
            "driver": null,
        },
    });
    assert_eq!(lock, expected_lock);
    let blob = app.home.join("blobs").join("sha256").join(&file_sha);
    assert_eq!(fs::read(&blob).unwrap(), fixture.weights_bytes);

    let response = app.get("/api/v1/models").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(
        response.json(),
        json!({
            "models": [{
                "name": "api-model",
                "engine": "llama.cpp",
                "engine_version": "b5140",
                "variant": "cpu",
                "package": "llama-cpp-cpu",
                "package_version": "0.1.0",
            }],
        })
    );
    let response = app.get("/api/v1/models/api-model").await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.json();
    assert_eq!(body["name"], "api-model");
    assert_eq!(body["installed"], Value::Bool(true));
    assert_eq!(body["lock"], expected_lock);
    assert_eq!(body["definition"]["name"], "api-model");
    assert_eq!(body["definition"]["source"]["uri"], fixture.weights_uri);

    app.post_json(
        "/api/v1/models/pull",
        json!({"name": "api-model", "extra": 1}),
    )
    .await
    .assert_error(StatusCode::BAD_REQUEST);
    app.post("/api/v1/models/pull", Body::from("not-json"))
        .await
        .assert_error(StatusCode::BAD_REQUEST);
    app.post_json(
        "/api/v1/models/pull",
        json!({"name": "api-model", "definition": "bogus"}),
    )
    .await
    .assert_error(StatusCode::BAD_REQUEST);
    app.post_json("/api/v1/models/pull", json!({}))
        .await
        .assert_error(StatusCode::BAD_REQUEST);
    app.post_json("/api/v1/models/pull", json!({"name": "Bad"}))
        .await
        .assert_error(StatusCode::BAD_REQUEST);
    app.post_json("/api/v1/models/pull", json!({"name": "missing-model"}))
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.post_json(
        "/api/v1/models/pull",
        json!({"name": "missing-stored", "definition": "stored"}),
    )
    .await
    .assert_error(StatusCode::NOT_FOUND);
    let response = app
        .post_json(
            "/api/v1/models/pull",
            json!({"name": "api-model", "definition": "stored"}),
        )
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.content_type(), Some("application/x-ndjson"));
    let stored_lines = parse_ndjson(&response.text());
    assert_eq!(stored_lines.len(), 3);
    assert_eq!(stored_lines[0]["event"], "file_start");
    assert_eq!(stored_lines[1]["event"], "file_done");
    assert_eq!(stored_lines[2]["event"], "complete");
    assert_eq!(stored_lines[2]["model"], "api-model");
    app.post_json(
        "/api/v1/models/pull?dry_run=maybe",
        json!({"name": "api-model"}),
    )
    .await
    .assert_error(StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn create_then_pull_stored_model_and_list_show_delete() {
    let temp = tempfile::tempdir().unwrap();
    let fixture = setup_registry(&temp);
    let app = open_app(temp, Some(fixture.registry.clone()));
    let response = app
        .post("/api/v1/engines/llama.cpp/install", Body::empty())
        .await;
    assert_eq!(response.status, StatusCode::OK);

    let stored_toml = format!(
        "schema = 1\nname = \"stored-model\"\ndescription = \"Stored model\"\ntasks = [\"chat\"]\n\n[engine]\nname = \"llama.cpp\"\n\n[source]\nuri = \"{}\"\n",
        fixture.weights_uri
    );
    let response = app.post_text("/api/v1/models", stored_toml.clone()).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"name": "stored-model"}));
    let response = app.get("/api/v1/models/stored-model").await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.json();
    assert_eq!(body["installed"], Value::Bool(false));
    assert!(body["lock"].is_null());

    let response = app
        .post_json(
            "/api/v1/models/pull",
            json!({"name": "stored-model", "definition": "stored"}),
        )
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.content_type(), Some("application/x-ndjson"));
    let lines = parse_ndjson(&response.text());
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["event"], "file_start");
    assert_eq!(lines[1]["event"], "file_done");
    assert_eq!(lines[2]["event"], "complete");
    assert_eq!(lines[2]["model"], "stored-model");

    let model_dir = app.home.join("models").join("stored-model");
    assert_eq!(
        fs::read(model_dir.join("model.toml")).unwrap().as_slice(),
        stored_toml.as_bytes()
    );
    let lock: Value =
        serde_json::from_slice(&fs::read(model_dir.join("model.lock.json")).unwrap()).unwrap();
    assert_eq!(lock["model"], "stored-model");
    assert_eq!(lock["definition"]["source"], "local");
    assert!(lock["definition"]["commit"].is_null());

    let response = app.get("/api/v1/models").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(
        response.json(),
        json!({
            "models": [{
                "name": "stored-model",
                "engine": "llama.cpp",
                "engine_version": "b5140",
                "variant": "cpu",
                "package": "llama-cpp-cpu",
                "package_version": "0.1.0",
            }],
        })
    );
    let response = app.get("/v1/models").await;
    assert_eq!(response.status, StatusCode::OK);
    let openai_list = response.json();
    assert_eq!(openai_list["object"], "list");
    let data = openai_list["data"].as_array().unwrap();
    assert_eq!(data.len(), 1);
    assert_eq!(data[0]["id"], "stored-model");
    assert_eq!(data[0]["object"], "model");
    assert_eq!(data[0]["owned_by"], "modelcruise");
    assert!(data[0]["created"].as_u64().unwrap() > 0);
    let response = app.get("/v1/models/stored-model").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), data[0]);
    app.get("/v1/models/missing-model")
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.get("/v1/models/Bad")
        .await
        .assert_error(StatusCode::NOT_FOUND);

    let response = app.get("/api/v1/models/stored-model").await;
    assert_eq!(response.status, StatusCode::OK);
    let detail = response.json();
    assert_eq!(detail["installed"], Value::Bool(true));
    assert_eq!(detail["lock"], lock);

    let response = app.delete("/api/v1/models/stored-model").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"removed": "stored-model"}));
    assert!(!model_dir.exists());
    app.get("/api/v1/models/stored-model")
        .await
        .assert_error(StatusCode::NOT_FOUND);
    let response = app.get("/api/v1/models").await;
    assert_eq!(response.json(), json!({"models": []}));
    let response = app.get("/v1/models").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"object": "list", "data": []}));
}

const GUARD_HOST: &str = "127.0.0.1:11434";

#[tokio::test]
async fn host_guard_rejects_untrusted_hosts_everywhere() {
    let temp = tempfile::tempdir().unwrap();
    let app = open_app(temp, None);

    let response = app
        .send_with_headers(Method::GET, "/healthz", &[], Body::empty())
        .await;
    assert_eq!(
        response.assert_error(StatusCode::FORBIDDEN),
        "forbidden host"
    );

    for uri in ["/healthz", "/api/v1/status", "/v1/models", "/unknown"] {
        let response = app
            .send_with_headers(Method::GET, uri, &[("host", "evil.example")], Body::empty())
            .await;
        assert_eq!(
            response.assert_error(StatusCode::FORBIDDEN),
            "forbidden host"
        );
    }

    for host in [
        "",
        "192.168.1.10",
        "localhost.",
        "user@localhost",
        "127.0.0.1:abc",
        "[::1]junk",
    ] {
        let response = app
            .send_with_headers(
                Method::GET,
                "/api/v1/status",
                &[("host", host)],
                Body::empty(),
            )
            .await;
        assert_eq!(
            response.assert_error(StatusCode::FORBIDDEN),
            "forbidden host"
        );
    }

    for host in [
        "127.0.0.1:11434",
        "[::1]:11434",
        "localhost",
        "LOCALHOST:80",
    ] {
        let response = app
            .send_with_headers(
                Method::GET,
                "/api/v1/status",
                &[("host", host)],
                Body::empty(),
            )
            .await;
        assert_eq!(response.status, StatusCode::OK);
    }

    let response = app
        .send_with_headers(
            Method::GET,
            "/v1/models",
            &[("host", "localhost")],
            Body::empty(),
        )
        .await;
    assert_eq!(response.status, StatusCode::OK);

    let response = app
        .send_with_headers(
            Method::POST,
            "/v1/chat/completions",
            &[
                ("host", "evil.example"),
                ("content-type", "application/json"),
            ],
            Body::from("not json"),
        )
        .await;
    assert_eq!(
        response.assert_error(StatusCode::FORBIDDEN),
        "forbidden host"
    );
}

#[tokio::test]
async fn origin_and_sec_fetch_site_guard() {
    let temp = tempfile::tempdir().unwrap();
    let app = open_app(temp, None);

    for origin in [
        "http://evil.example",
        "null",
        "https://127.0.0.1:11434",
        "http://127.0.0.1:11434/path",
        "http://user@127.0.0.1:11434",
        "http://127.0.0.1:11434?query",
        "http://127.0.0.1:11434#fragment",
    ] {
        let response = app
            .send_with_headers(
                Method::GET,
                "/v1/models",
                &[("host", GUARD_HOST), ("origin", origin)],
                Body::empty(),
            )
            .await;
        assert_eq!(
            response.assert_error(StatusCode::FORBIDDEN),
            "forbidden origin"
        );
    }

    for origin in [
        "http://127.0.0.1:11434",
        "http://[::1]:11434",
        "http://localhost",
    ] {
        let response = app
            .send_with_headers(
                Method::GET,
                "/healthz",
                &[("host", GUARD_HOST), ("origin", origin)],
                Body::empty(),
            )
            .await;
        assert_eq!(response.status, StatusCode::OK);
    }

    let response = app
        .send_with_headers(
            Method::GET,
            "/api/v1/status",
            &[("host", GUARD_HOST), ("sec-fetch-site", "cross-site")],
            Body::empty(),
        )
        .await;
    assert_eq!(
        response.assert_error(StatusCode::FORBIDDEN),
        "forbidden origin"
    );

    let response = app
        .send_with_headers(
            Method::GET,
            "/healthz",
            &[("host", GUARD_HOST), ("sec-fetch-site", "Cross-Site")],
            Body::empty(),
        )
        .await;
    assert_eq!(
        response.assert_error(StatusCode::FORBIDDEN),
        "forbidden origin"
    );

    let response = app
        .send_with_headers(
            Method::GET,
            "/api/v1/status",
            &[("host", GUARD_HOST), ("sec-fetch-site", "same-origin")],
            Body::empty(),
        )
        .await;
    assert_eq!(response.status, StatusCode::OK);

    let response = app.get("/api/v1/status").await;
    assert_eq!(response.status, StatusCode::OK);
}

fn write_artifact_job(home: &Path, id: &str, filename: &str, content_type: &str) {
    let created_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("unix clock")
        .as_secs();
    let content = b"artifact-bytes".to_vec();
    let job = json!({
        "id": id,
        "model": "image-model",
        "task": "image_generation",
        "status": "completed",
        "progress": 1.0,
        "created_at": created_at,
        "retention_secs": 3600,
        "files": [{
            "index": 0,
            "filename": filename,
            "content_type": content_type,
            "size": content.len(),
            "sha256": "0".repeat(64),
            "url": format!("/v1/jobs/{id}/files/0"),
        }],
    });
    let directory = home.join("jobs").join(id);
    write_file(
        &directory.join("job.json"),
        &serde_json::to_vec(&job).expect("serialize job"),
    );
    write_file(&directory.join("files/0"), &content);
}

fn assert_artifact_headers(response: &ResponseData, content_type: &str, disposition: &str) {
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.content_type(), Some(content_type));
    assert_eq!(
        response
            .headers
            .get(header::CONTENT_DISPOSITION)
            .and_then(|value| value.to_str().ok()),
        Some(disposition)
    );
    assert_eq!(
        response
            .headers
            .get("x-content-type-options")
            .and_then(|value| value.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        response
            .headers
            .get("content-security-policy")
            .and_then(|value| value.to_str().ok()),
        Some("default-src 'none'; sandbox")
    );
}

#[tokio::test]
async fn job_artifacts_are_served_with_safe_headers() {
    let temp = tempfile::tempdir().unwrap();
    let app = open_app(temp, None);

    write_artifact_job(&app.home, "artifact-html", "x.html", "text/html");
    let response = app.get("/v1/jobs/artifact-html/files/0").await;
    assert_artifact_headers(
        &response,
        "application/octet-stream",
        "attachment; filename=\"x.html\"",
    );
    assert_eq!(response.body, b"artifact-bytes".to_vec());

    write_artifact_job(&app.home, "artifact-svg", "x.svg", "image/svg+xml");
    let response = app.get("/v1/jobs/artifact-svg/files/0").await;
    assert_artifact_headers(
        &response,
        "application/octet-stream",
        "attachment; filename=\"x.svg\"",
    );

    write_artifact_job(&app.home, "artifact-png", "x.png", "image/png");
    let response = app.get("/v1/jobs/artifact-png/files/0").await;
    assert_artifact_headers(&response, "image/png", "inline; filename=\"x.png\"");

    write_artifact_job(
        &app.home,
        "artifact-jpeg",
        "photo.jpeg",
        "IMAGE/JPEG; charset=binary",
    );
    let response = app.get("/v1/jobs/artifact-jpeg/files/0").await;
    assert_artifact_headers(&response, "image/jpeg", "inline; filename=\"photo.jpeg\"");
}

#[tokio::test]
async fn internal_errors_return_generic_json_body() {
    let temp = tempfile::tempdir().unwrap();
    let app = open_app(temp, None);
    write_file(&app.home.join("jobs/corrupt-job/job.json"), b"not json");
    let response = app.get("/v1/jobs/corrupt-job").await;
    let message = response.assert_error(StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(message, "internal server error");
    assert!(!message.contains('/'));
    assert!(!message.contains(app.home.to_string_lossy().as_ref()));
}
