//! Official `rmcp` stdio MCP server surface: thin adapter over [`PalexCore`].
//!
//! Stdout is strictly reserved for newline-delimited JSON-RPC protocol frames.

#![cfg(feature = "mcp")]

use std::sync::Arc;

use rmcp::{
    ErrorData as McpError, ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, Implementation, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
    transport::stdio,
};
use serde_json::json;

use crate::ai_core::{
    AppResult, ClipboardAddArgs, ClipboardClearUnpinnedArgs, ClipboardDeleteArgs,
    ClipboardListArgs, ClipboardPinArgs, DebugBundleArgs, EvalArgs, PalexCore, QuicklinkAddArgs,
    QuicklinkRemoveArgs, SearchArgs, SettingsUpdateArgs, Source, TailLogsArgs,
};

fn wrap(result: AppResult) -> Result<CallToolResult, McpError> {
    Ok(match result {
        Ok(data) => CallToolResult::structured(json!({ "ok": true, "data": data })),
        // Domain errors are returned as tool results (`isError: true`) carrying the
        // structured `{ok:false, error:{code, message, hint}}` envelope so agents can recover.
        Err(err) => CallToolResult::structured_error(err.to_json()),
    })
}

/// Palex MCP server exposing read-only diagnostics, launcher queries, and guarded mutations.
#[derive(Clone)]
pub struct PalexMcp {
    core: Arc<PalexCore>,
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl PalexMcp {
    pub fn new(core: Arc<PalexCore>) -> Self {
        Self {
            core,
            tool_router: Self::tool_router(),
        }
    }

    /// Run read-only self-diagnostics (profile, storage, settings, permissions, updater) with remediation hints.
    #[tool(annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true))]
    async fn doctor(&self) -> Result<CallToolResult, McpError> {
        wrap(self.core.doctor())
    }

    /// Return a read-only runtime state snapshot (version, profile, redacted config, clipboard counts, runtime state, last error).
    #[tool(annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true))]
    async fn status(&self) -> Result<CallToolResult, McpError> {
        wrap(self.core.status())
    }

    /// Return parsed and redacted recent JSONL log lines from the active profile.
    #[tool(annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true))]
    async fn tail_logs(
        &self,
        Parameters(req): Parameters<TailLogsArgs>,
    ) -> Result<CallToolResult, McpError> {
        wrap(self.core.tail_logs(&req))
    }

    /// Create a redacted diagnostic ZIP bundle containing version, doctor, status, redacted settings, and logs.
    #[tool(annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = true))]
    async fn create_debug_bundle(
        &self,
        Parameters(req): Parameters<DebugBundleArgs>,
    ) -> Result<CallToolResult, McpError> {
        wrap(self.core.create_debug_bundle(&req, Source::Mcp))
    }

    /// Search built-in commands, offline evaluator, quicklinks, and clipboard history headlessly.
    #[tool(annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true))]
    async fn search_palette(
        &self,
        Parameters(req): Parameters<SearchArgs>,
    ) -> Result<CallToolResult, McpError> {
        wrap(self.core.search(&req))
    }

    /// Evaluate an expression offline (arithmetic, currency baseline, units, timestamps, radix, colors).
    #[tool(annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true))]
    async fn eval_expression(
        &self,
        Parameters(req): Parameters<EvalArgs>,
    ) -> Result<CallToolResult, McpError> {
        wrap(self.core.eval_expression(&req))
    }

    /// List clipboard history entries from the profile SQLite database (reads private user clipboard data).
    #[tool(annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true))]
    async fn list_clipboard(
        &self,
        Parameters(req): Parameters<ClipboardListArgs>,
    ) -> Result<CallToolResult, McpError> {
        wrap(self.core.list_clipboard(&req))
    }

    /// Add plain UTF-8 text to the profile clipboard history database. Supports dry_run=true to preview without writing.
    #[tool(annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false))]
    async fn add_clipboard_text(
        &self,
        Parameters(req): Parameters<ClipboardAddArgs>,
    ) -> Result<CallToolResult, McpError> {
        wrap(self.core.add_clipboard_text(&req, Source::Mcp))
    }

    /// Toggle the pinned state of a clipboard entry by ID. Supports dry_run=true to preview.
    #[tool(annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false))]
    async fn toggle_pin_clip(
        &self,
        Parameters(req): Parameters<ClipboardPinArgs>,
    ) -> Result<CallToolResult, McpError> {
        wrap(self.core.toggle_pin_clip(&req, Source::Mcp))
    }

    /// Delete a single clipboard entry by ID. Destructive: requires confirm=true (or dry_run=true to preview).
    #[tool(annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false))]
    async fn delete_clip(
        &self,
        Parameters(req): Parameters<ClipboardDeleteArgs>,
    ) -> Result<CallToolResult, McpError> {
        wrap(self.core.delete_clip(&req, Source::Mcp))
    }

    /// Clear all unpinned clipboard history entries while preserving pinned items. Destructive: requires confirm=true (or dry_run=true to preview).
    #[tool(annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false))]
    async fn clear_unpinned_clips(
        &self,
        Parameters(req): Parameters<ClipboardClearUnpinnedArgs>,
    ) -> Result<CallToolResult, McpError> {
        wrap(self.core.clear_unpinned_clips(&req, Source::Mcp))
    }

    /// Return redacted non-secret settings for the active profile.
    #[tool(annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true))]
    async fn get_settings(&self) -> Result<CallToolResult, McpError> {
        wrap(self.core.get_settings())
    }

    /// Update safe non-secret settings (theme, locale, hotkey, update check, clipboard limits). Supports dry_run=true.
    #[tool(annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = true))]
    async fn update_settings(
        &self,
        Parameters(req): Parameters<SettingsUpdateArgs>,
    ) -> Result<CallToolResult, McpError> {
        wrap(self.core.update_settings(&req, Source::Mcp))
    }

    /// List configured web quicklinks.
    #[tool(annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true))]
    async fn list_quicklinks(&self) -> Result<CallToolResult, McpError> {
        wrap(self.core.list_quicklinks())
    }

    /// Add a web quicklink template. Supports dry_run=true to preview without writing.
    #[tool(annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false))]
    async fn add_quicklink(
        &self,
        Parameters(req): Parameters<QuicklinkAddArgs>,
    ) -> Result<CallToolResult, McpError> {
        wrap(self.core.add_quicklink(&req, Source::Mcp))
    }

    /// Remove a web quicklink by keyword. Destructive: requires confirm=true (or dry_run=true to preview).
    #[tool(annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false))]
    async fn remove_quicklink(
        &self,
        Parameters(req): Parameters<QuicklinkRemoveArgs>,
    ) -> Result<CallToolResult, McpError> {
        wrap(self.core.remove_quicklink(&req, Source::Mcp))
    }

    /// List validated SSH host aliases parsed from ~/.ssh/config (read-only).
    #[tool(annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true))]
    async fn list_ssh_hosts(&self) -> Result<CallToolResult, McpError> {
        wrap(self.core.list_ssh_hosts())
    }

    /// List built-in providers and discovered Tier 2 external plugin manifests without spawning subprocesses.
    #[tool(annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true))]
    async fn list_extensions(&self) -> Result<CallToolResult, McpError> {
        wrap(self.core.list_extensions())
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for PalexMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                env!("CARGO_PKG_NAME"),
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(
                "Call doctor first when something fails. Mutating tools accept dry_run=true to \
                 preview changes, and destructive tools (delete_clip, clear_unpinned_clips, \
                 remove_quicklink) require confirm=true. Domain errors return \
                 {ok:false,error:{code,message,hint}}; follow hint to recover.",
            )
    }
}

/// Serves Palex MCP over stdio until the client closes stdin.
pub async fn serve(core: Arc<PalexCore>) -> anyhow::Result<()> {
    let service = PalexMcp::new(core).serve(stdio()).await?;
    service.waiting().await?;
    Ok(())
}
