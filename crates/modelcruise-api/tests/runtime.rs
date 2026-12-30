use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const ENGINE_STUB_SOURCE: &str = r#"use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

struct StubState {
    counter: AtomicU64,
    polls: Mutex<HashMap<String, usize>>,
    prompts: Mutex<Vec<String>>,
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut host = String::from("127.0.0.1");
    let mut port: u16 = 0;
    let mut alias = String::new();
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--host" => {
                if let Some(value) = args.get(index + 1) {
                    host = value.clone();
                }
                index += 2;
            }
            "--port" => {
                if let Some(value) = args.get(index + 1) {
                    if let Ok(parsed) = value.parse::<u16>() {
                        port = parsed;
                    }
                }
                index += 2;
            }
            "--alias" => {
                if let Some(value) = args.get(index + 1) {
                    alias = value.clone();
                }
                index += 2;
            }
            _ => {
                index += 1;
            }
        }
    }
    let listener = match TcpListener::bind((host.as_str(), port)) {
        Ok(listener) => listener,
        Err(_) => return,
    };
    let alias = Arc::new(alias);
    let state = Arc::new(StubState {
        counter: AtomicU64::new(0),
        polls: Mutex::new(HashMap::new()),
        prompts: Mutex::new(Vec::new()),
    });
    for stream in listener.incoming() {
        if let Ok(stream) = stream {
            let alias = Arc::clone(&alias);
            let state = Arc::clone(&state);
            thread::spawn(move || {
                let _ = handle(stream, &alias, &state);
            });
        }
    }
}

fn handle(mut stream: TcpStream, alias: &str, state: &StubState) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let (method, path, body) = match read_request(&mut stream) {
        Ok(request) => request,
        Err(_) => return Ok(()),
    };
    if method == "POST" && path == "/prompt" {
        let text = String::from_utf8_lossy(&body);
        if alias.contains("fail") {
            write_response(&mut stream, 500, "application/json", b"{\"error\":\"prompt failed\"}")?;
            return Ok(());
        }
        if !text.contains("\"prompt\"") {
            write_response(&mut stream, 400, "application/json", b"{\"error\":\"missing workflow\"}")?;
            return Ok(());
        }
        let number = state.counter.fetch_add(1, Ordering::SeqCst) + 1;
        let prompt_id = format!("{alias}-{number}");
        state.prompts.lock().unwrap().push(prompt_id.clone());
        let payload = format!("{{\"prompt_id\":\"{}\"}}", escape_json(&prompt_id));
        write_response(&mut stream, 200, "application/json", payload.as_bytes())?;
        return Ok(());
    }
    if method == "GET" && path.starts_with("/history/") {
        let prompt_id = path.trim_start_matches("/history/").to_string();
        let count = {
            let mut polls = state.polls.lock().unwrap();
            let entry = polls.entry(prompt_id.clone()).or_insert(0);
            *entry += 1;
            *entry
        };
        let video = alias.contains("video");
        let required = if video { 5 } else { 2 };
        if count < required {
            write_response(&mut stream, 200, "application/json", b"{}")?;
            return Ok(());
        }
        let (field, filename) = if video {
            ("videos", "clip.mp4")
        } else {
            ("images", "image.png")
        };
        let payload = format!(
            "{{\"{}\":{{\"status\":{{\"status_str\":\"success\",\"completed\":true}},\"outputs\":{{\"9\":{{\"{}\":[{{\"filename\":\"{}\",\"subfolder\":\"\",\"type\":\"output\"}}]}}}}}}}}",
            escape_json(&prompt_id),
            field,
            filename
        );
        write_response(&mut stream, 200, "application/json", payload.as_bytes())?;
        return Ok(());
    }
    if method == "GET" && path == "/queue" {
        let prompts = state.prompts.lock().unwrap().clone();
        let items: Vec<String> = prompts
            .iter()
            .map(|prompt| format!("[0,\"{}\"]", escape_json(prompt)))
            .collect();
        let payload = format!(
            "{{\"queue_running\":[{}],\"queue_pending\":[]}}",
            items.join(",")
        );
        write_response(&mut stream, 200, "application/json", payload.as_bytes())?;
        return Ok(());
    }
    if method == "POST" && (path == "/queue" || path == "/interrupt") {
        write_response(&mut stream, 200, "application/json", b"{}")?;
        return Ok(());
    }
    if method == "GET" && path.starts_with("/view") {
        if alias.contains("video") {
            let payload = format!("MP4-clip-{alias}");
            write_response(&mut stream, 200, "video/mp4", payload.as_bytes())?;
        } else {
            let payload = format!("PNG-image-{alias}");
            write_response(&mut stream, 200, "image/png", payload.as_bytes())?;
        }
        return Ok(());
    }
    if method == "GET" && path == "/health" {
        write_response(&mut stream, 200, "application/json", b"{\"status\":\"ok\"}")?;
        return Ok(());
    }
    if method == "POST" && path == "/v1/chat/completions" {
        let text = String::from_utf8_lossy(&body);
        if wants_stream(&text) {
            write_sse(&mut stream)?;
        } else {
            let payload = format!(
                "{{\"id\":\"chatcmpl-stub\",\"object\":\"chat.completion\",\"model\":\"{}\",\"choices\":[{{\"index\":0,\"message\":{{\"role\":\"assistant\",\"content\":\"hi\"}},\"finish_reason\":\"stop\"}}]}}",
                escape_json(alias)
            );
            write_response(&mut stream, 200, "application/json", payload.as_bytes())?;
        }
        return Ok(());
    }
    if method == "POST" && path == "/v1/embeddings" {
        let payload = format!(
            "{{\"object\":\"list\",\"data\":[{{\"object\":\"embedding\",\"index\":0,\"embedding\":[0.25,0.5,0.75]}}],\"model\":\"{}\",\"usage\":{{\"prompt_tokens\":2,\"total_tokens\":2}}}}",
            escape_json(alias)
        );
        write_response(&mut stream, 200, "application/json", payload.as_bytes())?;
        return Ok(());
    }
    if method == "POST" && path == "/v1/rerank" {
        let payload = format!(
            "{{\"model\":\"{}\",\"results\":[{{\"index\":0,\"relevance_score\":0.9}},{{\"index\":1,\"relevance_score\":0.1}}],\"usage\":{{\"total_tokens\":3}}}}",
            escape_json(alias)
        );
        write_response(&mut stream, 200, "application/json", payload.as_bytes())?;
        return Ok(());
    }
    if method == "POST" && path == "/v1/audio/speech" {
        let text = String::from_utf8_lossy(&body);
        if !text.contains(alias) {
            write_response(&mut stream, 400, "application/json", b"{\"error\":\"missing model\"}")?;
            return Ok(());
        }
        if text.contains("\"task_type\":\"Base\"") {
            let intact = body.len() > 2 * 1024 * 1024
                && text.contains("\"voice\":{\"id\":\"voice_example\"}")
                && text.contains("\"ref_text\":\"reference transcript\"")
                && text.contains("\"ref_audio\":\"data:audio/wav;base64,")
                && text.contains("\"nested\":{")
                && text.contains("\"items\":[\"alpha\",{\"label\":\"beta\"}]")
                && text.contains("\"enabled\":true")
                && text.contains("\"count\":42");
            if !intact {
                write_response(&mut stream, 400, "application/json", b"{\"error\":\"extensions altered\"}")?;
                return Ok(());
            }
            write_response(&mut stream, 200, "audio/mpeg", b"ID3tts-extensions")?;
            return Ok(());
        }
        let payload = format!("ID3{}", alias);
        write_response(&mut stream, 200, "audio/mpeg", payload.as_bytes())?;
        return Ok(());
    }
    if method == "POST" && path == "/v1/audio/transcriptions" {
        let text = String::from_utf8_lossy(&body);
        if !text.contains("name=\"model\"")
            || !text.contains(alias)
            || !text.contains("RIFF-audio-bytes")
        {
            write_response(&mut stream, 400, "application/json", b"{\"error\":\"invalid multipart\"}")?;
            return Ok(());
        }
        let payload = format!("{{\"text\":\"transcribed by {}\"}}", escape_json(alias));
        write_response(&mut stream, 200, "application/json", payload.as_bytes())?;
        return Ok(());
    }
    if method == "POST" && path == "/v1/systemone" {
        let payload = "{\"noul\":{\"probability\":0.8},\"choice\":{\"answer\":\"yes\",\"probabilities\":{\"yes\":0.8,\"no\":0.2},\"confidence\":0.8},\"score\":{\"value\":0.5,\"probabilities\":[0.1,0.4,0.5],\"legend\":[\"low\",\"mid\",\"high\"],\"confidence\":0.5},\"usage\":{\"prompt_tokens\":4,\"total_tokens\":4}}";
        write_response(&mut stream, 200, "application/json", payload.as_bytes())?;
        return Ok(());
    }
    if method == "POST" && path == "/v1/images/generations" {
        let text = String::from_utf8_lossy(&body);
        if !text.contains("\"prompt\"") || !text.contains(alias) {
            write_response(&mut stream, 400, "application/json", b"{\"error\":\"invalid image request\"}")?;
            return Ok(());
        }
        let payload = "{\"created\":1700000000,\"output_format\":\"png\",\"data\":[{\"b64_json\":\"c2QtaW1hZ2UtYnl0ZXM\"}]}";
        write_response(&mut stream, 200, "application/json", payload.as_bytes())?;
        return Ok(());
    }
    if method == "POST" && (path == "/sdcpp/v1/img_gen" || path == "/sdcpp/v1/vid_gen") {
        let text = String::from_utf8_lossy(&body);
        if !text.contains("\"prompt\"") || text.contains("\"model\"") {
            write_response(&mut stream, 400, "application/json", b"{\"error\":\"invalid native request\"}")?;
            return Ok(());
        }
        let (kind, prefix) = if path == "/sdcpp/v1/img_gen" {
            ("img_gen", "img")
        } else {
            ("vid_gen", "vid")
        };
        let number = state.counter.fetch_add(1, Ordering::SeqCst) + 1;
        let job_id = format!("{prefix}-{alias}-{number}");
        let payload = format!(
            "{{\"id\":\"{}\",\"kind\":\"{}\",\"status\":\"queued\",\"created\":1700000000000,\"poll_url\":\"/sdcpp/v1/jobs/{}\"}}",
            escape_json(&job_id),
            kind,
            escape_json(&job_id)
        );
        write_response(&mut stream, 202, "application/json", payload.as_bytes())?;
        return Ok(());
    }
    if method == "GET" && path.starts_with("/sdcpp/v1/jobs/") {
        let job_id = path.trim_start_matches("/sdcpp/v1/jobs/").to_string();
        let count = {
            let mut polls = state.polls.lock().unwrap();
            let entry = polls.entry(job_id.clone()).or_insert(0);
            *entry += 1;
            *entry
        };
        let video = job_id.starts_with("vid-");
        let kind = if video { "vid_gen" } else { "img_gen" };
        let required = if video { 4 } else { 2 };
        if count < required {
            let payload = format!(
                "{{\"id\":\"{}\",\"kind\":\"{}\",\"status\":\"generating\",\"progress\":{{\"stage\":\"sampling\",\"completed\":1,\"total\":2}}}}",
                escape_json(&job_id),
                kind
            );
            write_response(&mut stream, 200, "application/json", payload.as_bytes())?;
            return Ok(());
        }
        if alias.contains("fail-sdcpp") {
            let payload = format!(
                "{{\"id\":\"{}\",\"kind\":\"{}\",\"status\":\"failed\",\"error\":{{\"code\":\"generation_failed\",\"message\":\"sd.cpp generation failed\"}}}}",
                escape_json(&job_id),
                kind
            );
            write_response(&mut stream, 200, "application/json", payload.as_bytes())?;
            return Ok(());
        }
        let payload = if video {
            format!(
                "{{\"id\":\"{}\",\"kind\":\"vid_gen\",\"status\":\"completed\",\"result\":{{\"output_format\":\"webm\",\"mime_type\":\"video/webm\",\"b64_json\":\"c2QtdmlkZW8tYnl0ZXM=\",\"fps\":16,\"frame_count\":33}}}}",
                escape_json(&job_id)
            )
        } else {
            format!(
                "{{\"id\":\"{}\",\"kind\":\"img_gen\",\"status\":\"completed\",\"result\":{{\"output_format\":\"png\",\"images\":[{{\"index\":0,\"b64_json\":\"c2QtaW1hZ2UtYnl0ZXM=\"}}]}}}}",
                escape_json(&job_id)
            )
        };
        write_response(&mut stream, 200, "application/json", payload.as_bytes())?;
        return Ok(());
    }
    if method == "POST" && path.starts_with("/sdcpp/v1/jobs/") && path.ends_with("/cancel") {
        let job_id = path
            .trim_start_matches("/sdcpp/v1/jobs/")
            .trim_end_matches("/cancel");
        let payload = format!(
            "{{\"id\":\"{}\",\"status\":\"cancelled\"}}",
            escape_json(job_id)
        );
        write_response(&mut stream, 200, "application/json", payload.as_bytes())?;
        return Ok(());
    }
    write_response(&mut stream, 404, "application/json", b"{\"error\":\"not found\"}")?;
    Ok(())
}

