//! Unified `clap` CLI surface for Palex (`palex <cmd> [--json] [--profile <DIR>]`,
//! `palex mcp`, and GUI fallback with optional `--send <paths...>`).

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use serde_json::{Value, json};

use crate::ai_core::{
    AppResult, ClipboardAddArgs, ClipboardClearUnpinnedArgs, ClipboardDeleteArgs,
    ClipboardListArgs, ClipboardPinArgs, DebugBundleArgs, EvalArgs, PalexCore, QuicklinkAddArgs,
    QuicklinkRemoveArgs, SearchArgs, SettingsUpdateArgs, Source, TailLogsArgs,
};
use crate::logging::init_logging;

/// Palex desktop launcher, clipboard manager, CLI, and MCP server.
#[derive(Parser)]
#[command(
    name = "palex",
    version,
    about = "Palex low-memory cross-platform command palette, clipboard manager, CLI, and MCP server"
)]
pub struct Cli {
    /// Emit a single machine-readable JSON envelope on stdout.
    #[arg(long, global = true)]
    pub json: bool,

    /// Isolated data/config/logs directory (tests and agents must not touch real user data).
    #[arg(long, global = true, env = "PALEX_PROFILE")]
    pub profile: Option<PathBuf>,

    /// Queue local file paths for Quick Send when launching or activating the desktop GUI.
    #[arg(long, num_args = 1..)]
    pub send: Vec<PathBuf>,

    #[command(subcommand)]
    pub cmd: Option<Cmd>,
}

#[derive(Subcommand)]
pub enum Cmd {
    /// Run read-only self-diagnostics with remediation hints.
    Doctor,
    /// Print a read-only runtime state snapshot (redacted config, clipboard, runtime, last error).
    Status,
    /// Tail structured JSONL log lines from the active profile.
    Logs(TailLogsArgs),
    /// Package redacted logs, config, doctor, status, and version info into a ZIP archive.
    DebugBundle(DebugBundleArgs),
    /// Search commands, offline evaluator, quicklinks, and clipboard history.
    Search(SearchArgs),
    /// Evaluate arithmetic, currency, units, timestamps, radix, or color expressions offline.
    Eval(EvalArgs),
    /// Query and manage profile clipboard history.
    #[command(subcommand)]
    Clipboard(ClipboardCmd),
    /// Inspect or update non-secret profile settings.
    #[command(subcommand)]
    Settings(SettingsCmd),
    /// Query and manage web quicklinks.
    #[command(subcommand)]
    Quicklinks(QuicklinksCmd),
    /// Inspect validated SSH hosts from ~/.ssh/config.
    #[command(subcommand)]
    Ssh(SshCmd),
    /// Inspect built-in providers and Tier 2 external plugin manifests.
    #[command(subcommand)]
    Extensions(ExtensionsCmd),
    /// Query GitHub Releases update status.
    #[command(subcommand)]
    Update(UpdateCmd),
    #[cfg(feature = "mcp")]
    /// Serve the official MCP server over stdio (stdout is reserved for JSON-RPC frames).
    Mcp {
        /// Print a ready-to-paste MCP client configuration snippet and exit.
        #[arg(long)]
        print_config: bool,
    },
}

#[derive(Subcommand)]
pub enum ClipboardCmd {
    /// List clipboard entries.
    List(ClipboardListArgs),
    /// Add plain UTF-8 text to clipboard history.
    Add(ClipboardAddArgs),
    /// Toggle pinned state on a clipboard entry.
    Pin(ClipboardPinArgs),
    /// Delete a single clipboard entry (requires --confirm unless --dry-run).
    Delete(ClipboardDeleteArgs),
    /// Clear all unpinned clipboard entries (requires --confirm unless --dry-run).
    ClearUnpinned(ClipboardClearUnpinnedArgs),
}

#[derive(Subcommand)]
pub enum SettingsCmd {
    /// Print redacted profile settings.
    Get,
    /// Update safe non-secret profile settings.
    Set(SettingsUpdateArgs),
}

#[derive(Subcommand)]
pub enum QuicklinksCmd {
    /// List configured web quicklinks.
    List,
    /// Add a web quicklink.
    Add(QuicklinkAddArgs),
    /// Remove a web quicklink (requires --confirm unless --dry-run).
    Remove(QuicklinkRemoveArgs),
}

