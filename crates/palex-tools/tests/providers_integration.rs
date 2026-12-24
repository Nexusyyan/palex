//! End-to-end integration tests for all Tier 1 providers in `palex-tools`,
//! including real local TCP mock HTTP servers for Currency SWR and Translator
//! backends, plus real child-process streaming/cancellation tests for
//! `StreamTaskManager`.

use std::collections::BTreeMap;
use std::fs;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use palex_plugin_api::{
    DetailView, ExecuteContext, HostContext, HostEffect, KvCache, PluginError, RiskLevel,
    SearchContext, SearchPatchEvent, SearchProvider, TaskStreamEvent,
};
use palex_tools::{
    ACTION_COPY_LAN_IP, ACTION_EMPTY_TRASH, ACTION_LOCK_SCREEN, ACTION_RESTART_SHELL_UI,
    ACTION_SLEEP, ACTION_TOGGLE_APPEARANCE, CURRENCY_CACHE_KEY, CURRENCY_CACHE_NAMESPACE,
    CachedCurrencyRates, DEEPL_API_KEY_NAME, DevUtilsProvider, OPENAI_API_KEY_NAME,
    QuickShellConfig, QuickShellProvider, QuicklinksConfig, QuicklinksProvider, SmartEvalConfig,
    SmartEvalProvider, SshHostsProvider, StreamTaskConfig, StreamTaskManager, SystemActionRunner,
    SystemActionsProvider, TRANSLATOR_SECRET_NAMESPACE, TranslatorBackendKind, TranslatorConfig,
    TranslatorProvider, detect_local_lan_ip,
};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

struct TestHost {
    kv: Arc<KvCache>,
    http: reqwest::Client,
    secrets: Mutex<BTreeMap<(String, String), String>>,
    clipboard: Mutex<Option<String>>,
    patches: Mutex<Vec<SearchPatchEvent>>,
    frecency: Mutex<BTreeMap<String, u32>>,
}

impl TestHost {
    fn new() -> Self {
        Self {
            kv: Arc::new(KvCache::open_in_memory().expect("open in-memory kv")),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .expect("build http client"),
            secrets: Mutex::new(BTreeMap::new()),
            clipboard: Mutex::new(None),
            patches: Mutex::new(Vec::new()),
            frecency: Mutex::new(BTreeMap::new()),
        }
    }

    fn set_secret(&self, provider: &str, key: &str, value: &str) {
        self.secrets
            .lock()
            .unwrap()
            .insert((provider.to_string(), key.to_string()), value.to_string());
    }

    fn set_clipboard(&self, text: &str) {
        *self.clipboard.lock().unwrap() = Some(text.to_string());
    }

    fn take_patches(&self) -> Vec<SearchPatchEvent> {
        std::mem::take(&mut *self.patches.lock().unwrap())
    }
}

#[async_trait]
impl HostContext for TestHost {
    fn kv_cache(&self) -> Arc<KvCache> {
        Arc::clone(&self.kv)
    }

    fn get_secret(&self, provider_id: &str, key: &str) -> Result<Option<String>, PluginError> {
        Ok(self
            .secrets
            .lock()
            .unwrap()
            .get(&(provider_id.to_string(), key.to_string()))
            .cloned())
    }

    fn has_secret(&self, provider_id: &str, key: &str) -> bool {
        self.secrets
            .lock()
            .unwrap()
            .contains_key(&(provider_id.to_string(), key.to_string()))
    }

    fn http_client(&self) -> &reqwest::Client {
        &self.http
    }

    fn latest_clipboard_text(&self) -> Option<String> {
        self.clipboard.lock().unwrap().clone()
    }

    fn copy_text(&self, text: &str, _record_history: bool) -> Result<(), PluginError> {
        *self.clipboard.lock().unwrap() = Some(text.to_string());
        Ok(())
    }

    fn record_frecency(&self, item_id: &str) {
        let mut map = self.frecency.lock().unwrap();
        *map.entry(item_id.to_string()).or_insert(0) += 10;
    }

    fn frecency_boost(&self, item_id: &str) -> u32 {
        self.frecency
            .lock()
            .unwrap()
            .get(item_id)
            .copied()
            .unwrap_or(0)
    }

    fn emit_search_patch(&self, patch: SearchPatchEvent) {
        self.patches.lock().unwrap().push(patch);
    }
}

fn make_ctx(query_id: u64, raw: &str, scope: Option<&str>, scoped: &str) -> SearchContext {
    SearchContext {
        query_id,
        raw_query: raw.to_string(),
        scoped_query: scoped.to_string(),
        active_scope: scope.map(ToString::to_string),
        limit: 20,
        cancel: CancellationToken::new(),
    }
}

