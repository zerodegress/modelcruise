use reqwest::Url;
use serde_json::Value;

const DEFAULT_SERVER: &str = "http://127.0.0.1:11434";

pub(crate) struct ApiClient {
    base: String,
    http: reqwest::Client,
}

impl ApiClient {
    pub(crate) fn new() -> Result<Self, String> {
        let base = server_base();
        let http = reqwest::Client::builder()
            .build()
            .map_err(|err| format!("failed to create HTTP client for {base}: {err}"))?;
        Ok(Self { base, http })
    }

    pub(crate) fn url(&self, segments: &[&str]) -> Result<Url, String> {
        let mut url = Url::parse(&format!("{}/", self.base))
            .map_err(|err| format!("invalid server URL '{}': {err}", self.base))?;
        {
            let mut path = url
                .path_segments_mut()
                .map_err(|_| format!("invalid server URL '{}'", self.base))?;
            for segment in segments {
                path.push(segment);
            }
        }
        Ok(url)
    }

    pub(crate) async fn get_json(&self, url: &Url) -> Result<Value, String> {
        let response = self
            .http
            .get(url.clone())
            .send()
            .await
            .map_err(|err| request_error(url, &err))?;
        read_json(response, url).await
    }

    pub(crate) async fn post_json(&self, url: &Url, body: &Value) -> Result<Value, String> {
        let response = self
            .http
            .post(url.clone())
            .json(body)
            .send()
            .await
            .map_err(|err| request_error(url, &err))?;
        read_json(response, url).await
    }

    pub(crate) async fn post_empty(&self, url: &Url) -> Result<Value, String> {
        let response = self
            .http
            .post(url.clone())
            .send()
            .await
            .map_err(|err| request_error(url, &err))?;
        read_json(response, url).await
    }

    pub(crate) async fn post_raw(&self, url: &Url, body: String) -> Result<Value, String> {
        let response = self
            .http
            .post(url.clone())
            .header(reqwest::header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .body(body)
            .send()
            .await
            .map_err(|err| request_error(url, &err))?;
        read_json(response, url).await
    }

    pub(crate) async fn delete_json(&self, url: &Url) -> Result<Value, String> {
        let response = self
            .http
            .delete(url.clone())
            .send()
            .await
            .map_err(|err| request_error(url, &err))?;
        read_json(response, url).await
    }

    pub(crate) async fn get_stream(&self, url: &Url) -> Result<reqwest::Response, String> {
        let response = self
            .http
            .get(url.clone())
            .send()
            .await
            .map_err(|err| request_error(url, &err))?;
        ensure_success(response).await
    }

    pub(crate) async fn post_stream(
        &self,
        url: &Url,
        body: &Value,
    ) -> Result<reqwest::Response, String> {
        let response = self
            .http
            .post(url.clone())
            .json(body)
            .send()
            .await
            .map_err(|err| request_error(url, &err))?;
        ensure_success(response).await
    }
}

async fn read_json(response: reqwest::Response, url: &Url) -> Result<Value, String> {
    let response = ensure_success(response).await?;
    let text = response
        .text()
        .await
        .map_err(|err| format!("failed to read response from {url}: {err}"))?;
    serde_json::from_str(&text).map_err(|err| format!("invalid JSON response from {url}: {err}"))
}

async fn ensure_success(response: reqwest::Response) -> Result<reqwest::Response, String> {
    if response.status().is_success() {
        return Ok(response);
    }
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    Err(error_message(status, &body))
}

fn error_message(status: reqwest::StatusCode, body: &str) -> String {
    if let Ok(value) = serde_json::from_str::<Value>(body)
        && let Some(message) = value.get("error").and_then(Value::as_str)
        && !message.is_empty()
    {
        return message.to_string();
    }
    let text = body.trim();
    if !text.is_empty() {
        return text.to_string();
    }
    format!("HTTP {status}")
}

fn request_error(url: &Url, error: &reqwest::Error) -> String {
    format!("request to {url} failed: {error}")
}

fn server_base() -> String {
    let raw = match std::env::var_os("MC_SERVER") {
        Some(value) if !value.is_empty() => value.to_string_lossy().into_owned(),
        _ => DEFAULT_SERVER.to_string(),
    };
    raw.trim_end_matches('/').to_string()
}