#[derive(Subcommand)]
pub enum SshCmd {
    /// List validated SSH host aliases.
    List,
}

#[derive(Subcommand)]
pub enum ExtensionsCmd {
    /// List built-in and external extensions.
    List,
}

#[derive(Subcommand)]
pub enum UpdateCmd {
    /// Check GitHub Releases for a newer version.
    Check,
}

/// Decides whether a Windows GUI-subsystem binary should attach to its parent console
/// (`AttachConsole(ATTACH_PARENT_PROCESS)`) before parsing CLI arguments.
///
/// Returns `false` for normal GUI launches, `--apply-update` helpers, and stdio `mcp`
/// sessions (whose stdio pipes belong exclusively to the MCP client).
pub fn should_attach_parent_console<I>(args: I) -> bool
where
    I: IntoIterator<Item = String>,
{
    let items: Vec<String> = args.into_iter().skip(1).collect();
    if items.is_empty() {
        return false;
    }
    if items.iter().any(|a| a == "--apply-update") {
        return false;
    }

    let mut idx = 0usize;
    let mut first_positional: Option<&str> = None;
    let mut saw_help_or_version = false;
    let mut saw_print_config = false;
    let mut saw_send = false;

    while idx < items.len() {
        let arg = items[idx].as_str();
        match arg {
            "-h" | "--help" | "-V" | "--version" => {
                saw_help_or_version = true;
            }
            "--print-config" => {
                saw_print_config = true;
            }
            "--json" => {}
            "--profile" => {
                idx += 1;
            }
            "--send" => {
                saw_send = true;
                break;
            }
            a if a.starts_with("--profile=") => {}
            a if a.starts_with('-') => {
                // Unknown flag: let clap print usage error to parent console.
                return true;
            }
            positional => {
                if first_positional.is_none() {
                    first_positional = Some(positional);
                }
            }
        }
        idx += 1;
    }

    if saw_help_or_version {
        return true;
    }
    if saw_send && first_positional.is_none() {
        return false;
    }
    match first_positional {
        None => false,
        Some("mcp") => saw_print_config,
        Some(_) => true,
    }
}

/// Emits a single JSON envelope on stdout (`--json`) or human-readable output/stderr error.
pub fn emit(json_mode: bool, result: AppResult) -> ExitCode {
    match result {
        Ok(data) => {
            let out: Value = if json_mode {
                json!({ "ok": true, "data": data })
            } else {
                data
            };
            let _ = writeln!(
                std::io::stdout(),
                "{}",
                serde_json::to_string_pretty(&out).unwrap_or_default()
            );
            let _ = std::io::stdout().flush();
            ExitCode::SUCCESS
        }
        Err(err) => {
            if json_mode {
                let _ = writeln!(std::io::stdout(), "{}", err.to_json());
                let _ = std::io::stdout().flush();
            } else {
                let _ = writeln!(
                    std::io::stderr(),
                    "error [{}]: {}\nhint: {}",
                    err.code,
                    err.message,
                    err.hint
                );
            }
            ExitCode::from(1)
        }
    }
}