#[derive(Debug, Clone)]
struct CapturedHttpRequest {
    request_line: String,
    headers: String,
    body: String,
}

async fn spawn_mock_http_server<F>(
    handler: F,
) -> (
    String,
    Arc<AtomicUsize>,
    Arc<Mutex<Vec<CapturedHttpRequest>>>,
    tokio::task::JoinHandle<()>,
)
where
    F: Fn(&CapturedHttpRequest) -> (u16, String) + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind tcp");
    let addr = listener.local_addr().expect("local addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let hits_clone = Arc::clone(&hits);
    let recorded_clone = Arc::clone(&recorded);
    let handler = Arc::new(handler);

    let join = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let hits_c = Arc::clone(&hits_clone);
            let rec_c = Arc::clone(&recorded_clone);
            let h = Arc::clone(&handler);

            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;

                while let Ok(n) = stream.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if header_end.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdr_str = String::from_utf8_lossy(&raw[..pos]);
                        for line in hdr_str.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(end) = header_end
                        && raw.len() >= end + content_len
                    {
                        break;
                    }
                }

                let end = header_end.unwrap_or(raw.len());
                let header_block = String::from_utf8_lossy(&raw[..end]).into_owned();
                let body = String::from_utf8_lossy(&raw[end..]).into_owned();
                let request_line = header_block.lines().next().unwrap_or_default().to_string();

                let req = CapturedHttpRequest {
                    request_line,
                    headers: header_block,
                    body,
                };
                hits_c.fetch_add(1, Ordering::AcqRel);
                rec_c.lock().unwrap().push(req.clone());

                let (status_code, resp_body) = h(&req);
                let reason = match status_code {
                    200 => "OK",
                    401 => "Unauthorized",
                    429 => "Too Many Requests",
                    _ => "Internal Server Error",
                };
                let http_resp = format!(
                    "HTTP/1.1 {status_code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                let _ = stream.write_all(http_resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    (format!("http://{addr}"), hits, recorded, join)
}

