use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use mc_sources::registry;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "mc", version, disable_help_subcommand = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Serve(ServeArgs),
    Source(SourceArgs),
}

#[derive(Subcommand)]
enum SourceCommand {
    Lint(LintArgs),
}

#[derive(Args)]
struct SourceArgs {
    #[command(subcommand)]
    command: SourceCommand,
}

#[derive(Args)]
struct ServeArgs {
    #[arg(long, value_name = "IP", default_value = "127.0.0.1")]
    host: IpAddr,
    #[arg(long, default_value_t = 11434)]
    port: u16,
}

#[derive(Args)]
struct LintArgs {
    #[arg(default_value = ".")]
    path: PathBuf,
    #[arg(long)]
    json: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Serve(args) => serve_command(args).await,
        Command::Source(args) => source_command(args),
    }
}

fn source_command(args: SourceArgs) -> ExitCode {
    let SourceCommand::Lint(args) = args.command;
    lint_command(args)
}

async fn serve_command(args: ServeArgs) -> ExitCode {
    if !args.host.is_loopback() {
        eprintln!(
            "error: refusing to bind non-loopback address {}: authentication is not implemented",
            args.host
        );
        return ExitCode::FAILURE;
    }
    let bind_addr = SocketAddr::new(args.host, args.port);
    let listener = match tokio::net::TcpListener::bind(bind_addr).await {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("error: failed to bind {bind_addr}: {err}");
            return ExitCode::FAILURE;
        }
    };
    let addr = match listener.local_addr() {
        Ok(addr) => addr,
        Err(err) => {
            eprintln!("error: failed to determine listening address: {err}");
            return ExitCode::FAILURE;
        }
    };
    {
        let mut stdout = std::io::stdout();
        if let Err(err) = writeln!(stdout, "listening on http://{addr}") {
            eprintln!("error: failed to write listening address: {err}");
            return ExitCode::FAILURE;
        }
        if let Err(err) = stdout.flush() {
            eprintln!("error: failed to flush listening address: {err}");
            return ExitCode::FAILURE;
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
    match mc_api::serve(listener).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: server failed: {err}");
            ExitCode::FAILURE
        }
    }
}

fn lint_command(args: LintArgs) -> ExitCode {
    let report = registry::lint_registry(&args.path);
    let exit_code = if report.passed() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    };
    if args.json {
        return match serde_json::to_string_pretty(&report) {
            Ok(output) => {
                println!("{output}");
                exit_code
            }
            Err(err) => {
                eprintln!("error: failed to serialize lint report: {err}");
                ExitCode::FAILURE
            }
        };
    }
    println!(
        "models: {}, engines: {}, engine packages: {}, driver packages: {}",
        report.counts.models,
        report.counts.engines,
        report.counts.engine_packages,
        report.counts.driver_packages
    );
    for diagnostic in &report.diagnostics {
        let label = match &diagnostic.severity {
            registry::Severity::Error => "error",
            registry::Severity::Warning => "warning",
        };
        println!("{label}: {}: {}", diagnostic.path, diagnostic.message);
    }
    let warnings = report.warning_count();
    if report.passed() {
        println!("lint passed ({warnings} warnings)");
    } else {
        println!(
            "lint failed ({} errors, {warnings} warnings)",
            report.error_count()
        );
    }
    exit_code
}