fn read_request(stream: &mut TcpStream) -> std::io::Result<(String, String, Vec<u8>)> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    let header_end;
    loop {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "eof",
            ));
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = find_bytes(&buffer, b"\r\n\r\n") {
            header_end = position + 4;
            break;
        }
    }
    let header_text = String::from_utf8_lossy(&buffer[..header_end - 4]).into_owned();
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut content_length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = buffer[header_end..].to_vec();
    while body.len() < content_length {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(content_length);
    let mut parts = request_line.split(' ');
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    Ok((method, path, body))
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    for index in 0..=haystack.len() - needle.len() {
        if &haystack[index..index + needle.len()] == needle {
            return Some(index);
        }
    }
    None
}

fn wants_stream(body: &str) -> bool {
    let Some(position) = body.find("\"stream\"") else {
        return false;
    };
    let rest = &body[position + "\"stream\"".len()..];
    let rest = rest.trim_start();
    let Some(rest) = rest.strip_prefix(':') else {
        return false;
    };
    rest.trim_start().starts_with("true")
}

fn escape_json(value: &str) -> String {
    let mut output = String::new();
    for character in value.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            _ => output.push(character),
        }
    }
    output
}

fn write_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        404 => "Not Found",
        409 => "Conflict",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        _ => "OK",
    };
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        status,
        reason,
        content_type,
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn write_sse(stream: &mut TcpStream) -> std::io::Result<()> {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
    stream.write_all(head.as_bytes())?;
    let first = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n";
    let second = "data: [DONE]\n\n";
    for chunk in [first, second] {
        let frame = format!("{:x}\r\n{}\r\n", chunk.len(), chunk);
        stream.write_all(frame.as_bytes())?;
        stream.flush()?;
    }
    stream.write_all(b"0\r\n\r\n")?;
    stream.flush()
}

"#;

const RUNTIME_PACKAGE_TOML: &str = "schema = 1\nkind = \"engine\"\nname = \"llama-cpp-cpu\"\nversion = \"0.1.0\"\nvariant = \"cpu\"\nentrypoint = \"bin/llama-server\"\nprovides = [{ engine = \"llama.cpp\", version = \"b7000\" }]\n\n[source]\nkind = \"local\"\npath = \"artifacts/unused.tar.gz\"\n";
const SYSTEMONE_PACKAGE_TOML: &str = "schema = 1\nkind = \"engine\"\nname = \"systemone-pkg\"\nversion = \"0.2.0\"\nvariant = \"cpu\"\nentrypoint = \"bin/llama-server\"\nprovides = [{ engine = \"systemone\", version = \"b9000\" }]\n\n[source]\nkind = \"local\"\npath = \"artifacts/unused.tar.gz\"\n";
const COMFYUI_PACKAGE_TOML: &str = "schema = 1\nkind = \"engine\"\nname = \"comfyui-pkg\"\nversion = \"0.3.0\"\nvariant = \"cpu\"\nentrypoint = \"bin/llama-server\"\nprovides = [{ engine = \"comfyui\", version = \"b9500\" }]\n\n[source]\nkind = \"local\"\npath = \"artifacts/unused.tar.gz\"\n";
const SDCPP_PACKAGE_TOML: &str = "schema = 1\nkind = \"engine\"\nname = \"sdcpp-pkg\"\nversion = \"0.4.0\"\nvariant = \"cpu\"\nentrypoint = \"bin/llama-server\"\nprovides = [{ engine = \"sdcpp\", version = \"b9600\" }]\n\n[source]\nkind = \"local\"\npath = \"artifacts/unused.tar.gz\"\n";

fn write_file(path: &Path, content: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent directory");
    }
    fs::write(path, content).expect("write file");
}

fn engine_stub_bytes() -> &'static [u8] {
    static STUB: OnceLock<Vec<u8>> = OnceLock::new();
    STUB.get_or_init(|| {
        let dir = tempfile::tempdir().expect("create stub build directory");
        let source = dir.path().join("engine_stub.rs");
        let binary = dir.path().join("engine-stub");
        fs::write(&source, ENGINE_STUB_SOURCE).expect("write stub source");
        let output = Command::new("rustc")
            .args(["--edition", "2021", "-A", "warnings", "-o"])
            .arg(&binary)
            .arg(&source)
            .output()
            .expect("run rustc for engine stub");
        assert!(
            output.status.success(),
            "rustc failed for engine stub: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        fs::read(&binary).expect("read engine stub binary")
    })
    .as_slice()
}

fn write_engine_stub(dir: &Path) -> PathBuf {
    let path = dir.join("engine-stub");
    write_file(&path, engine_stub_bytes());
    let mut permissions = fs::metadata(&path)
        .expect("read stub metadata")
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&path, permissions).expect("mark stub executable");
    path
}

