use std::collections::BTreeMap;
use std::net::TcpListener;
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use mc_core::engine::EngineDefinition;
use mc_engines::CommandInput;
use mc_engines::build_command;
use nix::sys::signal::Signal;
use nix::sys::signal::kill;
use nix::unistd::Pid;
use reqwest::Client;
use thiserror::Error;
use tokio::process::Child;
use tokio::sync::Mutex;
use tokio::time::Instant;
use tokio::time::sleep;
use tokio::time::timeout;

const HOST: &str = "127.0.0.1";
const DEFAULT_READY_TIMEOUT_SECS: u64 = 60;
const DEFAULT_SHUTDOWN_GRACE_SECS: u64 = 10;
const READY_POLL_INTERVAL: Duration = Duration::from_millis(100);
const PROBE_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone)]
pub struct LoadRequest {
    pub model: String,
    pub engine: EngineDefinition,
    pub engine_config: BTreeMap<String, toml::Value>,
    pub engine_bin: PathBuf,
    pub model_primary: PathBuf,
    pub logs_dir: PathBuf,
    pub port: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub model: String,
    pub pid: u32,
    pub port: u16,
}

#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error("engine for model `{model}` is not loaded")]
    NotLoaded { model: String },
    #[error("engine command for model `{model}` is invalid: {message}")]
    Command { model: String, message: String },
    #[error("failed to start engine process for model `{model}`: {message}")]
    Spawn { model: String, message: String },
    #[error("engine process for model `{model}` exited before becoming ready")]
    Exited { model: String },
    #[error("engine for model `{model}` did not become ready within {timeout_secs} seconds")]
    ReadyTimeout { model: String, timeout_secs: u64 },
    #[error("engine request for model `{model}` failed: {message}")]
    Upstream { model: String, message: String },
    #[error("engine runtime error: {message}")]
    Io { message: String },
}

struct EngineProcess {
    child: Child,
    info: ProcessInfo,
    shutdown_grace_secs: u64,
}

#[derive(Default)]
struct RuntimeState {
    processes: BTreeMap<String, EngineProcess>,
}

pub struct Runtime {
    state: Mutex<RuntimeState>,
    client: Client,
}

impl Runtime {
    pub fn new() -> Result<Self, RuntimeError> {
        let client = Client::builder()
            .no_proxy()
            .build()
            .map_err(|error| RuntimeError::Io {
                message: format!("failed to build HTTP client: {error}"),
            })?;
        Ok(Self {
            state: Mutex::new(RuntimeState::default()),
            client,
        })
    }

    pub async fn load(&self, request: LoadRequest) -> Result<ProcessInfo, RuntimeError> {
        let LoadRequest {
            model,
            engine,
            engine_config,
            engine_bin,
            model_primary,
            logs_dir,
            port: requested_port,
        } = request;
        let mut state = self.state.lock().await;
        if let Some(process) = state.processes.get_mut(&model) {
            let alive = is_running(process);
            let info = process.info.clone();
            if alive {
                return Ok(info);
            }
        }
        state.processes.remove(&model);
        let port = select_port(requested_port)?;
        let command = build_command(&CommandInput {
            engine: &engine,
            config: &engine_config,
            engine_bin: &engine_bin,
            model_primary: &model_primary,
            model_name: &model,
            host: HOST,
            port,
        })
        .map_err(|error| RuntimeError::Command {
            model: model.clone(),
            message: error.to_string(),
        })?;
        let ready_path = engine.lifecycle.ready_path.as_deref();
        let ready_timeout_secs = engine
            .lifecycle
            .ready_timeout_secs
            .unwrap_or(DEFAULT_READY_TIMEOUT_SECS);
        let shutdown_grace_secs = engine
            .lifecycle
            .shutdown_grace_secs
            .unwrap_or(DEFAULT_SHUTDOWN_GRACE_SECS);
        let log_path = logs_dir.join(format!("{model}.log"));
        let (stdout, stderr) = open_log_streams(&logs_dir, &log_path, &model).await?;
        let mut spawn_command = tokio::process::Command::new(&command.program);
        spawn_command
            .args(&command.args)
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr)
            .kill_on_drop(true);
        let mut child = spawn_command.spawn().map_err(|error| RuntimeError::Spawn {
            model: model.clone(),
            message: error.to_string(),
        })?;
        let Some(pid) = child.id() else {
            return Err(RuntimeError::Spawn {
                model,
                message: "engine process did not provide a process id".to_string(),
            });
        };
        wait_until_ready(
            &self.client,
            &mut child,
            &model,
            port,
            ready_path,
            ready_timeout_secs,
        )
        .await?;
        let info = ProcessInfo {
            model: model.clone(),
            pid,
            port,
        };
        state.processes.insert(
            model,
            EngineProcess {
                child,
                info: info.clone(),
                shutdown_grace_secs,
            },
        );
        Ok(info)
    }

    pub async fn list(&self) -> Vec<ProcessInfo> {
        let mut state = self.state.lock().await;
        state.processes.retain(|_, process| is_running(process));
        state
            .processes
            .values()
            .map(|process| process.info.clone())
            .collect()
    }

    pub async fn unload(&self, model: &str) -> Result<(), RuntimeError> {
        let mut state = self.state.lock().await;
        let Some(process) = state.processes.remove(model) else {
            return Err(RuntimeError::NotLoaded {
                model: model.to_string(),
            });
        };
        stop_process(process).await;
        Ok(())
    }

    pub async fn shutdown(&self) {
        let processes: Vec<EngineProcess> = {
            let mut state = self.state.lock().await;
            let processes = std::mem::take(&mut state.processes);
            processes.into_values().collect()
        };
        for process in processes {
            stop_process(process).await;
        }
    }

    pub async fn chat(
        &self,
        model: &str,
        body: &serde_json::Value,
    ) -> Result<reqwest::Response, RuntimeError> {
        let port = {
            let mut state = self.state.lock().await;
            let Some(process) = state.processes.get_mut(model) else {
                return Err(RuntimeError::NotLoaded {
                    model: model.to_string(),
                });
            };
            let alive = is_running(process);
            let port = process.info.port;
            if !alive {
                state.processes.remove(model);
                return Err(RuntimeError::NotLoaded {
                    model: model.to_string(),
                });
            }
            port
        };
        if !body.is_object() {
            return Err(RuntimeError::Upstream {
                model: model.to_string(),
                message: "request body must be a JSON object".to_string(),
            });
        }
        let response = self
            .client
            .post(chat_url(port))
            .json(body)
            .send()
            .await
            .map_err(|error| RuntimeError::Upstream {
                model: model.to_string(),
                message: error.to_string(),
            })?;
        Ok(response)
    }
}

