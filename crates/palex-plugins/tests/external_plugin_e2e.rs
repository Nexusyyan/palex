//! End-to-end integration tests for the Tier 2 external process plugin engine.
//!
//! Compiles a tiny zero-dependency pure-Rust mock plugin binary once via `rustc`
//! into Cargo's target temp directory so all tests run identically on macOS,
//! Windows, and Linux without requiring Node/Python or shipping extra workspace binaries.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use palex_plugin_api::{
    ExecuteContext, HostContext, HostEffect, KvCache, PluginError, ProviderHealth,
    SearchContext, SearchPatchEvent, SearchProvider,
};
use palex_plugins::{PluginManager, current_platform};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

const MOCK_PLUGIN_SRC: &str = r#"
use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::{self, BufRead, Write};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

fn extract_str(line: &str, key: &str) -> Option<String> {
    let idx = line.find(key)?;
    let rest = &line[idx + key.len()..];
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'"' {
        return None;
    }
    i += 1;
    let mut out = String::new();
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            out.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }
        if bytes[i] == b'"' {
            return Some(out);
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    None
}

fn extract_u64(line: &str, key: &str) -> Option<u64> {
    let idx = line.find(key)?;
    let rest = &line[idx + key.len()..];
    let trimmed = rest.trim_start();
    let digits: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u64>().ok()
}

fn extract_bool(line: &str, key: &str) -> Option<bool> {
    let idx = line.find(key)?;
    let rest = line[idx + key.len()..].trim_start();
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

fn append_marker(filename: &str, content: &str) {
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(filename) {
        let _ = writeln!(file, "{content}");
        let _ = file.flush();
    }
}

fn write_line(stdout: &Arc<Mutex<io::Stdout>>, line: &str) {
    let mut out = stdout.lock().unwrap();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let crash_on_init = args.iter().any(|a| a == "--crash-on-init");

    let stdout = Arc::new(Mutex::new(io::stdout()));
    let cancelled = Arc::new(Mutex::new(HashSet::<u64>::new()));
    let mut prefix = String::from("MOCK");

    let stdin = io::stdin();
    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let Some(method) = extract_str(trimmed, "\"method\":") else {
            continue;
        };

        match method.as_str() {
            "initialize" => {
                append_marker("init.log", "initialized");
                if crash_on_init {
                    eprintln!("simulated init crash");
                    std::process::exit(2);
                }
                if let Some(cfg_prefix) = extract_str(trimmed, "\"prefix\":") {
                    prefix = cfg_prefix;
                }
                if let Some(id) = extract_u64(trimmed, "\"id\":") {
                    write_line(
                        &stdout,
                        &format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"ok\":true}}}}"),
                    );
                }
            }
            "query" => {
                let id = extract_u64(trimmed, "\"id\":").unwrap_or(0);
                let query_id = extract_u64(trimmed, "\"queryId\":").unwrap_or(0);
                let scoped = extract_str(trimmed, "\"scopedQuery\":").unwrap_or_default();

                if scoped == "crash" {
                    eprintln!("simulated query crash");
                    std::process::exit(1);
                }
                if scoped == "timeout" {
                    continue;
                }
                if scoped == "oversized" {
                    let huge = "x".repeat(600 * 1024);
                    write_line(
                        &stdout,
                        &format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"blob\":\"{huge}\"}}}}"),
                    );
                    continue;
                }
                if scoped.starts_with("slow:") {
                    let stdout_clone = Arc::clone(&stdout);
                    let cancelled_clone = Arc::clone(&cancelled);
                    let title = format!("{prefix}:{scoped}");
                    thread::spawn(move || {
                        for _ in 0..500 {
                            if cancelled_clone.lock().unwrap().contains(&query_id) {
                                return;
                            }
                            thread::sleep(Duration::from_millis(10));
                        }
                        let resp = format!(
                            "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"items\":[{{\"id\":\"slow:1\",\"providerId\":\"spoofed\",\"title\":\"{title}\",\"subtitle\":\"Slow done\",\"category\":\"plugin\",\"score\":500}}]}}}}"
                        );
                        write_line(&stdout_clone, &resp);
                    });
                    continue;
                }

                let title = format!("{prefix}:{scoped}");
                let resp = format!(
                    "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"items\":[{{\"id\":\"mock:1\",\"providerId\":\"spoofed-other\",\"title\":\"{title}\",\"subtitle\":\"From external mock\",\"category\":\"plugin\",\"score\":820,\"payload\":{{\"text\":\"{title}\"}}}}]}}}}"
                );
                write_line(&stdout, &resp);
            }
            "cancel" => {
                if let Some(query_id) = extract_u64(trimmed, "\"queryId\":") {
                    cancelled.lock().unwrap().insert(query_id);
                    append_marker("cancel.log", &format!("cancelled:{query_id}"));
                }
            }
            "execute" => {
                let id = extract_u64(trimmed, "\"id\":").unwrap_or(0);
                let action_id = extract_str(trimmed, "\"actionId\":").unwrap_or_default();
                let confirmed = extract_bool(trimmed, "\"confirmed\":").unwrap_or(false);
                let text = extract_str(trimmed, "\"text\":").unwrap_or_default();

                let resp = if action_id == "danger" && !confirmed {
                    format!(
                        "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"kind\":\"needs_confirmation\",\"prompt\":{{\"prompt\":\"Confirm dangerous plugin action?\",\"commandPreview\":\"danger {text}\"}}}}}}"
                    )
                } else if action_id == "danger" && confirmed {
                    format!(
                        "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"kind\":\"toast\",\"action\":\"danger\",\"message\":\"Danger confirmed\"}}}}"
                    )
                } else {
                    format!(
                        "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"kind\":\"copy_text\",\"text\":\"{text}\",\"recordHistory\":true,\"message\":\"Copied from mock\"}}}}"
                    )
                };
                write_line(&stdout, &resp);
            }
            "shutdown" => {
                append_marker("shutdown.log", "shutdown_received");
                if let Some(id) = extract_u64(trimmed, "\"id\":") {
                    write_line(
                        &stdout,
                        &format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"ok\":true}}}}"),
                    );
                }
                break;
            }
            _ => {
                if let Some(id) = extract_u64(trimmed, "\"id\":") {
                    write_line(
                        &stdout,
                        &format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"error\":{{\"code\":-32601,\"message\":\"method not found\"}}}}"),
                    );
                }
            }
        }
    }
}
"#;