fn setup_runtime_registry_with(temp: &TempDir, extra_lifecycle: &str) -> PathBuf {
    let base = temp.path();
    let stub = write_engine_stub(base);
    let registry = base.join("registry");
    fs::create_dir_all(&registry).expect("create registry");
    write_file(
        &registry.join("registry.toml"),
        b"schema = 1\nname = \"fixtures\"\ndescription = \"Runtime test registry\"\n",
    );
    let engine_toml = format!(
        "schema = 1\nname = \"llama.cpp\"\ndescription = \"Stub llama.cpp engine\"\ntasks = [\"chat\", \"embedding\", \"rerank\", \"tts\", \"asr\", \"image_generation\"]\nprotocol = \"openai-http\"\nversion_scheme = \"llama-build\"\n\n[exec]\ncommand = [\"{}\", \"--host\", \"{{host}}\", \"--port\", \"{{port}}\", \"--alias\", \"{{model.name}}\"]\n\n[lifecycle]\nready_path = \"/health\"\nready_timeout_secs = 10\nshutdown_grace_secs = 3\n{extra_lifecycle}",
        stub.to_string_lossy()
    );
    write_file(
        &registry.join("engines/llama.cpp/engine.toml"),
        engine_toml.as_bytes(),
    );
    let systemone_toml = format!(
        "schema = 1\nname = \"systemone\"\ndescription = \"Stub System One engine\"\ntasks = [\"decision\"]\nprotocol = \"systemone-http\"\nversion_scheme = \"llama-build\"\n\n[exec]\ncommand = [\"{}\", \"--host\", \"{{host}}\", \"--port\", \"{{port}}\", \"--alias\", \"{{model.name}}\"]\n\n[lifecycle]\nready_path = \"/health\"\nready_timeout_secs = 10\nshutdown_grace_secs = 3\n",
        stub.to_string_lossy()
    );
    write_file(
        &registry.join("engines/systemone/engine.toml"),
        systemone_toml.as_bytes(),
    );
    let comfyui_toml = format!(
        "schema = 1\nname = \"comfyui\"\ndescription = \"Stub ComfyUI engine\"\ntasks = [\"image_generation\", \"video_generation\"]\nprotocol = \"comfyui-http\"\nversion_scheme = \"llama-build\"\n\n[exec]\ncommand = [\"{}\", \"--host\", \"{{host}}\", \"--port\", \"{{port}}\", \"--alias\", \"{{model.name}}\"]\n\n[lifecycle]\nready_path = \"/health\"\nready_timeout_secs = 10\nshutdown_grace_secs = 3\n",
        stub.to_string_lossy()
    );
    write_file(
        &registry.join("engines/comfyui/engine.toml"),
        comfyui_toml.as_bytes(),
    );
    let sdcpp_toml = format!(
        "schema = 1\nname = \"sdcpp\"\ndescription = \"Stub sd.cpp engine\"\ntasks = [\"image_generation\", \"video_generation\"]\nprotocol = \"sdcpp-http\"\nversion_scheme = \"llama-build\"\n\n[exec]\ncommand = [\"{}\", \"--host\", \"{{host}}\", \"--port\", \"{{port}}\", \"--alias\", \"{{model.name}}\"]\n\n[lifecycle]\nready_path = \"/health\"\nready_timeout_secs = 10\nshutdown_grace_secs = 3\n",
        stub.to_string_lossy()
    );
    write_file(
        &registry.join("engines/sdcpp/engine.toml"),
        sdcpp_toml.as_bytes(),
    );
    write_file(
        &registry.join("packages/engine/llama-cpp-cpu/0.1.0.toml"),
        RUNTIME_PACKAGE_TOML.as_bytes(),
    );
    write_file(
        &registry.join("packages/engine/systemone-pkg/0.2.0.toml"),
        SYSTEMONE_PACKAGE_TOML.as_bytes(),
    );
    write_file(
        &registry.join("packages/engine/comfyui-pkg/0.3.0.toml"),
        COMFYUI_PACKAGE_TOML.as_bytes(),
    );
    write_file(
        &registry.join("packages/engine/sdcpp-pkg/0.4.0.toml"),
        SDCPP_PACKAGE_TOML.as_bytes(),
    );
    let weights = base.join("stub-model.gguf");
    write_file(&weights, b"stub-model-weights");
    let weights_uri = format!("file://{}", weights.to_string_lossy());
    let write_model_entry = |name: &str, tasks: &str, engine: &str, version: &str| {
        let model_toml = format!(
            "schema = 1\nname = \"{name}\"\ndescription = \"Stub model\"\ntasks = [{tasks}]\n\n[engine]\nname = \"{engine}\"\nversion = \"{version}\"\n\n[source]\nuri = \"{weights_uri}\"\n"
        );
        write_file(
            &registry.join("models").join(name).join("model.toml"),
            model_toml.as_bytes(),
        );
    };
    write_model_entry("stub-model", "\"chat\"", "llama.cpp", ">=b7000");
    write_model_entry("embedding-model", "\"embedding\"", "llama.cpp", ">=b7000");
    write_model_entry("rerank-model", "\"rerank\"", "llama.cpp", ">=b7000");
    write_model_entry("tts-model", "\"tts\"", "llama.cpp", ">=b7000");
    write_model_entry("asr-model", "\"asr\"", "llama.cpp", ">=b7000");
    write_model_entry(
        "openai-image-model",
        "\"image_generation\"",
        "llama.cpp",
        ">=b7000",
    );
    write_model_entry(
        "multi-model",
        "\"chat\", \"embedding\"",
        "llama.cpp",
        ">=b7000",
    );
    write_model_entry("decision-model", "\"decision\"", "systemone", ">=b9000");
    write_model_entry("image-model", "\"image_generation\"", "comfyui", ">=b9500");
    write_model_entry("video-model", "\"video_generation\"", "comfyui", ">=b9500");
    write_model_entry(
        "fail-image-model",
        "\"image_generation\"",
        "comfyui",
        ">=b9500",
    );
    write_model_entry(
        "sdcpp-image-model",
        "\"image_generation\"",
        "sdcpp",
        ">=b9600",
    );
    write_model_entry(
        "sdcpp-video-model",
        "\"video_generation\"",
        "sdcpp",
        ">=b9600",
    );
    write_model_entry(
        "fail-sdcpp-model",
        "\"image_generation\"",
        "sdcpp",
        ">=b9600",
    );
    registry
}

fn setup_runtime_registry(temp: &TempDir) -> PathBuf {
    setup_runtime_registry_with(temp, "")
}

fn preseed_runtime_engine(home: &Path) {
    preseed_engine_record(home, "llama-cpp-cpu", "0.1.0", &[("llama.cpp", "b7000")]);
    preseed_engine_record(home, "systemone-pkg", "0.2.0", &[("systemone", "b9000")]);
    preseed_engine_record(home, "comfyui-pkg", "0.3.0", &[("comfyui", "b9500")]);
    preseed_engine_record(home, "sdcpp-pkg", "0.4.0", &[("sdcpp", "b9600")]);
}

