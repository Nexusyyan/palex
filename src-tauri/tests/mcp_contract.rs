//! MCP contract test: spawns the real `palex` binary in an isolated `--profile`
//! and speaks newline-delimited JSON-RPC over stdio like an AI agent client.
#![cfg(feature = "mcp")]

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

fn temp_profile(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "palex-mcp-contract-{tag}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn mcp_initialize_lists_tools_and_executes_read_mutate_and_guarded_destructive_calls() {
    let profile = temp_profile("stdio");
    let mut child = Command::new(env!("CARGO_BIN_EXE_palex"))
        .env_remove("PALEX_PROFILE")
        .env_remove("PALEX_DATA_DIR")
        .args(["--profile", profile.to_str().unwrap(), "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn palex mcp");

    let mut stdin = child.stdin.take().expect("stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));

    let mut send = |msg: Value| {
        writeln!(stdin, "{msg}").expect("write json-rpc");
        stdin.flush().expect("flush stdin");
    };
    let mut recv = || -> Value {
        let mut line = String::new();
        let n = stdout.read_line(&mut line).expect("read stdout line");
        assert!(n > 0, "MCP server closed stdout unexpectedly");
        serde_json::from_str(&line)
            .unwrap_or_else(|err| panic!("stdout must carry ONLY JSON-RPC frames ({err}): {line:?}"))
    };

    // 1. Initialize handshake: verify serverInfo + instructions.
    send(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "palex-contract-test", "version": "1.0.0" }
        }
    }));
    let init = recv();
    assert_eq!(init["result"]["serverInfo"]["name"], "palex", "{init}");
    assert_eq!(
        init["result"]["serverInfo"]["version"],
        env!("CARGO_PKG_VERSION"),
        "{init}"
    );
    let instructions = init["result"]["instructions"]
        .as_str()
        .expect("MCP server instructions");
    assert!(instructions.contains("doctor"));
    assert!(instructions.contains("confirm"));

    send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));

    // 2. tools/list: verify full tool roster, honest annotations, and dry_run/confirm schemas.
    send(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }));
    let list = recv();
    let tools = list["result"]["tools"]
        .as_array()
        .expect("tools array");
    let names: Vec<&str> = tools
        .iter()
        .map(|t| t["name"].as_str().expect("tool name"))
        .collect();

    for expected in [
        "doctor",
        "status",
        "tail_logs",
        "create_debug_bundle",
        "search_palette",
        "eval_expression",
        "list_clipboard",
        "add_clipboard_text",
        "toggle_pin_clip",
        "delete_clip",
        "clear_unpinned_clips",
        "get_settings",
        "update_settings",
        "list_quicklinks",
        "add_quicklink",
        "remove_quicklink",
        "list_ssh_hosts",
        "list_extensions",
    ] {
        assert!(names.contains(&expected), "missing MCP tool '{expected}': {names:?}");
    }

    let find_tool = |name: &str| {
        tools
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("tool '{name}' not found"))
    };
    assert_eq!(find_tool("doctor")["annotations"]["readOnlyHint"], true);
    assert_eq!(find_tool("status")["annotations"]["readOnlyHint"], true);
    assert_eq!(find_tool("add_clipboard_text")["annotations"]["readOnlyHint"], false);
    assert_eq!(find_tool("add_clipboard_text")["annotations"]["destructiveHint"], false);
    assert!(find_tool("add_clipboard_text")["inputSchema"]["properties"]["dry_run"].is_object());
    assert_eq!(find_tool("delete_clip")["annotations"]["readOnlyHint"], false);
    assert_eq!(find_tool("delete_clip")["annotations"]["destructiveHint"], true);
    assert!(find_tool("delete_clip")["inputSchema"]["properties"]["confirm"].is_object());
    assert_eq!(find_tool("clear_unpinned_clips")["annotations"]["destructiveHint"], true);
    assert_eq!(find_tool("remove_quicklink")["annotations"]["destructiveHint"], true);

    // 3. Read-only calls: doctor, status, eval_expression, list_extensions, list_ssh_hosts, get_settings.
    send(json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": { "name": "doctor", "arguments": {} }
    }));
    let doc = recv();
    assert_eq!(doc["result"]["structuredContent"]["ok"], true, "{doc}");
    assert_eq!(doc["result"]["structuredContent"]["data"]["healthy"], true);

    send(json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": { "name": "status", "arguments": {} }
    }));
    let st = recv();
    assert_eq!(st["result"]["structuredContent"]["ok"], true, "{st}");
    assert_eq!(st["result"]["structuredContent"]["data"]["isolated"], true);

    send(json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "tools/call",
        "params": { "name": "eval_expression", "arguments": { "expression": "100 usd to cny" } }
    }));
    let ev = recv();
    assert_eq!(ev["result"]["structuredContent"]["ok"], true, "{ev}");
    assert_eq!(ev["result"]["structuredContent"]["data"]["kind"], "currency");

    // 4. dry_run mutation does not persist.
    send(json!({
        "jsonrpc": "2.0",
        "id": 6,
        "method": "tools/call",
        "params": {
            "name": "add_clipboard_text",
            "arguments": { "text": "mcp-preview", "dry_run": true }
        }
    }));
    let dry = recv();
    assert_eq!(dry["result"]["structuredContent"]["ok"], true, "{dry}");
    assert_eq!(dry["result"]["structuredContent"]["data"]["dry_run"], true);

    send(json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/call",
        "params": { "name": "list_clipboard", "arguments": {} }
    }));
    assert_eq!(recv()["result"]["structuredContent"]["data"]["count"], 0);

    // 5. Real clipboard write, pin, search, confirm-gated delete.
    send(json!({
        "jsonrpc": "2.0",
        "id": 8,
        "method": "tools/call",
        "params": {
            "name": "add_clipboard_text",
            "arguments": { "text": "hello from mcp" }
        }
    }));
    let added = recv();
    assert_eq!(added["result"]["structuredContent"]["ok"], true, "{added}");
    let clip_id = added["result"]["structuredContent"]["data"]["id"]
        .as_str()
        .expect("clip id")
        .to_string();

    send(json!({
        "jsonrpc": "2.0",
        "id": 9,
        "method": "tools/call",
        "params": { "name": "toggle_pin_clip", "arguments": { "id": clip_id } }
    }));
    assert_eq!(recv()["result"]["structuredContent"]["data"]["pinned"], true);

    send(json!({
        "jsonrpc": "2.0",
        "id": 10,
        "method": "tools/call",
        "params": { "name": "search_palette", "arguments": { "query": "hello from mcp" } }
    }));
    let searched = recv();
    assert_eq!(searched["result"]["structuredContent"]["ok"], true);
    assert!(searched["result"]["structuredContent"]["data"]["count"].as_u64().unwrap_or(0) >= 1);

    // Destructive delete without confirm=true -> structured domain error (isError=true, CONFIRMATION_REQUIRED).
    send(json!({
        "jsonrpc": "2.0",
        "id": 11,
        "method": "tools/call",
        "params": { "name": "delete_clip", "arguments": { "id": clip_id } }
    }));
    let denied = recv();
    assert_eq!(denied["result"]["isError"], true, "{denied}");
    assert_eq!(
        denied["result"]["structuredContent"]["error"]["code"],
        "CONFIRMATION_REQUIRED"
    );
    assert!(denied["result"]["structuredContent"]["error"]["hint"].is_string());

    // Confirmed delete succeeds.
    send(json!({
        "jsonrpc": "2.0",
        "id": 12,
        "method": "tools/call",
        "params": {
            "name": "delete_clip",
            "arguments": { "id": clip_id, "confirm": true }
        }
    }));
    assert_eq!(recv()["result"]["structuredContent"]["data"]["deleted"], true);

    // 6. Quicklink duplicate -> structured ALREADY_EXISTS, then confirmed remove.
    send(json!({
        "jsonrpc": "2.0",
        "id": 13,
        "method": "tools/call",
        "params": {
            "name": "add_quicklink",
            "arguments": {
                "keyword": "mcpdoc",
                "title": "MCP Spec",
                "url_template": "https://modelcontextprotocol.io/?q={query}"
            }
        }
    }));
    assert_eq!(recv()["result"]["structuredContent"]["ok"], true);

    send(json!({
        "jsonrpc": "2.0",
        "id": 14,
        "method": "tools/call",
        "params": {
            "name": "add_quicklink",
            "arguments": {
                "keyword": "mcpdoc",
                "title": "MCP Spec",
                "url_template": "https://modelcontextprotocol.io/?q={query}"
            }
        }
    }));
    let dup = recv();
    assert_eq!(dup["result"]["isError"], true);
    assert_eq!(dup["result"]["structuredContent"]["error"]["code"], "ALREADY_EXISTS");

    send(json!({
        "jsonrpc": "2.0",
        "id": 15,
        "method": "tools/call",
        "params": {
            "name": "remove_quicklink",
            "arguments": { "keyword": "mcpdoc", "confirm": true }
        }
    }));
    assert_eq!(recv()["result"]["structuredContent"]["ok"], true);

    // 7. Settings update, debug bundle, and remaining read tools.
    send(json!({
        "jsonrpc": "2.0",
        "id": 16,
        "method": "tools/call",
        "params": { "name": "update_settings", "arguments": { "theme": "dark" } }
    }));
    assert_eq!(recv()["result"]["structuredContent"]["ok"], true);

    let zip_out = profile.join("mcp-debug.zip");
    send(json!({
        "jsonrpc": "2.0",
        "id": 17,
        "method": "tools/call",
        "params": { "name": "create_debug_bundle", "arguments": { "out": zip_out.to_str().unwrap() } }
    }));
    assert_eq!(recv()["result"]["structuredContent"]["ok"], true);
    assert!(zip_out.is_file());

    for (id, tool_name, args) in [
        (18, "get_settings", json!({})),
        (19, "list_quicklinks", json!({})),
        (20, "list_ssh_hosts", json!({})),
        (21, "list_extensions", json!({})),
        (22, "clear_unpinned_clips", json!({ "dry_run": true })),
    ] {
        send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": tool_name, "arguments": args }
        }));
        assert_eq!(
            recv()["result"]["structuredContent"]["ok"],
            true,
            "tool {tool_name} failed"
        );
    }

    // 8. Verify MCP mutations emitted audit JSONL lines cleanly.
    // Give non-blocking file appender a tiny moment to flush while server is still alive.
    std::thread::sleep(std::time::Duration::from_millis(50));
    send(json!({
        "jsonrpc": "2.0",
        "id": 23,
        "method": "tools/call",
        "params": { "name": "tail_logs", "arguments": { "lines": 100 } }
    }));
    let logs = recv();
    let lines = logs["result"]["structuredContent"]["data"]["lines"]
        .as_array()
        .expect("log lines");
    let has_mcp_audit = lines.iter().any(|l| {
        l["target"] == "audit"
            && l["fields"]["source"] == "mcp"
            && l["fields"]["action"] == "add_clipboard_text"
    });
    assert!(has_mcp_audit, "missing mcp audit event in tail_logs: {logs}");

    drop(stdin);
    let exit = child.wait().expect("wait mcp child");
    assert!(exit.success(), "mcp server should exit cleanly on stdin EOF");

    let _ = std::fs::remove_dir_all(&profile);
}