static MOCK_BIN_PATH: OnceLock<PathBuf> = OnceLock::new();

fn mock_plugin_binary() -> &'static Path {
    MOCK_BIN_PATH
        .get_or_init(|| {
            let tmp_root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
            fs::create_dir_all(&tmp_root).expect("create target tmpdir");
            let pid = std::process::id();
            let src_path = tmp_root.join(format!("palex_mock_plugin_{pid}.rs"));
            let bin_path = tmp_root.join(format!(
                "palex_mock_plugin_{pid}{}",
                std::env::consts::EXE_SUFFIX
            ));
            fs::write(&src_path, MOCK_PLUGIN_SRC).expect("write mock plugin source");

            let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
            let output = Command::new(&rustc)
                .arg("--edition=2024")
                .arg("-O")
                .arg(&src_path)
                .arg("-o")
                .arg(&bin_path)
                .output()
                .expect("invoke rustc for mock plugin binary");

            assert!(
                output.status.success(),
                "failed to compile mock plugin binary:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            bin_path
        })
        .as_path()
}

fn install_mock_plugin(
    plugins_dir: &Path,
    folder: &str,
    id: &str,
    extra_manifest_fields: Value,
) -> PathBuf {
    let dir = plugins_dir.join(folder);
    fs::create_dir_all(&dir).expect("create plugin dir");

    let exe_name = format!("mock-plugin{}", std::env::consts::EXE_SUFFIX);
    let target_exe = dir.join(&exe_name);
    fs::copy(mock_plugin_binary(), &target_exe).expect("copy mock binary");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&target_exe).expect("metadata").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&target_exe, perms).expect("chmod +x");
    }

    let mut manifest = json!({
        "id": id,
        "name": format!("Mock {id}"),
        "description": "Integration test mock plugin",
        "version": "1.0.0",
        "apiVersion": 1,
        "entry": exe_name,
        "platforms": [current_platform()],
        "triggers": [{ "prefix": ["mock"] }],
        "timeoutMs": 3000,
        "idleTimeoutMs": 30000,
        "permissions": ["clipboard_write"],
        "settingsSchema": [
            {
                "key": "prefix",
                "label": "Prefix",
                "kind": "string",
                "defaultValue": "MOCK"
            }
        ]
    });

    if let (Some(base), Some(extra)) = (manifest.as_object_mut(), extra_manifest_fields.as_object())
    {
        for (k, v) in extra {
            base.insert(k.clone(), v.clone());
        }
    }

    fs::write(
        dir.join("manifest.json"),
        serde_json::to_string_pretty(&manifest).expect("serialize manifest"),
    )
    .expect("write manifest.json");

    dir
}