fn preseed_engine_record(home: &Path, name: &str, version: &str, provides: &[(&str, &str)]) {
    let root = home.join("packages/engine").join(name).join(version);
    write_file(&root.join("files/bin/llama-server"), b"placeholder engine");
    let provides: Vec<Value> = provides
        .iter()
        .map(|(engine, version)| json!({"engine": engine, "version": version}))
        .collect();
    let record = json!({
        "schema": 1,
        "name": name,
        "version": version,
        "variant": "cpu",
        "provides": provides,
        "entrypoint": "bin/llama-server",
        "digest": format!("sha256:{}", "0".repeat(64)),
    });
    write_file(
        &root.join("install.json"),
        &serde_json::to_vec_pretty(&record).expect("serialize install record"),
    );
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

fn open_runtime_app(temp: TempDir) -> TestApp {
    let registry = setup_runtime_registry(&temp);
    let home = temp.path().join("home");
    preseed_runtime_engine(&home);
    open_app(temp, Some(registry))
}

impl TestApp {
    async fn raw_send(
        &self,
        method: Method,
        uri: &str,
        content_type: Option<&str>,
        body: Body,
    ) -> axum::response::Response {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, "127.0.0.1:11434");
        if let Some(value) = content_type {
            builder = builder.header(header::CONTENT_TYPE, value);
        }
        let request = builder.body(body).expect("build request");
        self.router
            .clone()
            .oneshot(request)
            .await
            .expect("run router")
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

    async fn get(&self, uri: &str) -> ResponseData {
        self.send(Method::GET, uri, None, Body::empty()).await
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
    async fn post_with_headers(
        &self,
        uri: &str,
        headers: &[(&str, &str)],
        body: Body,
    ) -> ResponseData {
        let mut builder = Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header(header::HOST, "127.0.0.1:11434")
            .header(header::CONTENT_TYPE, "application/json");
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let request = builder.body(body).expect("build request");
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
}

#[tokio::test]
async fn runtime_load_ps_chat_and_unload_roundtrip() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let app = open_runtime_app(temp);
    let response = app
        .post_json(
            "/api/v1/models/pull",
            json!({"name": "stub-model", "definition": "catalog"}),
        )
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.content_type(), Some("application/x-ndjson"));

    let response = app.get("/api/v1/ps").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"models": []}));

    let response = app
        .post("/api/v1/models/stub-model/load", Body::empty())
        .await;
    assert_eq!(response.status, StatusCode::OK);
    let load = response.json();
    assert_eq!(load.as_object().expect("load object").len(), 3);
    assert_eq!(load["model"], "stub-model");
    assert!(load.get("driver").is_none());
    let pid = load["pid"].as_u64().expect("load pid");
    let port = load["port"].as_u64().expect("load port");
    assert!(port > 0);

    let response = app
        .post("/api/v1/models/stub-model/load", Body::empty())
        .await;
    assert_eq!(response.status, StatusCode::OK);
    let reloaded = response.json();
    assert_eq!(reloaded["pid"].as_u64(), Some(pid));
    assert_eq!(reloaded["port"].as_u64(), Some(port));

    let response = app.get("/api/v1/ps").await;
    assert_eq!(response.status, StatusCode::OK);
    let ps = response.json();
    assert!(ps["models"][0].get("driver").is_none());
    assert_eq!(
        ps,
        json!({"models": [{
            "name": "stub-model",
            "pid": pid,
            "port": port,
            "engine": "llama.cpp",
            "engine_version": "b7000",
            "variant": "cpu",
            "package": "llama-cpp-cpu",
            "package_version": "0.1.0",
        }]})
    );

    let chat_body = json!({
        "model": "stub-model",
        "messages": [{"role": "user", "content": "hello"}],
        "stream": false,
    });
    let response = app.post_json("/v1/chat/completions", chat_body).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.content_type(), Some("application/json"));
    let body = response.json();
    assert_eq!(body["model"], "stub-model");
    assert_eq!(body["choices"][0]["message"]["content"], "hi");

    let stream_body = json!({
        "model": "stub-model",
        "messages": [{"role": "user", "content": "hello"}],
        "stream": true,
    });
    let response = app.post_json("/v1/chat/completions", stream_body).await;
    assert_eq!(response.status, StatusCode::OK);
    let content_type = response.content_type().map(|value| value.to_string());
    assert!(content_type.is_some_and(|value| value.starts_with("text/event-stream")));
    let text = response.text();
    assert!(text.contains("data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}"));
    assert!(text.contains("data: [DONE]"));

    let response = app
        .post("/api/v1/models/stub-model/unload", Body::empty())
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"unloaded": "stub-model"}));
    let response = app.get("/api/v1/ps").await;
    assert_eq!(response.json(), json!({"models": []}));
    assert!(!Path::new(&format!("/proc/{pid}")).exists());

    app.post("/api/v1/models/stub-model/unload", Body::empty())
        .await
        .assert_error(StatusCode::NOT_FOUND);

    let chat_body = json!({
        "model": "stub-model",
        "messages": [{"role": "user", "content": "hello"}],
        "stream": false,
    });
    let response = app.post_json("/v1/chat/completions", chat_body).await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.json();
    assert_eq!(body["choices"][0]["message"]["content"], "hi");
    let response = app.get("/api/v1/ps").await;
    let ps = response.json();
    let entries = ps["models"].as_array().expect("ps array");
    assert_eq!(entries.len(), 1);
    let reload_pid = entries[0]["pid"].as_u64().expect("reload pid");
    assert!(reload_pid > 0);

    let response = app
        .post("/api/v1/models/stub-model/unload", Body::empty())
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"unloaded": "stub-model"}));
    let response = app.get("/api/v1/ps").await;
    assert_eq!(response.json(), json!({"models": []}));
    assert!(!Path::new(&format!("/proc/{reload_pid}")).exists());
}

#[tokio::test]
async fn chat_rejects_concurrent_request_when_max_in_flight_reached() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let registry = setup_runtime_registry_with(&temp, "max_in_flight = 1\n");
    let home = temp.path().join("home");
    preseed_runtime_engine(&home);
    let app = open_app(temp, Some(registry));
    let response = app
        .post_json("/api/v1/models/pull", json!({"name": "stub-model"}))
        .await;
    assert_eq!(response.status, StatusCode::OK);

    let body = json!({
        "model": "stub-model",
        "messages": [{"role": "user", "content": "hello"}],
        "stream": false,
    });
    let payload = serde_json::to_vec(&body).expect("encode chat body");
    let first = app
        .raw_send(
            Method::POST,
            "/v1/chat/completions",
            Some("application/json"),
            Body::from(payload),
        )
        .await;
    assert_eq!(first.status(), StatusCode::OK);
    let busy = app.post_json("/v1/chat/completions", body.clone()).await;
    let message = busy.assert_error(StatusCode::TOO_MANY_REQUESTS);
    assert!(message.contains("busy"));
    drop(first);
    let response = app.post_json("/v1/chat/completions", body).await;
    assert_eq!(response.status, StatusCode::OK);
    let reply = response.json();
    assert_eq!(reply["choices"][0]["message"]["content"], "hi");
    let response = app
        .post("/api/v1/models/stub-model/unload", Body::empty())
        .await;
    assert_eq!(response.status, StatusCode::OK);
}

async fn pull_model(app: &TestApp, name: &str) {
    let response = app
        .post_json("/api/v1/models/pull", json!({"name": name}))
        .await;
    assert_eq!(response.status, StatusCode::OK);
}

fn multipart_body(boundary: &str, model: &str, audio: &str) -> String {
    format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"clip.wav\"\r\nContent-Type: audio/wav\r\n\r\n{audio}\r\n--{boundary}--\r\n"
    )
}

fn sse_jobs(body: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(body)
        .split("\n\n")
        .filter_map(|frame| frame.strip_prefix("data: "))
        .map(|data| serde_json::from_str(data).expect("parse SSE job data"))
        .collect()
}

#[tokio::test]
async fn embeddings_and_rerank_endpoints_forward_to_upstream() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let app = open_runtime_app(temp);
    pull_model(&app, "embedding-model").await;
    pull_model(&app, "rerank-model").await;

    let response = app
        .post_json(
            "/v1/embeddings",
            json!({"model": "embedding-model", "input": "hello"}),
        )
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.content_type(), Some("application/json"));
    assert_eq!(
        response.json(),
        json!({
            "object": "list",
            "data": [{"object": "embedding", "index": 0, "embedding": [0.25, 0.5, 0.75]}],
            "model": "embedding-model",
            "usage": {"prompt_tokens": 2, "total_tokens": 2},
        })
    );

    let response = app
        .post_json(
            "/v1/rerank",
            json!({"model": "rerank-model", "query": "q", "documents": ["a", "b"]}),
        )
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.content_type(), Some("application/json"));
    assert_eq!(
        response.json(),
        json!({
            "model": "rerank-model",
            "results": [
                {"index": 0, "relevance_score": 0.9},
                {"index": 1, "relevance_score": 0.1},
            ],
            "usage": {"total_tokens": 3},
        })
    );
    let response = app.get("/api/v1/ps").await;
    let ps = response.json();
    let entries = ps["models"].as_array().expect("ps models");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["name"], "embedding-model");
    assert_eq!(entries[1]["name"], "rerank-model");

    for name in ["embedding-model", "rerank-model"] {
        let uri = format!("/api/v1/models/{name}/unload");
        let response = app.post(&uri, Body::empty()).await;
        assert_eq!(response.status, StatusCode::OK);
    }
}

#[tokio::test]
async fn decisions_and_systemone_alias_use_systemone_contract() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let app = open_runtime_app(temp);
    pull_model(&app, "decision-model").await;
    let body = json!({
        "model": "decision-model",
        "state": {"prompt": "is it safe?"},
        "questions": [
            {"kind": "noul"},
            {"kind": "choice", "options": ["yes", "no"]},
            {"kind": "score", "legend": ["low", "mid", "high"]},
        ],
    });
    let expected = json!({
        "noul": {"probability": 0.8},
        "choice": {
            "answer": "yes",
            "probabilities": {"yes": 0.8, "no": 0.2},
            "confidence": 0.8,
        },
        "score": {
            "value": 0.5,
            "probabilities": [0.1, 0.4, 0.5],
            "legend": ["low", "mid", "high"],
            "confidence": 0.5,
        },
        "usage": {"prompt_tokens": 4, "total_tokens": 4},
    });
    let response = app.post_json("/v1/decisions", body.clone()).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.content_type(), Some("application/json"));
    let decoded = response.json();
    assert_eq!(decoded["noul"]["probability"].as_f64(), Some(0.8));
    assert_eq!(decoded["choice"]["answer"], "yes");
    assert_eq!(decoded["choice"]["confidence"].as_f64(), Some(0.8));
    assert_eq!(
        decoded["choice"]["probabilities"],
        json!({"yes": 0.8, "no": 0.2})
    );
    assert_eq!(decoded["score"]["probabilities"], json!([0.1, 0.4, 0.5]));
    assert_eq!(decoded["score"]["legend"], json!(["low", "mid", "high"]));
    assert_eq!(decoded["score"]["confidence"].as_f64(), Some(0.5));
    assert_eq!(decoded, expected);

    let response = app.post_json("/v1/systemone", body).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.content_type(), Some("application/json"));
    assert_eq!(response.json(), expected);
    let response = app
        .post("/api/v1/models/decision-model/unload", Body::empty())
        .await;
    assert_eq!(response.status, StatusCode::OK);
}

