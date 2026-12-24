// Prevents an extra console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::process::ExitCode;

use clap::Parser;

#[cfg(target_os = "windows")]
fn attach_parent_console_if_needed() {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // SAFETY: Best-effort console attachment for CLI subcommands under windows_subsystem="windows".
    // Never invoked for GUI launches or stdio MCP sessions.
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[cfg(not(target_os = "windows"))]
fn attach_parent_console_if_needed() {}

fn main() -> ExitCode {
    // 1. Intercept detached self-update apply helper BEFORE GUI, WebView, or single-instance locks.
    if let Some(plan_path) = palex_lib::updater::parse_apply_update_plan_arg(std::env::args()) {
        return palex_lib::updater::run_apply_update_helper(&plan_path);
    }

    // 2. On Windows GUI-subsystem release builds, attach parent console strictly for CLI subcommands
    // (never for GUI launches or stdio `palex mcp` whose stdin/stdout pipes belong to the MCP client).
    if palex_lib::cli::should_attach_parent_console(std::env::args()) {
        attach_parent_console_if_needed();
    }

    // 3. Parse CLI before initializing Tauri so headless CLI/MCP never create windows or locks.
    let cli = palex_lib::cli::Cli::parse();
    if cli.cmd.is_some() {
        return palex_lib::cli::run_headless_command(cli);
    }

    // 4. Desktop GUI entry point (honors --profile and --send).
    palex_lib::run_with_profile(cli.profile, cli.send);
    ExitCode::SUCCESS
}
