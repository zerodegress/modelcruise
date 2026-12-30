use std::path::Path;
use std::process::ExitCode;

use modelcruise_sources::registry;

use crate::fail;
use crate::terminal_safe;

pub(crate) fn run(path: &Path, json_output: bool) -> ExitCode {
    let report = registry::lint_registry(path);
    let exit_code = if report.passed() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    };
    if json_output {
        return match serde_json::to_string_pretty(&report) {
            Ok(output) => {
                println!("{output}");
                exit_code
            }
            Err(err) => fail(format!("failed to serialize lint report: {err}")),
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
        println!(
            "{}",
            terminal_safe(&format!(
                "{label}: {}: {}",
                diagnostic.path, diagnostic.message
            ))
        );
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