#[tokio::test]
async fn smart_eval_currency_swr_returns_instant_baseline_and_emits_live_patch() {
    let (base_url, hits, _reqs, server) = spawn_mock_http_server(|_req| {
        (
            200,
            json!({
                "result": "success",
                "base_code": "USD",
                "time_last_update_unix": 1_750_000_000,
                "rates": { "USD": 1.0, "CNY": 7.50, "EUR": 0.90 }
            })
            .to_string(),
        )
    })
    .await;

    let host = TestHost::new();
    let async_patches: Arc<Mutex<Vec<SearchPatchEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let patches_sink = Arc::clone(&async_patches);

    let provider = SmartEvalProvider::new(SmartEvalConfig {
        enabled: true,
        default_currency: "CNY".to_string(),
        currency_auto_refresh: true,
        include_arithmetic: false,
        primary_rates_url: format!("{base_url}/v6/latest/USD"),
        fallback_rates_url: String::new(),
    })
    .with_patch_sink(Arc::new(move |patch| {
        patches_sink.lock().unwrap().push(patch);
    }));

    // 1. Cold cache returns instant 0ms baseline conversion (`724.00 CNY`).
    let started = Instant::now();
    let items = provider
        .search(&make_ctx(42, "100 usd to cny", None, "100 usd to cny"), &host)
        .await
        .expect("search currency");
    assert!(started.elapsed() < Duration::from_millis(500));
    assert_eq!(items.len(), 1);
    assert!(items[0].highlight_card);
    assert_eq!(items[0].title, "724.00 CNY");

    // 2. Background SWR fetch completes and emits updated live rate (`750.00 CNY`).
    let mut got_patch = None;
    for _ in 0..50 {
        if let Some(patch) = async_patches.lock().unwrap().first().cloned() {
            got_patch = Some(patch);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let patch = got_patch.expect("expected live SearchPatchEvent from SWR refresh");
    assert_eq!(patch.query_id, 42);
    assert_eq!(patch.provider_id, "builtin.smart_eval");
    assert_eq!(patch.items.len(), 1);
    assert_eq!(patch.items[0].title, "750.00 CNY");
    assert_eq!(hits.load(Ordering::Acquire), 1);

    // 3. Subsequent search hits fresh cache directly without extra HTTP calls.
    let cached_items = provider
        .search(&make_ctx(43, "100 usd to cny", None, "100 usd to cny"), &host)
        .await
        .expect("cached currency");
    assert_eq!(cached_items[0].title, "750.00 CNY");
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(hits.load(Ordering::Acquire), 1);

    server.abort();
}

#[tokio::test]
async fn smart_eval_currency_fallback_and_stale_refresh_emit_via_host() {
    let (primary_url, primary_hits, _, primary_srv) =
        spawn_mock_http_server(|_| (500, r#"{"result":"error"}"#.to_string())).await;
    let (fallback_url, fallback_hits, _, fallback_srv) = spawn_mock_http_server(|_| {
        (
            200,
            json!({
                "amount": 1.0,
                "base": "USD",
                "date": "2026-01-01",
                "rates": { "CNY": 7.10, "EUR": 0.88, "JPY": 150.0 }
            })
            .to_string(),
        )
    })
    .await;

    let host = TestHost::new();
    // Seed an already-stale entry in KvCache.
    let stale_snapshot = CachedCurrencyRates {
        base: "USD".to_string(),
        source: "old-cache".to_string(),
        updated_at_ms: 1_000,
        rates: BTreeMap::from([("USD".to_string(), 1.0), ("CNY".to_string(), 6.80)]),
    };
    host.kv_cache()
        .set_with_ttl_at(
            CURRENCY_CACHE_NAMESPACE,
            CURRENCY_CACHE_KEY,
            &serde_json::to_string(&stale_snapshot).unwrap(),
            Duration::from_secs(10),
            1_000,
        )
        .unwrap();

    let provider = SmartEvalProvider::new(SmartEvalConfig {
        enabled: true,
        default_currency: "CNY".to_string(),
        currency_auto_refresh: false,
        include_arithmetic: false,
        primary_rates_url: format!("{primary_url}/v6/latest/USD"),
        fallback_rates_url: format!("{fallback_url}/v1/latest?base=USD"),
    });

    // Stale entry still serves immediately when auto_refresh is off.
    let stale_items = provider
        .search(&make_ctx(1, "100 usd to cny", None, "100 usd to cny"), &host)
        .await
        .unwrap();
    assert_eq!(stale_items[0].title, "680.00 CNY");

    // Explicit refresh falls back from primary (500) to Frankfurter and emits via host.
    let refresh = provider
        .refresh_currency_for_query(
            &make_ctx(2, "100 usd to cny", None, "100 usd to cny"),
            &host,
        )
        .await;
    assert!(refresh.ok, "refresh message: {}", refresh.message);
    assert_eq!(refresh.source, "frankfurter.dev");
    assert_eq!(refresh.currency_count, 4); // USD inserted + CNY + EUR + JPY
    assert_eq!(primary_hits.load(Ordering::Acquire), 1);
    assert_eq!(fallback_hits.load(Ordering::Acquire), 1);

    let patches = host.take_patches();
    assert_eq!(patches.len(), 1);
    assert_eq!(patches[0].items[0].title, "710.00 CNY");

    primary_srv.abort();
    fallback_srv.abort();
}

#[tokio::test]
async fn smart_eval_units_timestamps_radix_color_and_arithmetic_flag() {
    let host = TestHost::new();
    let provider = SmartEvalProvider::default();

    // Arithmetic disabled by default to prevent duplicate LauncherEngine calc rows.
    let no_calc = provider
        .search(&make_ctx(1, "2 + 2", None, "2 + 2"), &host)
        .await
        .unwrap();
    assert!(no_calc.is_empty());

    // Color swatch + actions.
    let color_items = provider
        .search(&make_ctx(2, "#cf4529", None, "#cf4529"), &host)
        .await
        .unwrap();
    assert_eq!(color_items.len(), 1);
    assert_eq!(
        color_items[0].preview,
        Some(DetailView::ColorSwatch {
            hex: "#CF4529".to_string(),
            rgb: "rgb(207, 69, 41)".to_string(),
            hsl: "hsl(10, 67%, 49%)".to_string(),
        })
    );
    let copy_rgb = provider
        .execute(
            &ExecuteContext {
                action_id: "copy_rgb".to_string(),
                payload: color_items[0].payload.clone().unwrap(),
                confirmed: false,
            },
            &host,
        )
        .await
        .unwrap();
    assert!(matches!(
        copy_rgb,
        HostEffect::CopyText { text, record_history: true, .. } if text == "rgb(207, 69, 41)"
    ));

    // Units, radix, timestamp.
    let unit_items = provider
        .search(&make_ctx(3, "10 GiB to MiB", None, "10 GiB to MiB"), &host)
        .await
        .unwrap();
    assert_eq!(unit_items[0].title, "10240 MiB");

    let radix_items = provider
        .search(&make_ctx(4, "0xFF", None, "0xFF"), &host)
        .await
        .unwrap();
    assert_eq!(radix_items[0].title, "255");

    let epoch_items = provider
        .search(&make_ctx(5, "1700000000 to utc", None, "1700000000 to utc"), &host)
        .await
        .unwrap();
    assert_eq!(epoch_items[0].title, "2023-11-14T22:13:20Z");

    // Enabling include_arithmetic evaluates expressions standalone.
    let mut cfg = provider.config();
    cfg.include_arithmetic = true;
    provider.update_config(cfg);
    let calc_items = provider
        .search(&make_ctx(6, "2 + 2 * 3", None, "2 + 2 * 3"), &host)
        .await
        .unwrap();
    assert_eq!(calc_items.len(), 1);
    assert_eq!(calc_items[0].title, "8");
}

#[tokio::test]
async fn quicklinks_encodes_queries_and_supports_ambient_discovery() {
    let host = TestHost::new();
    let provider = QuicklinksProvider::new(QuicklinksConfig::default());

    let items = provider
        .search(&make_ctx(1, "gh tauri v2 & rust", None, "gh tauri v2 & rust"), &host)
        .await
        .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].subtitle,
        "https://github.com/search?q=tauri+v2+%26+rust"
    );

    let effect = provider
        .execute(
            &ExecuteContext {
                action_id: "open".to_string(),
                payload: items[0].payload.clone().unwrap(),
                confirmed: false,
            },
            &host,
        )
        .await
        .unwrap();
    assert_eq!(
        effect,
        HostEffect::OpenUrlOrPath {
            target: "https://github.com/search?q=tauri+v2+%26+rust".to_string(),
            message: "Opened GitHub Search".to_string(),
        }
    );

    // Keyword without query prompts with ReplaceInput.
    let bare = provider
        .search(&make_ctx(2, "g", None, "g"), &host)
        .await
        .unwrap();
    assert_eq!(bare.len(), 1);
    let replace = provider
        .execute(
            &ExecuteContext {
                action_id: "replace".to_string(),
                payload: bare[0].payload.clone().unwrap(),
                confirmed: false,
            },
            &host,
        )
        .await
        .unwrap();
    assert!(matches!(
        replace,
        HostEffect::ReplaceInput { query, .. } if query == "g "
    ));
}

#[tokio::test]
async fn quick_shell_never_executes_on_search_guards_destructive_and_records_history() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let marker = tmp.path().join("must_not_exist.txt");
    let host = TestHost::new();
    let provider = QuickShellProvider::new(QuickShellConfig::default());

    // Search MUST NOT execute the command.
    let probe_cmd = format!("touch {}", marker.display());
    let items = provider
        .search(&make_ctx(1, &format!("> {probe_cmd}"), Some(">"), &probe_cmd), &host)
        .await
        .unwrap();
    assert_eq!(items.len(), 1);
    assert!(!marker.exists(), "search() must never run shell commands");

    // Destructive command requires confirmation before running inline.
    let destructive = provider
        .search(
            &make_ctx(2, "> rm -rf /tmp/palex-demo", Some(">"), "rm -rf /tmp/palex-demo"),
            &host,
        )
        .await
        .unwrap();
    assert_eq!(destructive[0].risk, RiskLevel::Destructive);

    let needs_confirm = provider
        .execute(
            &ExecuteContext {
                action_id: "run_inline".to_string(),
                payload: destructive[0].payload.clone().unwrap(),
                confirmed: false,
            },
            &host,
        )
        .await
        .unwrap();
    assert!(matches!(needs_confirm, HostEffect::NeedsConfirmation { .. }));

    // Copying destructive command does NOT require confirmation.
    let copied = provider
        .execute(
            &ExecuteContext {
                action_id: "copy".to_string(),
                payload: destructive[0].payload.clone().unwrap(),
                confirmed: false,
            },
            &host,
        )
        .await
        .unwrap();
    assert!(matches!(
        copied,
        HostEffect::CopyText { text, .. } if text == "rm -rf /tmp/palex-demo"
    ));

    // Confirmed execution returns StartStreamCommand and records history in KvCache.
    let confirmed_run = provider
        .execute(
            &ExecuteContext {
                action_id: "run_inline".to_string(),
                payload: json!({ "command": "git status", "cwd": null }),
                confirmed: true,
            },
            &host,
        )
        .await
        .unwrap();
    assert_eq!(
        confirmed_run,
        HostEffect::StartStreamCommand {
            command: "git status".to_string(),
            cwd: None,
        }
    );

    // History surfaces on empty scoped shell search.
    let hist_items = provider
        .search(&make_ctx(3, "> ", Some(">"), ""), &host)
        .await
        .unwrap();
    assert!(hist_items.iter().any(|i| i.title == "git status"));
}

#[tokio::test]
async fn stream_task_manager_streams_stdout_stderr_truncates_and_cancels_cleanly() {
    let manager = StreamTaskManager::new(StreamTaskConfig {
        max_output_bytes: 1024,
        timeout: Duration::from_secs(20),
    });

    // 1. Real subprocess emitting both stdout and stderr.
    let events: Arc<Mutex<Vec<TaskStreamEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let events_sink = Arc::clone(&events);
    let cmd = if cfg!(windows) {
        "Write-Output 'hello-out'; [Console]::Error.WriteLine('hello-err')".to_string()
    } else {
        "echo hello-out; echo hello-err >&2".to_string()
    };

    let task_id = manager
        .start_command(cmd, None, move |ev| {
            events_sink.lock().unwrap().push(ev);
        })
        .expect("start echo command");

    let mut finished = false;
    for _ in 0..800 {
        if events.lock().unwrap().iter().any(|e| e.done) {
            finished = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(finished, "echo task should finish promptly");
    let captured = events.lock().unwrap().clone();
    let stdout_all: String = captured
        .iter()
        .filter(|e| e.stream == "stdout")
        .map(|e| e.chunk.as_str())
        .collect();
    let stderr_all: String = captured
        .iter()
        .filter(|e| e.stream == "stderr")
        .map(|e| e.chunk.as_str())
        .collect();
    assert!(stdout_all.contains("hello-out"), "stdout={stdout_all:?}");
    assert!(stderr_all.contains("hello-err"), "stderr={stderr_all:?}");
    let done_ev = captured.iter().find(|e| e.done).unwrap();
    assert_eq!(done_ev.task_id, task_id);
    assert_eq!(done_ev.exit_code, Some(0));

    // 1b. Bounded output truncation (output exceeding 1024 bytes emits truncation marker).
    let trunc_events: Arc<Mutex<Vec<TaskStreamEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let trunc_sink = Arc::clone(&trunc_events);
    let big_cmd = if cfg!(windows) {
        "Write-Output ('A' * 3000)".to_string()
    } else {
        "head -c 3000 /dev/zero | tr '\\0' 'A'".to_string()
    };
    let _trunc_id = manager
        .start_command(big_cmd, None, move |ev| {
            trunc_sink.lock().unwrap().push(ev);
        })
        .expect("start big output command");
    for _ in 0..800 {
        if trunc_events.lock().unwrap().iter().any(|e| e.done) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let trunc_captured = trunc_events.lock().unwrap().clone();
    assert!(
        trunc_captured
            .iter()
            .any(|e| e.stream == "stderr" && e.chunk.contains("output truncated")),
        "expected output truncation marker, got: {trunc_captured:?}"
    );
    let total_stdout_len: usize = trunc_captured
        .iter()
        .filter(|e| e.stream == "stdout")
        .map(|e| e.chunk.len())
        .sum();
    assert!(total_stdout_len <= 1024);

    // 2. Long-running task cancels quickly without hanging or leaving zombies.
    let cancel_events: Arc<Mutex<Vec<TaskStreamEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let cancel_sink = Arc::clone(&cancel_events);
    let sleep_cmd = if cfg!(windows) {
        "Start-Sleep -Seconds 30".to_string()
    } else {
        "sleep 30".to_string()
    };
    let sleep_id = manager
        .start_command(sleep_cmd, None, move |ev| {
            cancel_sink.lock().unwrap().push(ev);
        })
        .expect("start sleep task");

    tokio::time::sleep(Duration::from_millis(60)).await;
    let cancel_start = Instant::now();
    let cancelled = manager.cancel_task(&sleep_id).await;
    assert!(cancelled);
    assert!(cancel_start.elapsed() < Duration::from_secs(5));
    assert_eq!(manager.active_task_count(), 0);
    let cancel_done = cancel_events
        .lock()
        .unwrap()
        .iter()
        .find(|e| e.done)
        .cloned()
        .expect("cancel emits done event");
    assert!(cancel_done.chunk.contains("cancelled"));

    manager.shutdown_all().await;
    assert_eq!(manager.active_task_count(), 0);
}

#[tokio::test]
async fn ssh_hosts_provider_parses_caches_and_executes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg_path = tmp.path().join("config");
    fs::write(
        &cfg_path,
        "Host *\n  ServerAliveInterval 60\n\nHost prod-box\n  HostName 10.0.0.10\n  User ops\n  Port 2200\n",
    )
    .unwrap();

    let host = TestHost::new();
    let provider = SshHostsProvider::with_config_path(true, Some(cfg_path));

    let items = provider
        .search(&make_ctx(1, "ssh prod", Some("ssh"), "prod"), &host)
        .await
        .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].title, "prod-box");
    assert!(items[0].subtitle.contains("ops@10.0.0.10:2200"));

    let connect = provider
        .execute(
            &ExecuteContext {
                action_id: "connect".to_string(),
                payload: items[0].payload.clone().unwrap(),
                confirmed: false,
            },
            &host,
        )
        .await
        .unwrap();
    assert_eq!(
        connect,
        HostEffect::LaunchExternalTerminal {
            command: Some("ssh prod-box".to_string()),
            argv: Some(vec!["ssh".to_string(), "prod-box".to_string()]),
            cwd: None,
            message: "Connecting to prod-box".to_string(),
        }
    );

    let copy = provider
        .execute(
            &ExecuteContext {
                action_id: "copy".to_string(),
                payload: items[0].payload.clone().unwrap(),
                confirmed: false,
            },
            &host,
        )
        .await
        .unwrap();
    assert!(matches!(
        copy,
        HostEffect::CopyText { text, record_history: true, .. } if text == "ssh prod-box"
    ));
}

#[tokio::test]
async fn translator_free_openai_deepl_cache_privacy_and_degraded_flows() {
    let (free_url, free_hits, _, free_srv) = spawn_mock_http_server(|req| {
        if req.request_line.contains("ratelimit") {
            return (429, r#"{"responseStatus":429}"#.to_string());
        }
        (
            200,
            json!({
                "responseStatus": 200,
                "responseData": { "translatedText": "NiHao" }
            })
            .to_string(),
        )
    })
    .await;

    let (openai_url, openai_hits, openai_reqs, openai_srv) = spawn_mock_http_server(|_| {
        (
            200,
            json!({
                "choices": [{
                    "message": { "role": "assistant", "content": "Bonjour le monde" }
                }]
            })
            .to_string(),
        )
    })
    .await;

    let (deepl_url, deepl_hits, deepl_reqs, deepl_srv) = spawn_mock_http_server(|_| {
        (
            200,
            json!({
                "translations": [{
                    "detected_source_language": "EN",
                    "text": "Konnichiwa"
                }]
            })
            .to_string(),
        )
    })
    .await;

    let host = TestHost::new();

    // 1. Free backend + privacy non-ambient check + 7-day KvCache memoization.
    let provider = TranslatorProvider::new(TranslatorConfig {
        enabled: true,
        trigger: "tr".to_string(),
        backend: TranslatorBackendKind::Free,
        default_target_lang: "zh-CN".to_string(),
        openai_base_url: openai_url.clone(),
        openai_model: "gpt-4o-mini".to_string(),
        deepl_pro: false,
        free_endpoint_url: format!("{free_url}/get"),
        deepl_free_endpoint_url: format!("{deepl_url}/v2/translate"),
        deepl_pro_endpoint_url: format!("{deepl_url}/v2/translate"),
    });

    // Ambient query without explicit trigger MUST NOT make network requests!
    let ambient = provider
        .search(&make_ctx(1, "secret local filename", None, ""), &host)
        .await
        .unwrap();
    assert!(ambient.is_empty());
    assert_eq!(free_hits.load(Ordering::Acquire), 0);

    // Explicit `tr hello` hits MyMemory mock once, then serves from 7-day cache.
    let first = provider
        .search(&make_ctx(2, "tr hello", Some("tr"), "hello"), &host)
        .await
        .unwrap();
    assert_eq!(first[0].title, "NiHao");
    assert!(matches!(
        &first[0].preview,
        Some(DetailView::Translation { cached: false, translated_text, .. }) if translated_text == "NiHao"
    ));
    assert_eq!(free_hits.load(Ordering::Acquire), 1);

    let second = provider
        .search(&make_ctx(3, "tr hello", Some("tr"), "hello"), &host)
        .await
        .unwrap();
    assert!(matches!(
        &second[0].preview,
        Some(DetailView::Translation { cached: true, .. })
    ));
    assert_eq!(free_hits.load(Ordering::Acquire), 1);

    // Rate-limited response degrades gracefully to OpenSettings("extensions").
    let rate_limited = provider
        .search(&make_ctx(4, "tr ratelimit", Some("tr"), "ratelimit"), &host)
        .await
        .unwrap();
    let settings_eff = provider
        .execute(
            &ExecuteContext {
                action_id: "open_settings".to_string(),
                payload: rate_limited[0].payload.clone().unwrap(),
                confirmed: false,
            },
            &host,
        )
        .await
        .unwrap();
    assert_eq!(
        settings_eff,
        HostEffect::OpenSettings {
            section: Some("extensions".to_string()),
        }
    );

    // 2. OpenAI-compatible localhost works WITHOUT API key (Ollama mode), and sends key when set.
    let mut cfg = provider.config();
    cfg.backend = TranslatorBackendKind::OpenAiCompatible;
    provider.update_config(cfg.clone());

    let ollama = provider
        .search(&make_ctx(5, "tr en:fr hello world", Some("tr"), "en:fr hello world"), &host)
        .await
        .unwrap();
    assert_eq!(ollama[0].title, "Bonjour le monde");
    assert_eq!(openai_hits.load(Ordering::Acquire), 1);

    // With Keychain secret set, Authorization Bearer header is transmitted.
    host.set_secret(TRANSLATOR_SECRET_NAMESPACE, OPENAI_API_KEY_NAME, "sk-test-123");
    let _ = provider
        .search(&make_ctx(6, "tr en:fr another phrase", Some("tr"), "en:fr another phrase"), &host)
        .await
        .unwrap();
    let last_oa = openai_reqs.lock().unwrap().last().cloned().unwrap();
    assert!(
        last_oa
            .headers
            .to_ascii_lowercase()
            .contains("authorization: bearer sk-test-123")
    );
    assert!(last_oa.body.contains("gpt-4o-mini"));
    assert!(last_oa.body.contains("another phrase"));

    // Remote OpenAI URL without key degrades gracefully.
    let host_no_key = TestHost::new();
    let remote_provider = TranslatorProvider::new(TranslatorConfig {
        backend: TranslatorBackendKind::OpenAiCompatible,
        openai_base_url: "https://api.openai.com/v1".to_string(),
        ..TranslatorConfig::default()
    });
    let missing_key = remote_provider
        .search(&make_ctx(7, "tr hi", Some("tr"), "hi"), &host_no_key)
        .await
        .unwrap();
    assert_eq!(missing_key[0].id, "translator:degraded");

    // 3. DeepL backend checks missing key -> degraded, then works with DeepL-Auth-Key header.
    cfg.backend = TranslatorBackendKind::DeepL;
    provider.update_config(cfg);

    let deepl_missing = provider
        .search(&make_ctx(8, "tr ->ja hello", Some("tr"), "->ja hello"), &host)
        .await
        .unwrap();
    assert_eq!(deepl_missing[0].id, "translator:degraded");

    host.set_secret(TRANSLATOR_SECRET_NAMESPACE, DEEPL_API_KEY_NAME, "dl-secret-99");
    let deepl_ok = provider
        .search(&make_ctx(9, "tr ->ja hello", Some("tr"), "->ja hello"), &host)
        .await
        .unwrap();
    assert_eq!(deepl_ok[0].title, "Konnichiwa");
    assert_eq!(deepl_hits.load(Ordering::Acquire), 1);
    let last_dl = deepl_reqs.lock().unwrap().last().cloned().unwrap();
    assert!(
        last_dl
            .headers
            .to_ascii_lowercase()
            .contains("authorization: deepl-auth-key dl-secret-99")
    );
    assert!(last_dl.body.contains("\"target_lang\":\"JA\""));
    assert!(last_dl.body.contains("hello"));

    free_srv.abort();
    openai_srv.abort();
    deepl_srv.abort();
}

struct MockSystemRunner {
    invoked: Mutex<Vec<&'static str>>,
}

impl MockSystemRunner {
    fn new() -> Self {
        Self {
            invoked: Mutex::new(Vec::new()),
        }
    }
}

impl SystemActionRunner for MockSystemRunner {
    fn lock_screen(&self) -> Result<(), String> {
        self.invoked.lock().unwrap().push(ACTION_LOCK_SCREEN);
        Ok(())
    }

    fn sleep(&self) -> Result<(), String> {
        self.invoked.lock().unwrap().push(ACTION_SLEEP);
        Ok(())
    }

    fn empty_trash(&self) -> Result<(), String> {
        self.invoked.lock().unwrap().push(ACTION_EMPTY_TRASH);
        Ok(())
    }

    fn toggle_appearance(&self) -> Result<(), String> {
        self.invoked.lock().unwrap().push(ACTION_TOGGLE_APPEARANCE);
        Ok(())
    }

    fn restart_shell_ui(&self) -> Result<(), String> {
        self.invoked.lock().unwrap().push(ACTION_RESTART_SHELL_UI);
        Ok(())
    }

    fn local_lan_ip(&self) -> Option<Ipv4Addr> {
        Some(Ipv4Addr::new(192, 168, 1, 77))
    }
}

#[tokio::test]
async fn system_actions_guards_empty_trash_and_copies_lan_ip() {
    let host = TestHost::new();
    let runner = Arc::new(MockSystemRunner::new());
    let provider = SystemActionsProvider::with_runner(true, runner.clone());

    // Search "trash" -> Destructive, requires confirmation.
    let trash_items = provider
        .search(&make_ctx(1, "trash", None, "trash"), &host)
        .await
        .unwrap();
    assert_eq!(trash_items[0].id, ACTION_EMPTY_TRASH);
    assert_eq!(trash_items[0].risk, RiskLevel::Destructive);

    let unconfirmed = provider
        .execute(
            &ExecuteContext {
                action_id: "run".to_string(),
                payload: trash_items[0].payload.clone().unwrap(),
                confirmed: false,
            },
            &host,
        )
        .await
        .unwrap();
    assert!(matches!(unconfirmed, HostEffect::NeedsConfirmation { .. }));
    assert!(runner.invoked.lock().unwrap().is_empty());

    let confirmed = provider
        .execute(
            &ExecuteContext {
                action_id: "run".to_string(),
                payload: trash_items[0].payload.clone().unwrap(),
                confirmed: true,
            },
            &host,
        )
        .await
        .unwrap();
    assert!(matches!(confirmed, HostEffect::Toast { .. }));
    assert_eq!(*runner.invoked.lock().unwrap(), vec![ACTION_EMPTY_TRASH]);

    // Copy local LAN IP via mock runner.
    let ip_eff = provider
        .execute(
            &ExecuteContext {
                action_id: "run".to_string(),
                payload: json!({ "systemAction": ACTION_COPY_LAN_IP }),
                confirmed: false,
            },
            &host,
        )
        .await
        .unwrap();
    assert!(matches!(
        ip_eff,
        HostEffect::CopyText { text, record_history: true, .. } if text == "192.168.1.77"
    ));

    // Smoke-test real OS local LAN IP detector: if present, must be non-loopback & non-unspecified.
    if let Some(real_ip) = detect_local_lan_ip() {
        assert!(!real_ip.is_loopback());
        assert!(!real_ip.is_unspecified());
    }
}

#[tokio::test]
async fn dev_utils_runs_offline_uses_clipboard_fallback_and_conceals_passwords() {
    let host = TestHost::new();
    let provider = DevUtilsProvider::new(true);

    // 1. UUID v4 + v7
    let uuids = provider
        .search(&make_ctx(1, "uuid", Some("uuid"), ""), &host)
        .await
        .unwrap();
    assert_eq!(uuids.len(), 2);
    assert_eq!(uuids[0].title.len(), 36);
    assert_eq!(uuids[1].title.len(), 36);

    // 2. JWT offline decode using clipboard fallback when inline arg omitted.
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256","typ":"JWT"}"#);
    let payload = URL_SAFE_NO_PAD.encode(r#"{"sub":"alice","exp":9999999999}"#);
    host.set_clipboard(&format!("{header}.{payload}.signature"));
    let jwt_items = provider
        .search(&make_ctx(2, "jwt", Some("jwt"), ""), &host)
        .await
        .unwrap();
    assert_eq!(jwt_items.len(), 1);
    assert!(matches!(
        &jwt_items[0].preview,
        Some(DetailView::RichText { body, mono: true, .. }) if body.contains("alice")
    ));

    // 3. JSON pretty + minify + validation error.
    let json_items = provider
        .search(
            &make_ctx(3, r#"json {"a":1,"b":true}"#, Some("json"), r#"{"a":1,"b":true}"#),
            &host,
        )
        .await
        .unwrap();
    assert_eq!(json_items.len(), 2);
    assert_eq!(json_items[0].id, "dev:json:pretty");
    assert_eq!(json_items[1].id, "dev:json:minify");

    let bad_json = provider
        .search(&make_ctx(4, "json {bad}", Some("json"), "{bad}"), &host)
        .await
        .unwrap();
    assert_eq!(bad_json[0].id, "dev:json:invalid");

    // 4. SHA-256
    let sha_items = provider
        .search(&make_ctx(5, "sha256 hello", Some("sha256"), "hello"), &host)
        .await
        .unwrap();
    assert_eq!(
        sha_items[0].title,
        "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
    );

    // 5. Password generator MUST copy with `record_history: false`.
    let pw_items = provider
        .search(&make_ctx(6, "pw 32", Some("pw"), "32"), &host)
        .await
        .unwrap();
    assert_eq!(pw_items.len(), 1);
    assert_eq!(pw_items[0].title.len(), 32);

    let pw_effect = provider
        .execute(
            &ExecuteContext {
                action_id: "copy".to_string(),
                payload: pw_items[0].payload.clone().unwrap(),
                confirmed: false,
            },
            &host,
        )
        .await
        .unwrap();
    assert!(matches!(
        pw_effect,
        HostEffect::CopyText { text, record_history: false, .. } if text.len() == 32
    ));
}
