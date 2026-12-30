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
    eprintln!("error: {}", terminal_safe(&message.to_string()));
    ExitCode::FAILURE
}

pub(crate) fn terminal_safe(input: &str) -> String {
    input
        .chars()
        .map(|ch| if ch.is_control() { '?' } else { ch })
        .collect()
}

pub(crate) fn terminal_safe_multiline(input: &str) -> String {
    input
        .chars()
        .map(|ch| {
            if ch == '\n' || ch == '\t' || !ch.is_control() {
                ch
            } else {
                '?'
            }
        })
        .collect()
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
    Driver(DriverArgs),
    Package(PackageArgs),
    Pull(PullArgs),
    Create(CreateArgs),
    List(ListArgs),
    Show(ShowArgs),
    Rm(RmArgs),
    Load(LoadArgs),
    Unload(UnloadArgs),
    Ps(PsArgs),
    Jobs(JobsArgs),
    Prune(PruneArgs),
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
    Show(EngineShowArgs),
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
struct EngineShowArgs {
    name: String,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct DriverArgs {
    #[command(subcommand)]
    command: DriverCommand,
}

#[derive(Subcommand)]
enum DriverCommand {
    Install(DriverInstallArgs),
    List(DriverListArgs),
    Show(DriverShowArgs),
}

#[derive(Args)]
struct DriverInstallArgs {
    name: String,
    #[arg(long = "version", value_name = "REQ")]
    driver_version: Option<String>,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct DriverListArgs {
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct DriverShowArgs {
    name: String,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct PackageArgs {
    #[command(subcommand)]
    command: PackageCommand,
}

#[derive(Subcommand)]
enum PackageCommand {
    List(PackageListArgs),
    Remove(PackageRemoveArgs),
}

#[derive(Args)]
struct PackageListArgs {
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct PackageRemoveArgs {
    kind: String,
    name: String,
    version: String,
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
struct JobsArgs {
    #[command(subcommand)]
    command: JobsCommand,
}

#[derive(Subcommand)]
enum JobsCommand {
    List(JobsListArgs),
    Show(JobsShowArgs),
    Follow(JobsFollowArgs),
    Cancel(JobsCancelArgs),
}

#[derive(Args)]
struct JobsListArgs {
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct JobsShowArgs {
    id: String,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct JobsFollowArgs {
    id: String,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct JobsCancelArgs {
    id: String,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct PruneArgs {
    #[arg(long, value_name = "SECS")]
    older_than: Option<u64>,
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
        Command::Driver(args) => driver_command(args).await,
        Command::Package(args) => package_command(args).await,
        Command::Pull(args) => commands::pull(&args.name, args.dry_run, args.json).await,
        Command::Create(args) => commands::create(&args.file, args.json).await,
        Command::List(args) => commands::list_models(args.json).await,
        Command::Show(args) => commands::show_model(&args.name, args.json).await,
        Command::Rm(args) => commands::remove_model(&args.name, args.json).await,
        Command::Load(args) => commands::load_model(&args.name, args.json).await,
        Command::Unload(args) => commands::unload_model(&args.name, args.json).await,
        Command::Ps(args) => commands::ps(args.json).await,
        Command::Jobs(args) => jobs_command(args).await,
        Command::Prune(args) => commands::prune(args.older_than, args.json).await,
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
        EngineCommand::Show(args) => commands::engine_show(&args.name, args.json).await,
    }
}

async fn driver_command(args: DriverArgs) -> ExitCode {
    match args.command {
        DriverCommand::Install(args) => {
            commands::driver_install(&args.name, args.driver_version.as_deref(), args.json).await
        }
        DriverCommand::List(args) => commands::driver_list(args.json).await,
        DriverCommand::Show(args) => commands::driver_show(&args.name, args.json).await,
    }
}

async fn package_command(args: PackageArgs) -> ExitCode {
    match args.command {
        PackageCommand::List(args) => commands::package_list(args.json).await,
        PackageCommand::Remove(args) => {
            commands::package_remove(&args.kind, &args.name, &args.version, args.json).await
        }
    }
}

async fn jobs_command(args: JobsArgs) -> ExitCode {
    match args.command {
        JobsCommand::List(args) => commands::jobs_list(args.json).await,
        JobsCommand::Show(args) => commands::jobs_show(&args.id, args.json).await,
        JobsCommand::Follow(args) => commands::jobs_follow(&args.id, args.json).await,
        JobsCommand::Cancel(args) => commands::jobs_cancel(&args.id, args.json).await,
    }
}

#[cfg(test)]
mod tests {
    use super::{terminal_safe, terminal_safe_multiline};

    #[test]
    fn terminal_safe_replaces_control_characters_preserving_unicode() {
        assert_eq!(
            terminal_safe("plain caf\u{e9} \u{4e2d}\u{6587}"),
            "plain caf\u{e9} \u{4e2d}\u{6587}"
        );
        assert_eq!(
            terminal_safe("a\u{1b}]52;c;x\u{7}b\tc\nd"),
            "a?]52;c;x?b?c?d"
        );
        assert_eq!(terminal_safe("del\u{7f}c1\u{9b}"), "del?c1?");
    }

    #[test]
    fn terminal_safe_multiline_keeps_newlines_and_tabs() {
        assert_eq!(
            terminal_safe_multiline("line1\n\tline2\u{1b}[31m\u{7}\u{9b}\r"),
            "line1\n\tline2?[31m???"
        );
        assert_eq!(
            terminal_safe_multiline("caf\u{e9}\u{4e2d}"),
            "caf\u{e9}\u{4e2d}"
        );
    }
}
