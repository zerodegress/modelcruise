mod chat;
mod client;
mod commands;
mod lint;
mod serve;

use std::net::IpAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};

pub(crate) fn fail(message: impl std::fmt::Display) -> ExitCode {
    eprintln!("error: {message}");
    ExitCode::FAILURE
}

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
    Engine(EngineArgs),
    Pull(PullArgs),
    Create(CreateArgs),
    List(ListArgs),
    Show(ShowArgs),
    Rm(RmArgs),
    Load(LoadArgs),
    Unload(UnloadArgs),
    Ps(PsArgs),
    Run(RunArgs),
}

#[derive(Args)]
struct ServeArgs {
    #[arg(long, value_name = "IP", default_value = "127.0.0.1")]
    host: IpAddr,
    #[arg(long, default_value_t = 11434)]
    port: u16,
    #[arg(long, value_name = "PATH")]
    registry: Option<PathBuf>,
}

#[derive(Args)]
struct SourceArgs {
    #[command(subcommand)]
    command: SourceCommand,
}

#[derive(Subcommand)]
enum SourceCommand {
    Add(SourceAddArgs),
    List(SourceListArgs),
    Update(SourceUpdateArgs),
    Remove(SourceRemoveArgs),
    Lint(LintArgs),
}

#[derive(Args)]
struct SourceAddArgs {
    id: String,
    git: String,
    #[arg(long = "ref", value_name = "REF")]
    git_ref: Option<String>,
    #[arg(long, value_name = "ROOT")]
    root: Option<String>,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct SourceListArgs {
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct SourceUpdateArgs {
    id: Option<String>,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct SourceRemoveArgs {
    id: String,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct LintArgs {
    #[arg(default_value = ".")]
    path: PathBuf,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct EngineArgs {
    #[command(subcommand)]
    command: EngineCommand,
}

#[derive(Subcommand)]
enum EngineCommand {
    Install(EngineInstallArgs),
    List(EngineListArgs),
}

#[derive(Args)]
struct EngineInstallArgs {
    name: String,
    #[arg(long, value_name = "V")]
    variant: Option<String>,
    #[arg(long = "engine-version", value_name = "REQ")]
    engine_version: Option<String>,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct EngineListArgs {
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct PullArgs {
    name: String,
    #[arg(long)]
    json: bool,
    #[arg(long)]
    dry_run: bool,
}

#[derive(Args)]
struct CreateArgs {
    #[arg(short = 'f', value_name = "PATH")]
    file: PathBuf,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct ListArgs {
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct ShowArgs {
    name: String,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct RmArgs {
    name: String,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct LoadArgs {
    name: String,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct UnloadArgs {
    name: String,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct PsArgs {
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct RunArgs {
    name: String,
    #[arg(long, value_name = "TEXT")]
    prompt: Option<String>,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Serve(args) => serve::run(args.host, args.port, args.registry).await,
        Command::Source(args) => source_command(args).await,
        Command::Engine(args) => engine_command(args).await,
        Command::Pull(args) => commands::pull(&args.name, args.dry_run, args.json).await,
        Command::Create(args) => commands::create(&args.file, args.json).await,
        Command::List(args) => commands::list_models(args.json).await,
        Command::Show(args) => commands::show_model(&args.name, args.json).await,
        Command::Rm(args) => commands::remove_model(&args.name, args.json).await,
        Command::Load(args) => commands::load_model(&args.name, args.json).await,
        Command::Unload(args) => commands::unload_model(&args.name, args.json).await,
        Command::Ps(args) => commands::ps(args.json).await,
        Command::Run(args) => chat::run(&args.name, args.prompt.as_deref()).await,
    }
}

async fn source_command(args: SourceArgs) -> ExitCode {
    match args.command {
        SourceCommand::Add(args) => {
            commands::source_add(
                &args.id,
                &args.git,
                args.git_ref.as_deref(),
                args.root.as_deref(),
                args.json,
            )
            .await
        }
        SourceCommand::List(args) => commands::source_list(args.json).await,
        SourceCommand::Update(args) => commands::source_update(args.id.as_deref(), args.json).await,
        SourceCommand::Remove(args) => commands::source_remove(&args.id, args.json).await,
        SourceCommand::Lint(args) => lint::run(&args.path, args.json),
    }
}

async fn engine_command(args: EngineArgs) -> ExitCode {
    match args.command {
        EngineCommand::Install(args) => {
            commands::engine_install(
                &args.name,
                args.variant.as_deref(),
                args.engine_version.as_deref(),
                args.json,
            )
            .await
        }
        EngineCommand::List(args) => commands::engine_list(args.json).await,
    }
}