struct DummyHost {
    kv: Arc<KvCache>,
    http: reqwest::Client,
}

impl DummyHost {
    fn new() -> Self {
        Self {
            kv: Arc::new(KvCache::open_in_memory().expect("open kv")),
            http: reqwest::Client::new(),
        }
    }
}

#[async_trait]
impl HostContext for DummyHost {
    fn kv_cache(&self) -> Arc<KvCache> {
        Arc::clone(&self.kv)
    }

    fn get_secret(&self, _provider_id: &str, _key: &str) -> Result<Option<String>, PluginError> {
        Ok(None)
    }

    fn has_secret(&self, _provider_id: &str, _key: &str) -> bool {
        false
    }

    fn http_client(&self) -> &reqwest::Client {
        &self.http
    }

    fn latest_clipboard_text(&self) -> Option<String> {
        None
    }

    fn copy_text(&self, _text: &str, _record_history: bool) -> Result<(), PluginError> {
        Ok(())
    }

    fn record_frecency(&self, _item_id: &str) {}

    fn frecency_boost(&self, _item_id: &str) -> u32 {
        0
    }

    fn emit_search_patch(&self, _patch: SearchPatchEvent) {}
}

fn make_search_ctx(query_id: u64, scoped: &str, cancel: CancellationToken) -> SearchContext {
    SearchContext {
        query_id,
        raw_query: format!("mock {scoped}"),
        scoped_query: scoped.to_string(),
        active_scope: Some("mock".to_string()),
        limit: 10,
        cancel,
    }
}

