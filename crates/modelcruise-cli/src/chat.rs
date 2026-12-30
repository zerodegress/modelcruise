use std::io::Write;
use std::process::ExitCode;

use futures_util::StreamExt;
use reqwest::Url;
use serde_json::Value;

use crate::client::ApiClient;
use crate::fail;
use crate::terminal_safe_multiline;

pub(crate) async fn run(name: &str, prompt: Option<&str>) -> ExitCode {
    match run_inner(name, prompt).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => fail(message),
    }
}

async fn run_inner(name: &str, prompt: Option<&str>) -> Result<(), String> {
    let client = ApiClient::new()?;
    let url = client.url(&["v1", "chat", "completions"])?;
    match prompt {
        Some(prompt) => prompt_once(&client, &url, name, prompt).await,
        None => repl(&client, &url, name).await,
    }
}

async fn prompt_once(
    client: &ApiClient,
    url: &Url,
    name: &str,
    prompt: &str,
) -> Result<(), String> {
    let body = chat_body(name, prompt, false);
    let response = client.post_json(url, &body).await?;
    let content = response
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str);
    let mut stdout = std::io::stdout();
    if let Some(content) = content {
        write_stdout(&mut stdout, terminal_safe_multiline(content).as_bytes())?;
    }
    write_stdout(&mut stdout, b"\n")?;
    flush_stdout(&mut stdout)
}

async fn repl(client: &ApiClient, url: &Url, name: &str) -> Result<(), String> {
    while let Some(line) = read_stdin_line()? {
        if line.is_empty() {
            continue;
        }
        let body = chat_body(name, &line, true);
        let response = client.post_stream(url, &body).await?;
        stream_sse(response, url).await?;
        let mut stdout = std::io::stdout();
        write_stdout(&mut stdout, b"\n")?;
        flush_stdout(&mut stdout)?;
    }
    Ok(())
}

fn read_stdin_line() -> Result<Option<String>, String> {
    let mut line = String::new();
    let read = std::io::stdin()
        .read_line(&mut line)
        .map_err(|err| format!("failed to read stdin: {err}"))?;
    if read == 0 {
        return Ok(None);
    }
    let trimmed = line.trim_end_matches('\n').trim_end_matches('\r');
    Ok(Some(trimmed.to_string()))
}

fn chat_body(name: &str, prompt: &str, stream: bool) -> Value {
    serde_json::json!({
        "model": name,
        "messages": [{"role": "user", "content": prompt}],
        "stream": stream,
    })
}

async fn stream_sse(response: reqwest::Response, url: &Url) -> Result<(), String> {
    let mut stream = response.bytes_stream();
    let mut buffer = Vec::new();
    let mut done = false;
    'read: while let Some(chunk) = stream.next().await {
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
            let line =
                std::str::from_utf8(&line).map_err(|err| format!("invalid SSE stream: {err}"))?;
            if handle_sse_line(line)? {
                done = true;
                break 'read;
            }
        }
    }
    if !done && !buffer.is_empty() {
        if buffer.last() == Some(&b'\r') {
            buffer.pop();
        }
        if !buffer.is_empty() {
            let line =
                std::str::from_utf8(&buffer).map_err(|err| format!("invalid SSE stream: {err}"))?;
            let _ = handle_sse_line(line)?;
        }
    }
    Ok(())
}

fn handle_sse_line(line: &str) -> Result<bool, String> {
    let Some(rest) = line.strip_prefix("data:") else {
        return Ok(false);
    };
    let payload = rest.trim();
    if payload == "[DONE]" {
        return Ok(true);
    }
    if payload.is_empty() {
        return Ok(false);
    }
    let event: Value =
        serde_json::from_str(payload).map_err(|err| format!("invalid SSE data: {err}"))?;
    if let Some(content) = event
        .pointer("/choices/0/delta/content")
        .and_then(Value::as_str)
    {
        let mut stdout = std::io::stdout();
        write_stdout(&mut stdout, terminal_safe_multiline(content).as_bytes())?;
        flush_stdout(&mut stdout)?;
    }
    Ok(false)
}

fn write_stdout(stdout: &mut std::io::Stdout, bytes: &[u8]) -> Result<(), String> {
    stdout
        .write_all(bytes)
        .map_err(|err| format!("failed to write stdout: {err}"))
}

fn flush_stdout(stdout: &mut std::io::Stdout) -> Result<(), String> {
    stdout
        .flush()
        .map_err(|err| format!("failed to flush stdout: {err}"))
}
