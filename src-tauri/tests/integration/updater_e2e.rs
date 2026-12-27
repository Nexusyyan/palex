use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use palex_lib::updater::{
    UpdateEmitFn, UpdateManager, UpdatePhase, UpdateStatusDto, expected_platform_asset_name,
};
use sha2::{Digest, Sha256};

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

struct LocalHttpServer {
    base_url: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl LocalHttpServer {
    fn start(routes: HashMap<String, (u16, &'static str, Vec<u8>)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral HTTP port");
        let addr = listener.local_addr().expect("local_addr");
        listener
            .set_nonblocking(true)
            .expect("set_nonblocking listener");

        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let routes = Arc::new(routes);

        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|line| line.split_whitespace().nth(1))
                            .unwrap_or("/");
                        if let Some((status, content_type, body)) = routes.get(path) {
                            let header = format!(
                                "HTTP/1.1 {status} OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(header.as_bytes());
                            let _ = stream.write_all(body);
                        } else {
                            let body = b"not found";
                            let header = format!(
                                "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(header.as_bytes());
                            let _ = stream.write_all(body);
                        }
                        let _ = stream.flush();
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            base_url: format!("http://{addr}"),
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for LocalHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[tokio::test]
async fn updater_checks_downloads_and_verifies_sha256_over_real_http() {
    let tag = "v9.9.9";
    let Some(asset_name) = expected_platform_asset_name(tag) else {
        // Non-desktop target architectures skip artifact download assertion.
        return;
    };

    let payload: Vec<u8> = (0..65_536u32).map(|i| (i % 251) as u8).collect();
    let expected_hash = sha256_hex(&payload);
    let sums_body = format!("{expected_hash}  {asset_name}\n").into_bytes();

    // Start a placeholder route table once we know the ephemeral port.
    let listener = TcpListener::bind("127.0.0.1:0").expect("probe port");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    let _ = addr;

    let mut routes: HashMap<String, (u16, &'static str, Vec<u8>)> = HashMap::new();
    routes.insert(
        format!("/download/{asset_name}"),
        (200, "application/octet-stream", payload.clone()),
    );
    routes.insert(
        "/download/SHA256SUMS.txt".to_string(),
        (200, "text/plain", sums_body),
    );

    // Two-step route injection so release JSON embeds the exact ephemeral server base_url.
    let routes_holder = Arc::new(Mutex::new(routes));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind server");
    let bound = listener.local_addr().expect("bound addr");
    let base_url = format!("http://{bound}");
    let release_json = serde_json::json!({
        "tag_name": tag,
        "html_url": format!("{base_url}/releases/tag/{tag}"),
        "body": "### Highlights\n- Faster search\n- Crisp adaptive tray",
        "published_at": "2026-11-29T08:00:00Z",
        "draft": false,
        "prerelease": false,
        "assets": [
            {
                "name": asset_name,
                "browser_download_url": format!("{base_url}/download/{asset_name}"),
                "size": payload.len()
            },
            {
                "name": "SHA256SUMS.txt",
                "browser_download_url": format!("{base_url}/download/SHA256SUMS.txt"),
                "size": 128
            }
        ]
    });
    routes_holder.lock().expect("routes").insert(
        "/releases/latest".to_string(),
        (
            200,
            "application/json",
            serde_json::to_vec(&release_json).expect("serialize release"),
        ),
    );

    listener.set_nonblocking(true).expect("nonblocking");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let routes_bg = Arc::clone(&routes_holder);
    let server_handle = thread::spawn(move || {
        while !stop_flag.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let resp = routes_bg.lock().expect("routes").get(path).cloned();
                    if let Some((status, content_type, body)) = resp {
                        let header = format!(
                            "HTTP/1.1 {status} OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(&body);
                    } else {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                    let _ = stream.flush();
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let tmp = tempfile::tempdir().expect("tempdir");
    let manager = UpdateManager::with_config(
        "0.1.1",
        format!("{base_url}/releases/latest"),
        true,
        tmp.path().join("updates"),
    );

    let events: Arc<Mutex<Vec<UpdatePhase>>> = Arc::new(Mutex::new(Vec::new()));
    let events_cb = Arc::clone(&events);
    let emit: UpdateEmitFn = Arc::new(move |status: &UpdateStatusDto| {
        events_cb.lock().expect("events").push(status.phase);
    });

    let status = manager
        .check_for_updates(Some(Arc::clone(&emit)))
        .await
        .expect("check_for_updates");
    assert_eq!(status.phase, UpdatePhase::Available);
    assert_eq!(status.latest_version.as_deref(), Some("9.9.9"));
    assert_eq!(status.release_tag.as_deref(), Some(tag));
    assert_eq!(status.asset_name.as_deref(), Some(asset_name.as_str()));
    assert_eq!(status.asset_size, Some(payload.len() as u64));
    assert!(
        status
            .release_notes
            .as_deref()
            .is_some_and(|notes| notes.contains("Crisp adaptive tray"))
    );

    let artifact = manager
        .download_and_verify(Some(Arc::clone(&emit)))
        .await
        .expect("download_and_verify");
    assert_eq!(artifact.expected_sha256, expected_hash);
    assert_eq!(
        std::fs::read(&artifact.artifact_path).expect("read artifact"),
        payload
    );
    assert!(!artifact.staging_dir.join(format!("{asset_name}.part")).exists());

    let seen = events.lock().expect("events").clone();
    assert!(seen.contains(&UpdatePhase::Checking));
    assert!(seen.contains(&UpdatePhase::Available));
    assert!(seen.contains(&UpdatePhase::Downloading));
    assert!(seen.contains(&UpdatePhase::Verifying));

    // Tamper the served payload so SHA-256 verification MUST reject and clean up `.part`.
    routes_holder.lock().expect("routes").insert(
        format!("/download/{asset_name}"),
        (200, "application/octet-stream", b"corrupted payload".to_vec()),
    );
    let err = manager
        .download_and_verify(Some(Arc::clone(&emit)))
        .await
        .expect_err("tampered download must fail SHA-256 check");
    assert!(err.contains("SHA-256 checksum mismatch"), "unexpected err: {err}");
    assert_eq!(manager.status().phase, UpdatePhase::Error);
    assert!(!artifact.staging_dir.join(format!("{asset_name}.part")).exists());

    stop.store(true, Ordering::Release);
    let _ = server_handle.join();
}

#[tokio::test]
async fn updater_reports_up_to_date_when_latest_matches_current_version() {
    let release_json = serde_json::json!({
        "tag_name": "v0.1.1",
        "html_url": "https://github.com/Nexusyyan/palex/releases/tag/v0.1.1",
        "body": "Current release",
        "published_at": "2026-11-29T08:00:00Z",
        "draft": false,
        "prerelease": false,
        "assets": []
    });
    let mut routes = HashMap::new();
    routes.insert(
        "/releases/latest".to_string(),
        (
            200,
            "application/json",
            serde_json::to_vec(&release_json).expect("serialize"),
        ),
    );
    let server = LocalHttpServer::start(routes);

    let tmp = tempfile::tempdir().expect("tempdir");
    let manager = UpdateManager::with_config(
        "0.1.1",
        format!("{}/releases/latest", server.base_url),
        true,
        tmp.path().join("updates"),
    );

    let status = manager
        .check_for_updates(None)
        .await
        .expect("check up to date");
    assert_eq!(status.phase, UpdatePhase::UpToDate);
    assert_eq!(status.latest_version.as_deref(), Some("0.1.1"));
    assert!(!status.can_self_install);

    let err = manager
        .download_and_verify(None)
        .await
        .expect_err("no pending update when already up to date");
    assert!(err.contains("no available update"));

    // Verify camelCase JSON wire contract matches `src/types/ipc.ts` (`UpdateStatusDto`).
    let wire = serde_json::to_value(&status).expect("serialize UpdateStatusDto");
    let obj = wire.as_object().expect("json object");
    for key in [
        "phase",
        "currentVersion",
        "latestVersion",
        "releaseTag",
        "releaseUrl",
        "releaseNotes",
        "publishedAt",
        "assetName",
        "assetSize",
        "downloadedBytes",
        "totalBytes",
        "canSelfInstall",
        "checkedAtMs",
        "message",
        "noReleaseYet",
    ] {
        assert!(obj.contains_key(key), "missing UpdateStatusDto wire key: {key}");
    }
    assert_eq!(obj.get("phase").and_then(|v| v.as_str()), Some("up_to_date"));
    assert_eq!(obj.get("noReleaseYet").and_then(|v| v.as_bool()), Some(false));
}

#[tokio::test]
async fn updater_maps_http_404_cleanly_to_no_release_yet() {
    let server = LocalHttpServer::start(HashMap::new());
    let tmp = tempfile::tempdir().expect("tempdir");
    let manager = UpdateManager::with_config(
        "0.1.16",
        format!("{}/releases/latest", server.base_url),
        true,
        tmp.path().join("updates"),
    );

    let status = manager
        .check_for_updates(None)
        .await
        .expect("HTTP 404 must map cleanly to no_release_yet without error");
    assert_eq!(status.phase, UpdatePhase::UpToDate);
    assert!(status.no_release_yet);
    assert!(status.latest_version.is_none());
    assert!(!status.can_self_install);
    assert!(status.message.is_none());
}

#[tokio::test]
async fn updater_blocks_redirects_to_non_allowlisted_hosts_and_plaintext_github() {
    for evil_target in [
        "https://evil.example.com/malicious.exe",
        "http://github.com/Nexusyyan/palex/releases/latest",
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind redirect server");
        let addr = listener.local_addr().expect("addr");
        let target = evil_target.to_string();
        let handle = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });

        let tmp = tempfile::tempdir().expect("tempdir");
        let manager = UpdateManager::with_config(
            "0.1.1",
            format!("http://{addr}/releases/latest"),
            true,
            tmp.path().join("updates"),
        );
        let err = manager
            .check_for_updates(None)
            .await
            .expect_err("redirect to untrusted host must be blocked");
        assert!(
            err.contains("failed to contact update server")
                || err.contains("blocked unsafe updater redirect")
                || err.contains("not allowed"),
            "unexpected redirect error for {evil_target}: {err}"
        );
        let _ = handle.join();
    }
}

#[tokio::test]
async fn updater_cancel_download_aborts_cleanly_and_removes_partial_file() {
    let tag = "v9.9.8";
    let Some(asset_name) = expected_platform_asset_name(tag) else {
        return;
    };

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind cancel server");
    let addr = listener.local_addr().expect("addr");
    let base_url = format!("http://{addr}");
    let payload = vec![0xABu8; 64 * 1024];
    let expected_hash = sha256_hex(&payload);
    let sums_body = format!("{expected_hash}  {asset_name}\n").into_bytes();
    let release_json = serde_json::to_vec(&serde_json::json!({
        "tag_name": tag,
        "html_url": format!("{base_url}/releases/tag/{tag}"),
        "body": "Cancel test release",
        "published_at": "2026-12-01T00:00:00Z",
        "draft": false,
        "prerelease": false,
        "assets": [
            {
                "name": asset_name,
                "browser_download_url": format!("{base_url}/download/{asset_name}"),
                "size": payload.len()
            },
            {
                "name": "SHA256SUMS.txt",
                "browser_download_url": format!("{base_url}/download/SHA256SUMS.txt"),
                "size": sums_body.len()
            }
        ]
    }))
    .expect("serialize release");

    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let download_started = Arc::new(AtomicBool::new(false));
    let download_started_bg = Arc::clone(&download_started);
    let asset_path = format!("/download/{asset_name}");
    listener.set_nonblocking(true).expect("nonblocking");
    let handle = thread::spawn(move || {
        while !stop_flag.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    if path == "/releases/latest" {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            release_json.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(&release_json);
                    } else if path == "/download/SHA256SUMS.txt" {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            sums_body.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(&sums_body);
                    } else if path == asset_path {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            payload.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(&payload[..1024]);
                        let _ = stream.flush();
                        download_started_bg.store(true, Ordering::Release);
                        // Drip slowly until client cancels or server stops.
                        for _ in 0..100 {
                            if stop_flag.load(Ordering::Acquire) {
                                break;
                            }
                            thread::sleep(std::time::Duration::from_millis(50));
                        }
                    }
                    let _ = stream.flush();
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let tmp = tempfile::tempdir().expect("tempdir");
    let manager = Arc::new(UpdateManager::with_config(
        "0.1.1",
        format!("{base_url}/releases/latest"),
        true,
        tmp.path().join("updates"),
    ));

    let checked = manager.check_for_updates(None).await.expect("check");
    assert_eq!(checked.phase, UpdatePhase::Available);

    let dl_manager = Arc::clone(&manager);
    let dl_task = tokio::spawn(async move { dl_manager.download_and_verify(None).await });

    for _ in 0..100 {
        if download_started.load(Ordering::Acquire) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(download_started.load(Ordering::Acquire), "download should have started");
    assert!(manager.cancel_download(None), "cancel_download should return true while downloading");

    let dl_res = dl_task.await.expect("join download");
    assert!(
        dl_res.as_ref().is_err_and(|e| e.contains("cancelled")),
        "expected cancelled error, got: {dl_res:?}"
    );
    assert_eq!(manager.status().phase, UpdatePhase::Available);
    assert_eq!(manager.status().downloaded_bytes, 0);
    assert!(
        !tmp.path()
            .join("updates")
            .join(tag)
            .join(format!("{asset_name}.part"))
            .exists(),
        "partial download file must be cleaned up on cancel"
    );

    stop.store(true, Ordering::Release);
    let _ = handle.join();
}

#[tokio::test]
#[ignore = "hits live GitHub Releases API; run explicitly with --ignored"]
async fn live_github_release_check_parses_real_published_assets() {
    let tmp = tempfile::tempdir().expect("tempdir");

    // 1. Real check as current version (v0.1.1 or newer) should succeed cleanly.
    let current = UpdateManager::with_config(
        env!("CARGO_PKG_VERSION"),
        palex_lib::updater::DEFAULT_UPDATE_API_URL.to_string(),
        false,
        tmp.path().join("updates-current"),
    );
    let current_status = current
        .check_for_updates(None)
        .await
        .expect("live GitHub Releases check should succeed");
    assert!(
        matches!(
            current_status.phase,
            UpdatePhase::UpToDate | UpdatePhase::Available
        ),
        "unexpected live phase: {:?}",
        current_status
    );

    // 2. Real check from an older synthetic version (0.0.1) must find the platform asset + SHA256SUMS.txt.
    let older = UpdateManager::with_config(
        "0.0.1",
        palex_lib::updater::DEFAULT_UPDATE_API_URL.to_string(),
        false,
        tmp.path().join("updates-older"),
    );
    let older_status = older
        .check_for_updates(None)
        .await
        .expect("live GitHub Releases check from 0.0.1");
    assert_eq!(older_status.phase, UpdatePhase::Available);
    assert!(older_status.latest_version.is_some());
    assert!(older_status.asset_name.is_some());
    assert!(older_status.asset_size.unwrap_or(0) > 100_000);
}