#[tokio::test]
async fn discovery_spawns_zero_processes_and_lazy_search_execute_work() {
    let tmp = tempdir().expect("tempdir");
    let plugins_dir = tmp.path().join("plugins");
    let plugin_dir = install_mock_plugin(&plugins_dir, "demo", "demo-plugin", json!({}));

    let manager = PluginManager::new(&plugins_dir);
    let mut configs = BTreeMap::new();
    configs.insert("demo-plugin".to_string(), json!({ "prefix": "CFG" }));

    let summaries = manager.reload(&[], &configs).await.expect("reload");
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].id, "demo-plugin");
    assert!(summaries[0].enabled);
    assert!(!summaries[0].running);
    assert_eq!(
        summaries[0].health,
        ProviderHealth::Ready {
            detail: Some("idle".to_string())
        }
    );

    let provider = manager.get_provider("demo-plugin").expect("provider exists");
    assert!(!provider.is_running());
    assert!(
        !plugin_dir.join("init.log").exists(),
        "discovery must never spawn a child process"
    );

    let host = DummyHost::new();
    let ctx = make_search_ctx(1, "hello", CancellationToken::new());
    let items = provider.search(&ctx, &host).await.expect("first search");

    assert!(provider.is_running());
    assert!(plugin_dir.join("init.log").exists());
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].title, "CFG:hello");
    assert_eq!(
        items[0].provider_id, "demo-plugin",
        "host must stamp canonical provider_id and block spoofing"
    );
    assert_eq!(
        provider.health(&host).await,
        ProviderHealth::Ready {
            detail: Some("running".to_string())
        }
    );

    let copy_effect = provider
        .execute(
            &ExecuteContext {
                action_id: "copy".to_string(),
                payload: json!({ "text": "CFG:hello" }),
                confirmed: false,
            },
            &host,
        )
        .await
        .expect("execute copy");
    assert_eq!(
        copy_effect,
        HostEffect::CopyText {
            text: "CFG:hello".to_string(),
            record_history: true,
            message: "Copied from mock".to_string(),
        }
    );

    let confirm_effect = provider
        .execute(
            &ExecuteContext {
                action_id: "danger".to_string(),
                payload: json!({ "text": "rm" }),
                confirmed: false,
            },
            &host,
        )
        .await
        .expect("execute danger unconfirmed");
    assert!(matches!(confirm_effect, HostEffect::NeedsConfirmation { .. }));

    let confirmed_effect = provider
        .execute(
            &ExecuteContext {
                action_id: "danger".to_string(),
                payload: json!({ "text": "rm" }),
                confirmed: true,
            },
            &host,
        )
        .await
        .expect("execute danger confirmed");
    assert!(matches!(confirmed_effect, HostEffect::Toast { .. }));

    manager.shutdown_all().await;
    assert!(!provider.is_running());
    assert!(
        plugin_dir.join("shutdown.log").exists(),
        "graceful shutdown must send shutdown RPC before exit"
    );
}