/// Dispatches a parsed headless CLI or MCP subcommand without initializing Tauri or GUI windows.
pub fn run_headless_command(cli: Cli) -> ExitCode {
    let Some(cmd) = cli.cmd else {
        return ExitCode::SUCCESS;
    };

    #[cfg(feature = "mcp")]
    if let Cmd::Mcp { print_config: true } = &cmd {
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("palex"));
        let cfg = json!({
            "mcpServers": {
                "palex": {
                    "command": exe.display().to_string(),
                    "args": ["mcp"]
                }
            }
        });
        let _ = writeln!(
            std::io::stdout(),
            "{}",
            serde_json::to_string_pretty(&cfg).unwrap_or_default()
        );
        let _ = std::io::stdout().flush();
        return ExitCode::SUCCESS;
    }

    let core = match PalexCore::open(cli.profile.as_deref()) {
        Ok(core) => Arc::new(core),
        Err(err) => return emit(cli.json, Err(err)),
    };

    let log_guard = init_logging(core.log_dir());

    let code = match cmd {
        Cmd::Doctor => emit(cli.json, core.doctor()),
        Cmd::Status => emit(cli.json, core.status()),
        Cmd::Logs(req) => emit(cli.json, core.tail_logs(&req)),
        Cmd::DebugBundle(req) => emit(cli.json, core.create_debug_bundle(&req, Source::Cli)),
        Cmd::Search(req) => emit(cli.json, core.search(&req)),
        Cmd::Eval(req) => emit(cli.json, core.eval_expression(&req)),
        Cmd::Clipboard(sub) => match sub {
            ClipboardCmd::List(req) => emit(cli.json, core.list_clipboard(&req)),
            ClipboardCmd::Add(req) => emit(cli.json, core.add_clipboard_text(&req, Source::Cli)),
            ClipboardCmd::Pin(req) => emit(cli.json, core.toggle_pin_clip(&req, Source::Cli)),
            ClipboardCmd::Delete(req) => emit(cli.json, core.delete_clip(&req, Source::Cli)),
            ClipboardCmd::ClearUnpinned(req) => {
                emit(cli.json, core.clear_unpinned_clips(&req, Source::Cli))
            }
        },
        Cmd::Settings(sub) => match sub {
            SettingsCmd::Get => emit(cli.json, core.get_settings()),
            SettingsCmd::Set(req) => emit(cli.json, core.update_settings(&req, Source::Cli)),
        },
        Cmd::Quicklinks(sub) => match sub {
            QuicklinksCmd::List => emit(cli.json, core.list_quicklinks()),
            QuicklinksCmd::Add(req) => emit(cli.json, core.add_quicklink(&req, Source::Cli)),
            QuicklinksCmd::Remove(req) => {
                emit(cli.json, core.remove_quicklink(&req, Source::Cli))
            }
        },
        Cmd::Ssh(SshCmd::List) => emit(cli.json, core.list_ssh_hosts()),
        Cmd::Extensions(ExtensionsCmd::List) => emit(cli.json, core.list_extensions()),
        Cmd::Update(UpdateCmd::Check) => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build();
            match rt {
                Ok(rt) => emit(cli.json, rt.block_on(core.check_updates())),
                Err(err) => emit(
                    cli.json,
                    Err(crate::ai_core::AppError::new(
                        "INTERNAL",
                        format!("failed to initialize async runtime: {err}"),
                        "Retry or capture diagnostics with `palex debug-bundle`.",
                    )),
                ),
            }
        }
        #[cfg(feature = "mcp")]
        Cmd::Mcp {
            print_config: false,
        } => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build();
            match rt {
                Ok(rt) => match rt.block_on(crate::mcp::serve(Arc::clone(&core))) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(err) => {
                        tracing::error!(error = %err, "mcp server failed");
                        ExitCode::from(1)
                    }
                },
                Err(err) => {
                    tracing::error!(error = %err, "failed to initialize tokio runtime for mcp");
                    ExitCode::from(1)
                }
            }
        }
        #[cfg(feature = "mcp")]
        Cmd::Mcp { print_config: true } => ExitCode::SUCCESS,
    };

    // Drop the non-blocking log worker guard explicitly so buffered audit JSONL lines
    // flush completely to disk before the CLI process exits.
    drop(log_guard);
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_console_attachment_skips_gui_apply_update_and_stdio_mcp() {
        assert!(!should_attach_parent_console(["palex".into()]));
        assert!(!should_attach_parent_console([
            "palex".into(),
            "--profile".into(),
            "/tmp/p".into(),
        ]));
        assert!(!should_attach_parent_console([
            "palex".into(),
            "--send".into(),
            "/tmp/a.txt".into(),
        ]));
        assert!(!should_attach_parent_console([
            "palex".into(),
            "--apply-update".into(),
            "--plan".into(),
            "/tmp/plan.json".into(),
        ]));
        assert!(!should_attach_parent_console([
            "palex".into(),
            "--profile".into(),
            "/tmp/p".into(),
            "mcp".into(),
        ]));
        assert!(should_attach_parent_console([
            "palex".into(),
            "mcp".into(),
            "--print-config".into(),
        ]));
        assert!(should_attach_parent_console([
            "palex".into(),
            "--json".into(),
            "doctor".into(),
        ]));
        assert!(should_attach_parent_console([
            "palex".into(),
            "--help".into(),
        ]));
    }
}