#[tokio::test]
async fn speech_and_transcription_endpoints_forward_to_upstream() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let app = open_runtime_app(temp);
    pull_model(&app, "tts-model").await;
    pull_model(&app, "asr-model").await;

    let response = app
        .post_json(
            "/v1/audio/speech",
            json!({
                "model": "tts-model",
                "input": "hello",
                "voice": "alloy",
                "response_format": "mp3",
            }),
        )
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.content_type(), Some("audio/mpeg"));
    assert_eq!(response.body, b"ID3tts-model");

    let boundary = "audio-boundary";
    let content_type = format!("multipart/form-data; boundary=\"{boundary}\"");
    let payload = multipart_body(boundary, "asr-model", "RIFF-audio-bytes");
    let response = app
        .send(
            Method::POST,
            "/v1/audio/transcriptions",
            Some(&content_type),
            Body::from(payload),
        )
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.content_type(), Some("application/json"));
    assert_eq!(response.json(), json!({"text": "transcribed by asr-model"}));

    let large_audio = format!("RIFF-audio-bytes{}", "a".repeat(2 * 1024 * 1024));
    let large_payload = multipart_body(boundary, "asr-model", &large_audio);
    let response = app
        .send(
            Method::POST,
            "/v1/audio/transcriptions",
            Some(&content_type),
            Body::from(large_payload),
        )
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"text": "transcribed by asr-model"}));

    let response = app.get("/api/v1/ps").await;
    assert_eq!(response.status, StatusCode::OK);
    let ps = response.json();
    let entries = ps["models"].as_array().expect("ps models");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["name"], "asr-model");
    assert_eq!(entries[1]["name"], "tts-model");
    for name in ["asr-model", "tts-model"] {
        let uri = format!("/api/v1/models/{name}/unload");
        let response = app.post(&uri, Body::empty()).await;
        assert_eq!(response.status, StatusCode::OK);
    }
}

#[tokio::test]
async fn speech_accepts_extension_fields_and_large_reference_audio() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let app = open_runtime_app(temp);
    pull_model(&app, "tts-model").await;

    let reference_audio = format!("data:audio/wav;base64,{}", "A".repeat(2_600_000));
    assert!(reference_audio.len() > 2_500_000);
    let body = json!({
        "model": "tts-model",
        "input": "hello with reference audio",
        "voice": {"id": "voice_example"},
        "task_type": "Base",
        "ref_audio": reference_audio,
        "ref_text": "reference transcript",
        "nested": {"items": ["alpha", {"label": "beta"}]},
        "enabled": true,
        "count": 42,
    });
    let payload = serde_json::to_vec(&body).expect("encode speech body");
    assert!(payload.len() > 2 * 1024 * 1024);

    let response = app
        .send(
            Method::POST,
            "/v1/audio/speech",
            Some("application/json"),
            Body::from(payload),
        )
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.content_type(), Some("audio/mpeg"));
    assert_eq!(response.body, b"ID3tts-extensions");

    let response = app
        .post("/api/v1/models/tts-model/unload", Body::empty())
        .await;
    assert_eq!(response.status, StatusCode::OK);
}

#[tokio::test]
async fn transcriptions_validate_multipart_and_task_gates() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let app = open_runtime_app(temp);
    pull_model(&app, "stub-model").await;

    let response = app
        .send(
            Method::POST,
            "/v1/audio/transcriptions",
            None,
            Body::from("payload"),
        )
        .await;
    assert_eq!(
        response.assert_error(StatusCode::BAD_REQUEST),
        "request content type must be multipart/form-data"
    );
    let response = app
        .send(
            Method::POST,
            "/v1/audio/transcriptions",
            Some("application/json"),
            Body::from("{\"model\":\"stub-model\"}"),
        )
        .await;
    assert_eq!(
        response.assert_error(StatusCode::BAD_REQUEST),
        "request content type must be multipart/form-data"
    );
    let response = app
        .send(
            Method::POST,
            "/v1/audio/transcriptions",
            Some("multipart/form-data"),
            Body::from("payload"),
        )
        .await;
    assert_eq!(
        response.assert_error(StatusCode::BAD_REQUEST),
        "multipart request must include a boundary"
    );
    let response = app
        .send(
            Method::POST,
            "/v1/audio/transcriptions",
            Some("multipart/form-data; boundary=audio-boundary"),
            Body::from("not-multipart"),
        )
        .await;
    assert_eq!(
        response.assert_error(StatusCode::BAD_REQUEST),
        "invalid multipart request body"
    );
    let truncated =
        "--audio-boundary\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nstub-model\r\n";
    let response = app
        .send(
            Method::POST,
            "/v1/audio/transcriptions",
            Some("multipart/form-data; boundary=audio-boundary"),
            Body::from(truncated),
        )
        .await;
    assert_eq!(
        response.assert_error(StatusCode::BAD_REQUEST),
        "invalid multipart request body"
    );
    let without_model = "--audio-boundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"clip.wav\"\r\n\r\nRIFF-audio-bytes\r\n--audio-boundary--\r\n";
    let response = app
        .send(
            Method::POST,
            "/v1/audio/transcriptions",
            Some("multipart/form-data; boundary=audio-boundary"),
            Body::from(without_model),
        )
        .await;
    assert_eq!(
        response.assert_error(StatusCode::BAD_REQUEST),
        "multipart request must include a non-empty `model` field"
    );
    let empty_model = multipart_body("audio-boundary", "", "RIFF-audio-bytes");
    let response = app
        .send(
            Method::POST,
            "/v1/audio/transcriptions",
            Some("multipart/form-data; boundary=audio-boundary"),
            Body::from(empty_model),
        )
        .await;
    assert_eq!(
        response.assert_error(StatusCode::BAD_REQUEST),
        "multipart request must include a non-empty `model` field"
    );
    let bad_model = multipart_body("audio-boundary", "Bad", "RIFF-audio-bytes");
    let response = app
        .send(
            Method::POST,
            "/v1/audio/transcriptions",
            Some("multipart/form-data; boundary=audio-boundary"),
            Body::from(bad_model),
        )
        .await;
    let message = response.assert_error(StatusCode::NOT_FOUND);
    assert!(message.contains("Bad"));
    assert!(message.contains("not found"));
    let missing_model = multipart_body("audio-boundary", "missing-model", "RIFF-audio-bytes");
    let response = app
        .send(
            Method::POST,
            "/v1/audio/transcriptions",
            Some("multipart/form-data; boundary=audio-boundary"),
            Body::from(missing_model),
        )
        .await;
    let message = response.assert_error(StatusCode::NOT_FOUND);
    assert!(message.contains("missing-model"));
    assert!(message.contains("is not installed"));
    let unsupported = multipart_body("audio-boundary", "stub-model", "RIFF-audio-bytes");
    let response = app
        .send(
            Method::POST,
            "/v1/audio/transcriptions",
            Some("multipart/form-data; boundary=audio-boundary"),
            Body::from(unsupported),
        )
        .await;
    let message = response.assert_error(StatusCode::BAD_REQUEST);
    assert!(message.contains("stub-model"));
    assert!(message.contains("does not support task"));
    assert!(message.contains("asr"));
}

#[tokio::test]
async fn structured_endpoints_validate_envelope_and_tasks() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let app = open_runtime_app(temp);
    pull_model(&app, "stub-model").await;
    pull_model(&app, "embedding-model").await;
    let routes = [
        "/v1/embeddings",
        "/v1/rerank",
        "/v1/audio/speech",
        "/v1/decisions",
        "/v1/systemone",
    ];
    for route in routes {
        let response = app
            .send(
                Method::POST,
                route,
                Some("application/json"),
                Body::from("not-json"),
            )
            .await;
        let message = response.assert_error(StatusCode::BAD_REQUEST);
        assert!(message.starts_with("invalid request body: "));
        let response = app.post_json(route, json!([])).await;
        let message = response.assert_error(StatusCode::BAD_REQUEST);
        assert_eq!(message, "request body must be a JSON object");
        let response = app.post_json(route, json!({})).await;
        let message = response.assert_error(StatusCode::BAD_REQUEST);
        assert_eq!(
            message,
            "request body must include a non-empty string `model`"
        );
        let response = app.post_json(route, json!({"model": 1})).await;
        let message = response.assert_error(StatusCode::BAD_REQUEST);
        assert_eq!(
            message,
            "request body must include a non-empty string `model`"
        );
        let response = app.post_json(route, json!({"model": ""})).await;
        let message = response.assert_error(StatusCode::BAD_REQUEST);
        assert_eq!(
            message,
            "request body must include a non-empty string `model`"
        );
        let response = app
            .post_json(route, json!({"model": "missing-model"}))
            .await;
        response.assert_error(StatusCode::NOT_FOUND);
        let response = app.post_json(route, json!({"model": "Bad"})).await;
        response.assert_error(StatusCode::NOT_FOUND);
    }
    let unsupported = [
        ("/v1/embeddings", "stub-model", "embedding"),
        ("/v1/rerank", "stub-model", "rerank"),
        ("/v1/audio/speech", "stub-model", "tts"),
        ("/v1/decisions", "stub-model", "decision"),
        ("/v1/systemone", "stub-model", "decision"),
    ];
    for (route, model, task) in unsupported {
        let response = app.post_json(route, json!({"model": model})).await;
        let message = response.assert_error(StatusCode::BAD_REQUEST);
        assert_eq!(
            message,
            format!("model `{model}` does not support task `{task}`")
        );
    }
    let response = app
        .post_json("/v1/chat/completions", json!({"model": "embedding-model"}))
        .await;
    let message = response.assert_error(StatusCode::BAD_REQUEST);
    assert_eq!(
        message,
        "model `embedding-model` does not support task `chat`"
    );
}