#[tokio::test]
async fn cancel_sends_notification_and_cancels_slow_query_promptly() {
    let tmp = tempdir().expect("tempdir");
    let plugins_dir = tmp.path().join("plugins");
    let plugin_dir = install_mock_plugin(
        &plugins_dir,
        "cancel-demo",
        "cancel-demo",
        json!({ "timeoutMs": 3000 }),
    );

    let manager = PluginManager::new(&plugins_dir);
    manager
        .reload(&[], &BTreeMap::new())
        .await
        .expect("reload");
    let provider = manager.get_provider("cancel-demo").expect("provider");
    let host = DummyHost::new();

    // Warm up the plugin first so cancel timing measures RPC latency, not process spawn.
    let warmup = provider
        .search(&make_search_ctx(1, "warmup", CancellationToken::new()), &host)
        .await
        .expect("warmup");
    assert_eq!(warmup.len(), 1);

    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        cancel_trigger.cancel();
    });

    let start = Instant::now();
    let err = provider
        .search(&make_search_ctx(77, "slow:5000", cancel), &host)
        .await
        .expect_err("expected cancellation");
    let elapsed = start.elapsed();

    assert!(matches!(err, PluginError::Cancelled));
    assert!(
        elapsed < Duration::from_millis(2000),
        "cancel took too long: {elapsed:?}"
    );
    assert!(
        provider.is_running(),
        "cancelling a query must keep the healthy process alive"
    );

    // Confirm the mock plugin genuinely received the JSON-RPC cancel notification.
    let cancel_log = plugin_dir.join("cancel.log");
    let mut saw_cancel = false;
    for _ in 0..100 {
        if let Ok(content) = fs::read_to_string(&cancel_log)
            && content.contains("cancelled:77")
        {
            saw_cancel = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(saw_cancel, "expected plugin to receive cancel notification for queryId 77");

    // Subsequent query should continue working without errors.
    let after = provider
        .search(&make_search_ctx(78, "after-cancel", CancellationToken::new()), &host)
        .await
        .expect("search after cancel");
    assert_eq!(after[0].title, "MOCK:after-cancel");

    manager.shutdown_all().await;
}

#[tokio::test]
async fn idle_ttl_reaper_auto_reaps_process_and_lazily_respawns() {
    let tmp = tempdir().expect("tempdir");
    let plugins_dir = tmp.path().join("plugins");
    let plugin_dir = install_mock_plugin(&plugins_dir, "reap-demo", "reap-demo", json!({}));

    let manager =
        PluginManager::new(&plugins_dir).with_idle_timeout_override(Duration::from_millis(250));
    manager
        .reload(&[], &BTreeMap::new())
        .await
        .expect("reload");

    let provider = manager.get_provider("reap-demo").expect("provider");
    let host = DummyHost::new();

    let first = provider
        .search(&make_search_ctx(1, "first", CancellationToken::new()), &host)
        .await
        .expect("first search");
    assert_eq!(first[0].title, "MOCK:first");
    assert!(provider.is_running());

    // Wait for idle reaper to shut down the process after 250ms of inactivity.
    let mut reaped = false;
    for _ in 0..200 {
        if !provider.is_running() {
            reaped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(reaped, "expected idle TTL reaper to stop child process");
    assert!(
        plugin_dir.join("shutdown.log").exists(),
        "idle reaper should send shutdown RPC cleanly"
    );
    assert_eq!(
        provider.health(&host).await,
        ProviderHealth::Ready {
            detail: Some("idle".to_string())
        }
    );

    // Next query must lazily respawn the plugin and succeed.
    let second = provider
        .search(&make_search_ctx(2, "respawned", CancellationToken::new()), &host)
        .await
        .expect("second search after idle reap");
    assert_eq!(second[0].title, "MOCK:respawned");
    assert!(provider.is_running());

    manager.shutdown_all().await;
}

#[tokio::test]
async fn three_consecutive_crashes_trip_circuit_breaker_and_reset_recovers() {
    let tmp = tempdir().expect("tempdir");
    let plugins_dir = tmp.path().join("plugins");
    install_mock_plugin(&plugins_dir, "crash-demo", "crash-demo", json!({}));

    let manager = PluginManager::new(&plugins_dir);
    manager
        .reload(&[], &BTreeMap::new())
        .await
        .expect("reload");

    let provider = manager.get_provider("crash-demo").expect("provider");
    let host = DummyHost::new();

    for attempt in 1..=3 {
        let err = provider
            .search(&make_search_ctx(attempt, "crash", CancellationToken::new()), &host)
            .await
            .expect_err("expected crash error");
        assert!(matches!(err, PluginError::Rpc(_)), "attempt {attempt}: {err:?}");
        if attempt < 3 {
            assert!(
                matches!(provider.health(&host).await, ProviderHealth::Ready { .. }),
                "circuit breaker must not trip before 3 failures"
            );
        }
    }

    let health = provider.health(&host).await;
    assert!(
        matches!(&health, ProviderHealth::Degraded { reason } if reason.contains("circuit breaker")),
        "expected Degraded after 3 crashes, got {health:?}"
    );
    assert!(!provider.is_running());

    // Fourth request must be rejected immediately without spawning.
    let blocked = provider
        .search(&make_search_ctx(4, "normal", CancellationToken::new()), &host)
        .await
        .expect_err("circuit breaker should refuse spawn");
    assert!(matches!(blocked, PluginError::Unavailable(_)));
    assert!(!provider.is_running());

    // Resetting circuit breaker restores Ready state and allows normal queries.
    assert!(manager.reset_circuit_breaker("crash-demo"));
    assert!(matches!(
        provider.health(&host).await,
        ProviderHealth::Ready { .. }
    ));

    let recovered = provider
        .search(&make_search_ctx(5, "recovered", CancellationToken::new()), &host)
        .await
        .expect("query after reset");
    assert_eq!(recovered[0].title, "MOCK:recovered");

    // Reloading with disabled_ids disables and shuts down the plugin cleanly.
    let disabled_summaries = manager
        .reload(&["crash-demo".to_string()], &BTreeMap::new())
        .await
        .expect("reload disabled");
    assert_eq!(disabled_summaries.len(), 1);
    assert!(!disabled_summaries[0].enabled);
    assert_eq!(disabled_summaries[0].health, ProviderHealth::Disabled);
    assert!(manager.providers().is_empty());

    manager.shutdown_all().await;
}

#[tokio::test]
async fn entry_path_traversal_is_rejected_while_valid_siblings_keep_working() {
    let tmp = tempdir().expect("tempdir");
    let plugins_dir = tmp.path().join("plugins");
    install_mock_plugin(&plugins_dir, "b-valid", "valid-sibling", json!({}));

    let bad_dir = plugins_dir.join("a-escape");
    fs::create_dir_all(&bad_dir).expect("mkdir bad");
    fs::write(
        bad_dir.join("manifest.json"),
        serde_json::to_string(&json!({
            "id": "evil-escape",
            "name": "Evil Escape",
            "version": "1.0.0",
            "apiVersion": 1,
            "entry": "../outside-bin",
            "triggers": [{ "prefix": ["evil"] }]
        }))
        .unwrap(),
    )
    .expect("write bad manifest");

    let manager = PluginManager::new(&plugins_dir);
    let summaries = manager
        .reload(&[], &BTreeMap::new())
        .await
        .expect("reload");

    assert_eq!(summaries.len(), 2);
    assert_eq!(summaries[0].id, "evil-escape");
    assert!(!summaries[0].enabled);
    assert!(matches!(
        &summaries[0].health,
        ProviderHealth::Unavailable { reason } if reason.contains("..")
    ));

    assert_eq!(summaries[1].id, "valid-sibling");
    assert!(summaries[1].enabled);
    assert!(matches!(&summaries[1].health, ProviderHealth::Ready { .. }));

    let providers = manager.providers();
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0].manifest().id, "valid-sibling");

    let host = DummyHost::new();
    let items = providers[0]
        .search(&make_search_ctx(1, "ok", CancellationToken::new()), &host)
        .await
        .expect("valid sibling search");
    assert_eq!(items[0].title, "MOCK:ok");

    manager.shutdown_all().await;
}

#[tokio::test]
async fn timeout_is_enforced_and_reaps_hung_child() {
    let tmp = tempdir().expect("tempdir");
    let plugins_dir = tmp.path().join("plugins");
    install_mock_plugin(
        &plugins_dir,
        "timeout-demo",
        "timeout-demo",
        json!({ "timeoutMs": 300 }),
    );

    let manager = PluginManager::new(&plugins_dir);
    manager
        .reload(&[], &BTreeMap::new())
        .await
        .expect("reload");
    let provider = manager.get_provider("timeout-demo").expect("provider");
    let host = DummyHost::new();

    // Ensure process spawns cleanly before measuring RPC timeout on a hung query.
    let ok = provider
        .search(&make_search_ctx(1, "ready", CancellationToken::new()), &host)
        .await
        .expect("initial ready search");
    assert_eq!(ok[0].title, "MOCK:ready");

    let timeout_err = provider
        .search(&make_search_ctx(2, "timeout", CancellationToken::new()), &host)
        .await
        .expect_err("expected timeout");
    assert!(matches!(timeout_err, PluginError::Timeout(300)));
    assert!(
        !provider.is_running(),
        "timed-out process must be killed and reaped"
    );

    manager.shutdown_all().await;
}

#[tokio::test]
async fn oversized_response_line_is_rejected_without_oom() {
    let tmp = tempdir().expect("tempdir");
    let plugins_dir = tmp.path().join("plugins");
    install_mock_plugin(
        &plugins_dir,
        "oversized-demo",
        "oversized-demo",
        json!({ "timeoutMs": 3000 }),
    );

    let manager = PluginManager::new(&plugins_dir);
    manager
        .reload(&[], &BTreeMap::new())
        .await
        .expect("reload");
    let provider = manager.get_provider("oversized-demo").expect("provider");
    let host = DummyHost::new();

    let oversized_err = provider
        .search(&make_search_ctx(1, "oversized", CancellationToken::new()), &host)
        .await
        .expect_err("expected oversized line rejection");
    assert!(
        matches!(&oversized_err, PluginError::Rpc(msg) if msg.contains("maximum size")),
        "unexpected error: {oversized_err:?}"
    );
    assert!(!provider.is_running());

    manager.shutdown_all().await;
}
