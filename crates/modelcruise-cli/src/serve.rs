use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use modelcruise_app::{Service, ServiceOptions};
use tracing_subscriber::EnvFilter;

use crate::fail;

pub(crate) async fn run(host: IpAddr, port: u16, registry: Option<PathBuf>) -> ExitCode {
    if !host.is_loopback() {
        return fail(format!(
            "refusing to bind non-loopback address {host}: authentication is not implemented"
        ));
    }
    let local_registry = resolve_registry(registry);
    let options = ServiceOptions {
        home: None,
        local_registry,
        ..Default::default()
    };
    let service = match Service::open(options) {
        Ok(service) => service,
        Err(err) => return fail(err),
    };
    let bind_addr = SocketAddr::new(host, port);
    let listener = match tokio::net::TcpListener::bind(bind_addr).await {
        Ok(listener) => listener,
        Err(err) => return fail(format!("failed to bind {bind_addr}: {err}")),
    };
    let addr = match listener.local_addr() {
        Ok(addr) => addr,
        Err(err) => return fail(format!("failed to determine listening address: {err}")),
    };
    {
        let mut stdout = std::io::stdout();
        if let Err(err) = writeln!(stdout, "listening on http://{addr}") {
            return fail(format!("failed to write listening address: {err}"));
        }
        if let Err(err) = stdout.flush() {
            return fail(format!("failed to flush listening address: {err}"));
        }
    }
    let filter = match EnvFilter::try_from_default_env() {
        Ok(filter) => filter,
        Err(_) => EnvFilter::new("info"),
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
    tracing::info!(%addr, "serving ModelCruise API");
    match modelcruise_api::serve(listener, Arc::new(service)).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => fail(format!("server failed: {err}")),
    }
}

fn resolve_registry(explicit: Option<PathBuf>) -> Option<PathBuf> {
    if explicit.is_some() {
        return explicit;
    }
    if let Some(value) = std::env::var_os("MC_REGISTRY")
        && !value.is_empty()
    {
        return Some(PathBuf::from(value));
    }
    let cwd = std::env::current_dir().ok()?;
    if cwd.join("registry.toml").is_file() {
        Some(cwd)
    } else {
        None
    }
}