#[tokio::test]
async fn max_in_flight_is_shared_between_chat_and_embeddings() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let registry = setup_runtime_registry_with(&temp, "max_in_flight = 1\n");
    let home = temp.path().join("home");
    preseed_runtime_engine(&home);
    let app = open_app(temp, Some(registry));
    pull_model(&app, "multi-model").await;

    let embed_body = json!({"model": "multi-model", "input": "hello"});
    let payload = serde_json::to_vec(&embed_body).expect("encode embedding body");
    let first = app
        .raw_send(
            Method::POST,
            "/v1/embeddings",
            Some("application/json"),
            Body::from(payload),
        )
        .await;
    assert_eq!(first.status(), StatusCode::OK);
    let chat_body = json!({
        "model": "multi-model",
        "messages": [{"role": "user", "content": "hello"}],
        "stream": false,
    });
    let busy = app
        .post_json("/v1/chat/completions", chat_body.clone())
        .await;
    let message = busy.assert_error(StatusCode::TOO_MANY_REQUESTS);
    assert!(message.contains("busy"));
    drop(first);
    let response = app.post_json("/v1/chat/completions", chat_body).await;
    assert_eq!(response.status, StatusCode::OK);
    let reply = response.json();
    assert_eq!(reply["choices"][0]["message"]["content"], "hi");
    let response = app
        .post("/api/v1/models/multi-model/unload", Body::empty())
        .await;
    assert_eq!(response.status, StatusCode::OK);
}
#[tokio::test]
async fn runtime_error_paths_are_reported_as_json() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let registry = setup_runtime_registry(&temp);
    let app = open_app(temp, Some(registry));

    let invalid_bodies = [
        "not-json",
        "[]",
        "{}",
        "null",
        "{\"model\": 1}",
        "{\"model\": \"\"}",
    ];
    for body in invalid_bodies {
        let response = app
            .send(
                Method::POST,
                "/v1/chat/completions",
                Some("application/json"),
                Body::from(body),
            )
            .await;
        response.assert_error(StatusCode::BAD_REQUEST);
    }
    app.post_json("/v1/chat/completions", json!({"model": "Bad"}))
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.post_json("/v1/chat/completions", json!({"model": "missing-model"}))
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.post("/api/v1/models/missing-model/load", Body::empty())
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.post("/api/v1/models/Bad/load", Body::empty())
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.post("/api/v1/models/..%2Fescape/load", Body::empty())
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.post("/api/v1/models/stub-model/load", Body::empty())
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.post("/api/v1/models/missing-model/unload", Body::empty())
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.post("/api/v1/models/Bad/unload", Body::empty())
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.post("/api/v1/models/..%2Fescape/unload", Body::empty())
        .await
        .assert_error(StatusCode::NOT_FOUND);
    app.post("/api/v1/models/stub-model/unload", Body::empty())
        .await
        .assert_error(StatusCode::NOT_FOUND);
    let response = app.get("/api/v1/ps").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"models": []}));
}

#[tokio::test]
async fn runtime_missing_engine_reports_conflict() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let app = open_runtime_app(temp);
    let response = app
        .post_json("/api/v1/models/pull", json!({"name": "stub-model"}))
        .await;
    assert_eq!(response.status, StatusCode::OK);
    fs::remove_dir_all(app.home.join("packages/engine")).expect("remove installed engine");

    let response = app
        .post("/api/v1/models/stub-model/load", Body::empty())
        .await;
    let message = response.assert_error(StatusCode::CONFLICT);
    assert!(message.contains("mc engine install llama.cpp"));

    let response = app
        .post_json("/v1/chat/completions", json!({"model": "stub-model"}))
        .await;
    let message = response.assert_error(StatusCode::CONFLICT);
    assert!(message.contains("mc engine install llama.cpp"));

    let response = app.get("/api/v1/ps").await;
    assert_eq!(response.json(), json!({"models": []}));
    app.post("/api/v1/models/stub-model/unload", Body::empty())
        .await
        .assert_error(StatusCode::NOT_FOUND);
}

async fn wait_for_process_gone(pid: u64) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if !Path::new(&format!("/proc/{pid}")).exists() {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn idle_timeout_unloads_model_and_next_request_reloads_it() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let registry = setup_runtime_registry_with(&temp, "idle_timeout_secs = 1\n");
    let home = temp.path().join("home");
    preseed_runtime_engine(&home);
    let app = open_app(temp, Some(registry));
    pull_model(&app, "stub-model").await;

    let body = json!({
        "model": "stub-model",
        "messages": [{"role": "user", "content": "hello"}],
        "stream": false,
    });
    let response = app.post_json("/v1/chat/completions", body.clone()).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json()["choices"][0]["message"]["content"], "hi");

    let response = app.get("/api/v1/ps").await;
    assert_eq!(response.status, StatusCode::OK);
    let ps = response.json();
    assert_eq!(ps["models"][0]["name"], "stub-model");
    let pid = ps["models"][0]["pid"].as_u64().expect("loaded pid");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    let mut unloaded = false;
    while tokio::time::Instant::now() < deadline {
        let response = app.get("/api/v1/ps").await;
        assert_eq!(response.status, StatusCode::OK);
        if response.json() == json!({"models": []}) {
            unloaded = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(unloaded, "model was not unloaded after idle timeout");
    assert!(
        wait_for_process_gone(pid).await,
        "stub process {pid} still exists after idle unload"
    );
    assert!(!Path::new(&format!("/proc/{pid}")).exists());

    let response = app.post_json("/v1/chat/completions", body).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json()["choices"][0]["message"]["content"], "hi");

    let response = app.get("/api/v1/ps").await;
    assert_eq!(response.status, StatusCode::OK);
    let ps = response.json();
    assert_eq!(ps["models"].as_array().expect("models").len(), 1);
    assert_eq!(ps["models"][0]["name"], "stub-model");
    let reloaded_pid = ps["models"][0]["pid"].as_u64().expect("reloaded pid");
    assert_ne!(reloaded_pid, pid);
    assert!(Path::new(&format!("/proc/{reloaded_pid}")).exists());

    let response = app
        .post("/api/v1/models/stub-model/unload", Body::empty())
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"unloaded": "stub-model"}));
    let response = app.get("/api/v1/ps").await;
    assert_eq!(response.json(), json!({"models": []}));
    assert!(
        wait_for_process_gone(reloaded_pid).await,
        "reloaded process {reloaded_pid} still exists after manual unload"
    );
}

#[tokio::test]
async fn openai_image_generation_forwards_to_upstream() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let app = open_runtime_app(temp);
    pull_model(&app, "openai-image-model").await;
    let body = json!({
        "model": "openai-image-model",
        "prompt": "a lovely cat",
        "size": "512x512",
    });

    let response = app.post_json("/v1/images/generations", body.clone()).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.content_type(), Some("application/json"));
    assert_eq!(
        response.json(),
        json!({
            "created": 1700000000_u64,
            "output_format": "png",
            "data": [{"b64_json": "c2QtaW1hZ2UtYnl0ZXM"}]
        })
    );

    let encoded = serde_json::to_vec(&body).expect("encode request");
    let response = app
        .post_with_headers(
            "/v1/images/generations",
            &[("prefer", "respond-async")],
            Body::from(encoded),
        )
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert!(response.headers.get(header::LOCATION).is_none());
    assert_eq!(
        response.json()["data"][0]["b64_json"],
        "c2QtaW1hZ2UtYnl0ZXM"
    );

    let response = app
        .post_json(
            "/v1/images/generations",
            json!({"model": "openai-image-model", "size": "512x512"}),
        )
        .await;
    let message = response.assert_error(StatusCode::BAD_REQUEST);
    assert!(message.contains("invalid image request"));

    let response = app.get("/v1/jobs").await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"jobs": []}));

    pull_model(&app, "image-model").await;
    let response = app
        .post_json(
            "/v1/images/generations",
            json!({"model": "image-model", "prompt": "a lovely cat"}),
        )
        .await;
    let message = response.assert_error(StatusCode::CONFLICT);
    assert!(message.contains("task `image_generation` is not supported for model `image-model`"));

    let response = app
        .post_json(
            "/v1/comfyui/images/generations",
            json!({
                "model": "openai-image-model",
                "workflow": {"1": {"class_type": "StubNode", "inputs": {}}},
            }),
        )
        .await;
    let message = response.assert_error(StatusCode::CONFLICT);
    assert!(message.contains("cannot run ComfyUI workflow jobs"));

    let response = app
        .post_json(
            "/v1/sdcpp/images/generations",
            json!({"model": "openai-image-model", "prompt": "a lovely cat"}),
        )
        .await;
    let message = response.assert_error(StatusCode::CONFLICT);
    assert!(message.contains("cannot run sd.cpp native jobs"));

    let response = app
        .post("/api/v1/models/image-model/unload", Body::empty())
        .await;
    assert_eq!(response.status, StatusCode::OK);
    let response = app
        .post("/api/v1/models/openai-image-model/unload", Body::empty())
        .await;
    assert_eq!(response.status, StatusCode::OK);
}