fn select_port(requested: Option<u16>) -> Result<u16, RuntimeError> {
    if let Some(port) = requested {
        return Ok(port);
    }
    let listener = TcpListener::bind((HOST, 0)).map_err(|error| RuntimeError::Io {
        message: format!("failed to allocate a local port: {error}"),
    })?;
    let port = listener
        .local_addr()
        .map_err(|error| RuntimeError::Io {
            message: format!("failed to read the allocated local port: {error}"),
        })?
        .port();
    if port == 0 {
        return Err(RuntimeError::Io {
            message: "allocated local port is zero".to_string(),
        });
    }
    Ok(port)
}

async fn open_log_streams(
    logs_dir: &Path,
    log_path: &Path,
    model: &str,
) -> Result<(Stdio, Stdio), RuntimeError> {
    tokio::fs::create_dir_all(logs_dir)
        .await
        .map_err(|error| RuntimeError::Io {
            message: format!("failed to create engine log directory for model `{model}`: {error}"),
        })?;
    let file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .await
        .map_err(|error| RuntimeError::Io {
            message: format!("failed to open engine log for model `{model}`: {error}"),
        })?;
    let standard = file.into_std().await;
    let stderr = standard.try_clone().map_err(|error| RuntimeError::Io {
        message: format!("failed to clone engine log handle for model `{model}`: {error}"),
    })?;
    Ok((Stdio::from(standard), Stdio::from(stderr)))
}

async fn wait_until_ready(
    client: &Client,
    child: &mut Child,
    model: &str,
    port: u16,
    ready_path: Option<&str>,
    timeout_secs: u64,
) -> Result<(), RuntimeError> {
    let started = Instant::now();
    let total = Duration::from_secs(timeout_secs);
    loop {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return Err(RuntimeError::Exited {
                model: model.to_string(),
            });
        }
        let remaining = total.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            terminate_child(child).await;
            return Err(RuntimeError::ReadyTimeout {
                model: model.to_string(),
                timeout_secs,
            });
        }
        let limit = std::cmp::min(PROBE_TIMEOUT, remaining);
        let ready = match ready_path {
            Some(path) => probe_http(client, &probe_url(port, path), limit).await,
            None => probe_tcp(port, limit).await,
        };
        if ready {
            return Ok(());
        }
        let remaining = total.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            terminate_child(child).await;
            return Err(RuntimeError::ReadyTimeout {
                model: model.to_string(),
                timeout_secs,
            });
        }
        sleep(std::cmp::min(READY_POLL_INTERVAL, remaining)).await;
    }
}

fn probe_url(port: u16, path: &str) -> String {
    format!("http://{HOST}:{port}{path}")
}

async fn probe_http(client: &Client, url: &str, limit: Duration) -> bool {
    match timeout(limit, client.get(url).send()).await {
        Ok(Ok(response)) => response.status().is_success(),
        _ => false,
    }
}

async fn probe_tcp(port: u16, limit: Duration) -> bool {
    matches!(
        timeout(limit, tokio::net::TcpStream::connect((HOST, port))).await,
        Ok(Ok(_))
    )
}

async fn terminate_child(child: &mut Child) {
    let _ = child.start_kill();
    let _ = child.wait().await;
}

fn is_running(process: &mut EngineProcess) -> bool {
    matches!(process.child.try_wait(), Ok(None))
}

async fn stop_process(mut process: EngineProcess) {
    let _ = kill(Pid::from_raw(process.info.pid as i32), Signal::SIGTERM);
    let grace = Duration::from_secs(process.shutdown_grace_secs);
    let exited = matches!(timeout(grace, process.child.wait()).await, Ok(Ok(_)));
    if !exited {
        let _ = process.child.start_kill();
        let _ = process.child.wait().await;
    }
}

fn chat_url(port: u16) -> String {
    format!("http://{HOST}:{port}/v1/chat/completions")
}

#[cfg(test)]
mod tests {
    use super::chat_url;
    use super::probe_url;
    use super::select_port;

    #[test]
    fn probe_url_targets_loopback_engine_port() {
        assert_eq!(probe_url(8080, "/health"), "http://127.0.0.1:8080/health");
        assert_eq!(
            probe_url(9000, "/v1/health?verbose=1"),
            "http://127.0.0.1:9000/v1/health?verbose=1"
        );
    }

    #[test]
    fn chat_url_targets_chat_completions() {
        assert_eq!(chat_url(8080), "http://127.0.0.1:8080/v1/chat/completions");
    }

    #[test]
    fn select_port_prefers_requested_and_allocates_free_port() {
        assert_eq!(select_port(Some(12345)).unwrap(), 12345);
        assert!(select_port(None).unwrap() > 0);
    }
}
