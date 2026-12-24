// Prevents an extra console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::process::ExitCode;

fn main() -> ExitCode {
    // Intercept detached self-update apply helper BEFORE GUI, WebView, or single-instance locks.
    if let Some(plan_path) = palex_lib::updater::parse_apply_update_plan_arg(std::env::args()) {
        return palex_lib::updater::run_apply_update_helper(&plan_path);
    }

    palex_lib::run();
    ExitCode::SUCCESS
}