#[tokio::test]
async fn comfyui_video_generation_reports_progress_and_cancels() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let app = open_runtime_app(temp);
    pull_model(&app, "video-model").await;
    let body = json!({
        "model": "video-model",
        "workflow": {"1": {"class_type": "StubNode", "inputs": {}}},
    });

    let response = app
        .post_json("/v1/comfyui/videos/generations", body.clone())
        .await;
    assert_eq!(response.status, StatusCode::ACCEPTED);
    let accepted = response.json();
    let job_id = accepted["id"].as_str().expect("video job id").to_string();
    assert_eq!(accepted["model"], "video-model");
    assert_eq!(accepted["task"], "video_generation");
    let location = response
        .headers
        .get(header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    assert_eq!(location, format!("/v1/jobs/{job_id}"));

    let events = app.get(&format!("/v1/jobs/{job_id}/events")).await;
    assert_eq!(events.status, StatusCode::OK);
    assert_eq!(events.content_type(), Some("text/event-stream"));
    let frames = sse_jobs(&events.body);
    assert!(
        frames.len() >= 2,
        "expected progress snapshots, got {} frames",
        frames.len()
    );
    assert_eq!(frames[0]["id"], job_id);
    assert!(frames[0]["progress"].as_f64().unwrap_or(1.0) < 1.0);
    let progress: Vec<f64> = frames
        .iter()
        .map(|frame| frame["progress"].as_f64().expect("progress"))
        .collect();
    assert!(progress.windows(2).all(|pair| pair[0] <= pair[1]));
    let last = frames.last().expect("final SSE frame");
    assert_eq!(last["status"], "completed");
    assert_eq!(last["progress"], 1.0);
    let files = last["files"].as_array().expect("video files");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["content_type"], "video/mp4");
    let file_uri = files[0]["url"]
        .as_str()
        .expect("video file url")
        .to_string();

    let response = app.get(&file_uri).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.content_type(), Some("video/mp4"));
    let disposition = response
        .headers
        .get(header::CONTENT_DISPOSITION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    assert!(disposition.contains("filename=\"clip.mp4\""));
    assert_eq!(response.body, b"MP4-clip-video-model");

    let response = app.post_json("/v1/comfyui/videos/generations", body).await;
    assert_eq!(response.status, StatusCode::ACCEPTED);
    let cancel_id = response.json()["id"].as_str().expect("job id").to_string();
    let response = app
        .post(&format!("/v1/jobs/{cancel_id}/cancel"), Body::empty())
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json()["status"], "cancelled");
    assert_eq!(response.json()["files"], json!([]));

    let events = app.get(&format!("/v1/jobs/{cancel_id}/events")).await;
    assert_eq!(events.status, StatusCode::OK);
    let frames = sse_jobs(&events.body);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0]["status"], "cancelled");

    tokio::time::sleep(Duration::from_millis(800)).await;
    let response = app.get(&format!("/v1/jobs/{cancel_id}")).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json()["status"], "cancelled");
    assert_eq!(response.json()["files"], json!([]));

    let response = app
        .post("/api/v1/models/video-model/unload", Body::empty())
        .await;
    assert_eq!(response.status, StatusCode::OK);
}

#[tokio::test]
async fn failed_comfyui_job_is_reported_through_job_state() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let app = open_runtime_app(temp);
    pull_model(&app, "fail-image-model").await;
    let response = app
        .post_json(
            "/v1/comfyui/images/generations",
            json!({
                "model": "fail-image-model",
                "workflow": {"1": {"class_type": "StubNode"}},
            }),
        )
        .await;
    assert_eq!(response.status, StatusCode::ACCEPTED);
    let job_id = response.json()["id"].as_str().expect("job id").to_string();

    let events = app.get(&format!("/v1/jobs/{job_id}/events")).await;
    assert_eq!(events.status, StatusCode::OK);
    assert_eq!(events.content_type(), Some("text/event-stream"));
    let frames = sse_jobs(&events.body);
    let last = frames.last().expect("final SSE frame");
    assert_eq!(last["id"], job_id);
    assert_eq!(last["status"], "failed");
    assert!(
        last["error"]
            .as_str()
            .expect("error message")
            .contains("prompt failed")
    );

    let response = app.get(&format!("/v1/jobs/{job_id}")).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json()["status"], "failed");
    assert!(
        response.json()["error"]
            .as_str()
            .expect("job error")
            .contains("prompt failed")
    );

    let response = app.get("/v1/jobs").await;
    assert_eq!(response.status, StatusCode::OK);
    let jobs = response.json();
    let job = jobs["jobs"]
        .as_array()
        .expect("jobs")
        .iter()
        .find(|job| job["id"] == job_id)
        .expect("failed job listed");
    assert_eq!(job["status"], "failed");
    assert!(
        job["error"]
            .as_str()
            .expect("error message")
            .contains("prompt failed")
    );

    let response = app
        .post("/api/v1/models/fail-image-model/unload", Body::empty())
        .await;
    assert_eq!(response.status, StatusCode::OK);
}

#[tokio::test]
async fn generation_validation_errors_and_job_pruning() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let app = open_runtime_app(temp);

    let response = app
        .post_json(
            "/v1/comfyui/images/generations",
            json!({"model": "image-model", "workflow": {}}),
        )
        .await;
    assert_eq!(
        response.assert_error(StatusCode::NOT_FOUND),
        "model `image-model` is not installed"
    );

    pull_model(&app, "image-model").await;
    pull_model(&app, "stub-model").await;

    let response = app
        .post_json(
            "/v1/sdcpp/images/generations",
            json!({"model": "image-model", "prompt": "a lovely cat"}),
        )
        .await;
    let message = response.assert_error(StatusCode::CONFLICT);
    assert!(message.contains("cannot run sd.cpp native jobs"));

    let response = app
        .post_json(
            "/v1/videos/generations",
            json!({"model": "image-model", "workflow": {}}),
        )
        .await;
    assert_eq!(response.assert_error(StatusCode::NOT_FOUND), "not found");

    let response = app
        .post_json(
            "/v1/comfyui/images/generations",
            json!({"model": "stub-model", "workflow": {}}),
        )
        .await;
    let message = response.assert_error(StatusCode::BAD_REQUEST);
    assert!(message.contains("does not support task `image_generation`"));

    let response = app
        .post_json(
            "/v1/comfyui/videos/generations",
            json!({"model": "image-model", "workflow": {}}),
        )
        .await;
    let message = response.assert_error(StatusCode::BAD_REQUEST);
    assert!(message.contains("does not support task `video_generation`"));

    let response = app
        .post_json(
            "/v1/comfyui/images/generations",
            json!({"model": "image-model"}),
        )
        .await;
    assert_eq!(
        response.assert_error(StatusCode::BAD_REQUEST),
        "request body must include a `workflow` object"
    );

    let response = app
        .post_json(
            "/v1/comfyui/images/generations",
            json!({"model": "image-model", "workflow": []}),
        )
        .await;
    assert_eq!(
        response.assert_error(StatusCode::BAD_REQUEST),
        "request body must include a `workflow` object"
    );

    let response = app
        .post_json("/v1/comfyui/images/generations", json!({"workflow": {}}))
        .await;
    assert_eq!(
        response.assert_error(StatusCode::BAD_REQUEST),
        "request body must include a non-empty string `model`"
    );

    let response = app
        .send(
            Method::POST,
            "/v1/comfyui/images/generations",
            Some("application/json"),
            Body::from("[]"),
        )
        .await;
    assert_eq!(
        response.assert_error(StatusCode::BAD_REQUEST),
        "request body must be a JSON object"
    );

    let response = app
        .post_json(
            "/v1/comfyui/images/generations",
            json!({"model": "image-model", "workflow": {"1": {}}}),
        )
        .await;
    assert_eq!(response.status, StatusCode::ACCEPTED);
    let accepted = response.json();
    let job_id = accepted["id"].as_str().expect("job id").to_string();
    assert_eq!(accepted["status"], "queued");
    let events = app.get(&format!("/v1/jobs/{job_id}/events")).await;
    assert_eq!(events.status, StatusCode::OK);
    let frames = sse_jobs(&events.body);
    let last = frames.last().expect("SSE frames");
    assert_eq!(last["status"], "completed");
    assert_eq!(last["progress"], 1.0);

    let response = app.get("/v1/jobs/Bad").await;
    assert_eq!(
        response.assert_error(StatusCode::NOT_FOUND),
        "job not found"
    );
    let response = app.get("/v1/jobs/missing").await;
    let message = response.assert_error(StatusCode::NOT_FOUND);
    assert!(message.contains("missing"));

    let response = app.get(&format!("/v1/jobs/{job_id}/files/abc")).await;
    assert_eq!(
        response.assert_error(StatusCode::NOT_FOUND),
        "file not found"
    );
    let response = app.get(&format!("/v1/jobs/{job_id}/files/9")).await;
    let message = response.assert_error(StatusCode::NOT_FOUND);
    assert!(message.contains("not found"));
    let response = app.get("/v1/jobs/Bad/files/0").await;
    assert_eq!(
        response.assert_error(StatusCode::NOT_FOUND),
        "job not found"
    );
    let response = app.get("/v1/jobs/missing/files/0").await;
    let message = response.assert_error(StatusCode::NOT_FOUND);
    assert!(message.contains("missing"));

    let old_job = json!({
        "id": "old-job",
        "model": "image-model",
        "task": "image_generation",
        "status": "completed",
        "progress": 1.0,
        "created_at": 1,
        "started_at": 1,
        "finished_at": 1,
        "error": null,
        "retention_secs": 1,
        "files": [],
    });
    write_file(
        &app.home.join("jobs/old-job/job.json"),
        &serde_json::to_vec_pretty(&old_job).expect("serialize old job"),
    );
    let response = app.post("/api/v1/prune", Body::empty()).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"removed": ["old-job"]}));
    let response = app.get("/v1/jobs/old-job").await;
    assert_eq!(response.status, StatusCode::NOT_FOUND);

    let forced_job = json!({
        "id": "forced-job",
        "model": "image-model",
        "task": "image_generation",
        "status": "failed",
        "progress": 0.25,
        "created_at": 1,
        "started_at": null,
        "finished_at": null,
        "error": "failed earlier",
        "retention_secs": 3600,
        "files": [],
    });
    write_file(
        &app.home.join("jobs/forced-job/job.json"),
        &serde_json::to_vec_pretty(&forced_job).expect("serialize forced job"),
    );
    let response = app
        .post_json("/api/v1/prune", json!({"older_than_secs": 1}))
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"removed": ["forced-job"]}));
    let response = app
        .post_json("/api/v1/prune", json!({"older_than_secs": 0}))
        .await;
    assert_eq!(
        response.assert_error(StatusCode::BAD_REQUEST),
        "older_than_secs must be greater than 0"
    );
    let response = app.post_json("/api/v1/prune", json!({"days": 1})).await;
    let message = response.assert_error(StatusCode::BAD_REQUEST);
    assert!(message.contains("invalid request body"));

    let response = app.get("/v1/jobs").await;
    assert_eq!(response.status, StatusCode::OK);
    let jobs = response.json();
    assert_eq!(jobs["jobs"].as_array().expect("jobs").len(), 1);
    assert_eq!(jobs["jobs"][0]["id"], job_id);

    let response = app
        .post("/api/v1/models/image-model/unload", Body::empty())
        .await;
    assert_eq!(response.status, StatusCode::OK);
}

#[tokio::test]
async fn sdcpp_generation_jobs_report_progress_and_artifacts() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let app = open_runtime_app(temp);
    pull_model(&app, "sdcpp-image-model").await;
    pull_model(&app, "sdcpp-video-model").await;

    let response = app
        .post_json(
            "/v1/sdcpp/images/generations",
            json!({
                "model": "sdcpp-image-model",
                "prompt": "a lovely cat",
                "width": 512,
                "height": 512,
            }),
        )
        .await;
    assert_eq!(response.status, StatusCode::ACCEPTED);
    let accepted = response.json();
    let job_id = accepted["id"].as_str().expect("job id").to_string();
    assert_eq!(accepted["model"], "sdcpp-image-model");
    assert_eq!(accepted["task"], "image_generation");
    assert_eq!(accepted["status"], "queued");
    let location = response
        .headers
        .get(header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    assert_eq!(location, format!("/v1/jobs/{job_id}"));

    let events = app.get(&format!("/v1/jobs/{job_id}/events")).await;
    assert_eq!(events.status, StatusCode::OK);
    assert_eq!(events.content_type(), Some("text/event-stream"));
    let frames = sse_jobs(&events.body);
    let last = frames.last().expect("final SSE frame");
    assert_eq!(last["status"], "completed");
    assert_eq!(last["progress"], 1.0);
    let files = last["files"].as_array().expect("image files");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["filename"], "image-0.png");
    assert_eq!(files[0]["content_type"], "image/png");
    assert_eq!(files[0]["size"], 14);
    assert_eq!(files[0]["sha256"].as_str().expect("sha256").len(), 64);
    let file_uri = files[0]["url"].as_str().expect("file url").to_string();
    let response = app.get(&file_uri).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.content_type(), Some("image/png"));
    let disposition = response
        .headers
        .get(header::CONTENT_DISPOSITION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    assert!(disposition.contains("filename=\"image-0.png\""));
    assert_eq!(response.body, b"sd-image-bytes");

    let response = app
        .post_json(
            "/v1/sdcpp/videos/generations",
            json!({"model": "sdcpp-image-model", "prompt": "a walking cat"}),
        )
        .await;
    let message = response.assert_error(StatusCode::BAD_REQUEST);
    assert!(message.contains("does not support task `video_generation`"));

    let video_body = json!({
        "model": "sdcpp-video-model",
        "prompt": "a walking cat",
        "video_frames": 33,
    });
    let response = app
        .post_json("/v1/sdcpp/videos/generations", video_body.clone())
        .await;
    assert_eq!(response.status, StatusCode::ACCEPTED);
    let accepted = response.json();
    let video_id = accepted["id"].as_str().expect("video job id").to_string();
    assert_eq!(accepted["task"], "video_generation");
    assert_eq!(accepted["status"], "queued");
    let location = response
        .headers
        .get(header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    assert_eq!(location, format!("/v1/jobs/{video_id}"));

    let events = app.get(&format!("/v1/jobs/{video_id}/events")).await;
    assert_eq!(events.status, StatusCode::OK);
    let frames = sse_jobs(&events.body);
    assert!(
        frames.len() >= 2,
        "expected progress snapshots, got {} frames",
        frames.len()
    );
    let progress: Vec<f64> = frames
        .iter()
        .map(|frame| frame["progress"].as_f64().expect("progress"))
        .collect();
    assert!(progress.windows(2).all(|pair| pair[0] <= pair[1]));
    assert!(
        progress.iter().any(|value| (value - 0.45).abs() < 1e-9),
        "expected sd.cpp sampling progress hint in {progress:?}"
    );
    let last = frames.last().expect("final SSE frame");
    assert_eq!(last["status"], "completed");
    assert_eq!(last["progress"], 1.0);
    let files = last["files"].as_array().expect("video files");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["filename"], "video-0.webm");
    assert_eq!(files[0]["content_type"], "video/webm");
    assert_eq!(files[0]["size"], 14);
    let file_uri = files[0]["url"].as_str().expect("file url").to_string();
    let response = app.get(&file_uri).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.content_type(), Some("video/webm"));
    let disposition = response
        .headers
        .get(header::CONTENT_DISPOSITION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    assert!(disposition.contains("filename=\"video-0.webm\""));
    assert_eq!(response.body, b"sd-video-bytes");

    let response = app
        .post_json("/v1/sdcpp/videos/generations", video_body)
        .await;
    assert_eq!(response.status, StatusCode::ACCEPTED);
    let cancel_id = response.json()["id"].as_str().expect("job id").to_string();
    let response = app
        .post(&format!("/v1/jobs/{cancel_id}/cancel"), Body::empty())
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json()["status"], "cancelled");
    assert_eq!(response.json()["files"], json!([]));

    let events = app.get(&format!("/v1/jobs/{cancel_id}/events")).await;
    assert_eq!(events.status, StatusCode::OK);
    let frames = sse_jobs(&events.body);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0]["status"], "cancelled");

    tokio::time::sleep(Duration::from_millis(800)).await;
    let response = app.get(&format!("/v1/jobs/{cancel_id}")).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json()["status"], "cancelled");
    assert_eq!(response.json()["files"], json!([]));

    pull_model(&app, "fail-sdcpp-model").await;
    let response = app
        .post_json(
            "/v1/sdcpp/images/generations",
            json!({"model": "fail-sdcpp-model", "prompt": "a doomed cat"}),
        )
        .await;
    assert_eq!(response.status, StatusCode::ACCEPTED);
    let failed_id = response.json()["id"].as_str().expect("job id").to_string();
    let events = app.get(&format!("/v1/jobs/{failed_id}/events")).await;
    assert_eq!(events.status, StatusCode::OK);
    let frames = sse_jobs(&events.body);
    let last = frames.last().expect("final SSE frame");
    assert_eq!(last["status"], "failed");
    assert!(
        last["error"]
            .as_str()
            .expect("error message")
            .contains("sd.cpp generation failed")
    );
    let response = app.get(&format!("/v1/jobs/{failed_id}")).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json()["status"], "failed");

    for model in ["sdcpp-image-model", "sdcpp-video-model", "fail-sdcpp-model"] {
        let response = app
            .post(&format!("/api/v1/models/{model}/unload"), Body::empty())
            .await;
        assert_eq!(response.status, StatusCode::OK);
    }
}
