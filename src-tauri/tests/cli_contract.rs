//! CLI contract test: verifies `--json` envelopes, exit codes (`0`/`1`/`2`),
//! `--profile` / `PALEX_DATA_DIR` isolation, `dry_run` / `confirm` guards,
//! `target: "audit"` JSONL logs, `debug-bundle` ZIP output, and `mcp --print-config`
//! against the real compiled `palex` binary.

use std::fs::File;
use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;

fn temp_profile(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "palex-cli-contract-{tag}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn parse_single_json_stdout(bytes: &[u8]) -> Value {
    let text = String::from_utf8(bytes.to_vec()).expect("stdout must be valid UTF-8");
    serde_json::from_str(&text)
        .unwrap_or_else(|err| panic!("stdout must be a single JSON envelope ({err}): {text:?}"))
}

#[test]
fn cli_json_envelopes_exit_codes_audit_logs_and_debug_bundle() {
    let profile = temp_profile("main");
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_palex"))
            .env_remove("PALEX_PROFILE")
            .env_remove("PALEX_DATA_DIR")
            .args(["--json", "--profile", profile.to_str().unwrap()])
            .args(args)
            .output()
            .expect("spawn palex cli")
    };

    // 1. doctor --json -> exit 0, healthy=true, version matches crate version.
    let doctor = run(&["doctor"]);
    assert_eq!(doctor.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&doctor.stderr));
    let doctor_json = parse_single_json_stdout(&doctor.stdout);
    assert_eq!(doctor_json["ok"], true);
    assert_eq!(doctor_json["data"]["healthy"], true);
    assert_eq!(doctor_json["data"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(doctor_json["data"]["isolated"], true);
    assert!(doctor_json["data"]["checks"].as_array().is_some_and(|c| c.len() >= 6));

    // 2. status --json -> exit 0, redacted config + runtime snapshot.
    let status = run(&["status"]);
    assert_eq!(status.status.code(), Some(0));
    let status_json = parse_single_json_stdout(&status.stdout);
    assert_eq!(status_json["ok"], true);
    assert_eq!(status_json["data"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(status_json["data"]["isolated"], true);
    assert_eq!(status_json["data"]["runtime"]["window_state"], "headless");
    assert_eq!(status_json["data"]["clipboard"]["total_count"], 0);

    // 3. Usage error -> exit code 2 (clap contract).
    let usage = run(&["--totally-unknown-flag"]);
    assert_eq!(usage.status.code(), Some(2));

    // 4. Domain error -> exit code 1 with structured {ok:false, error:{code,message,hint}}.
    let bad_add = run(&["clipboard", "add", ""]);
    assert_eq!(bad_add.status.code(), Some(1));
    let bad_json = parse_single_json_stdout(&bad_add.stdout);
    assert_eq!(bad_json["ok"], false);
    assert_eq!(bad_json["error"]["code"], "INVALID_ARGUMENT");
    assert!(bad_json["error"]["hint"].as_str().is_some_and(|h| !h.is_empty()));

    // 5. Offline eval & search.
    let eval_math = run(&["eval", "2 + 2 * 10"]);
    assert_eq!(eval_math.status.code(), Some(0));
    let eval_json = parse_single_json_stdout(&eval_math.stdout);
    assert_eq!(eval_json["ok"], true);
    assert_eq!(eval_json["data"]["kind"], "arithmetic");
    assert_eq!(eval_json["data"]["formatted"], "22");

    let eval_color = run(&["eval", "#cf4529"]);
    assert_eq!(eval_color.status.code(), Some(0));
    assert_eq!(parse_single_json_stdout(&eval_color.stdout)["data"]["kind"], "color");

    // 6. dry_run mutation does not write to clipboard DB.
    let dry_add = run(&["clipboard", "add", "preview-only", "--dry-run"]);
    assert_eq!(dry_add.status.code(), Some(0));
    assert_eq!(parse_single_json_stdout(&dry_add.stdout)["data"]["dry_run"], true);
    let list_empty = parse_single_json_stdout(&run(&["clipboard", "list"]).stdout);
    assert_eq!(list_empty["data"]["count"], 0);

    // 7. Real clipboard add, pin, search, confirm-gated delete & clear-unpinned.
    let add1 = parse_single_json_stdout(&run(&["clipboard", "add", "first-pinned", "--pinned"]).stdout);
    assert_eq!(add1["ok"], true);
    let id1 = add1["data"]["id"].as_str().expect("clip id1").to_string();

    let add2 = parse_single_json_stdout(&run(&["clipboard", "add", "second-temp"]).stdout);
    assert_eq!(add2["ok"], true);
    let id2 = add2["data"]["id"].as_str().expect("clip id2").to_string();

    let search = parse_single_json_stdout(&run(&["search", "second-temp"]).stdout);
    assert_eq!(search["ok"], true);
    assert!(search["data"]["items"].as_array().is_some_and(|arr| !arr.is_empty()));

    // Destructive delete without --confirm MUST fail with exit 1 + CONFIRMATION_REQUIRED.
    let unconfirmed_del = run(&["clipboard", "delete", &id2]);
    assert_eq!(unconfirmed_del.status.code(), Some(1));
    let unconfirmed_json = parse_single_json_stdout(&unconfirmed_del.stdout);
    assert_eq!(unconfirmed_json["error"]["code"], "CONFIRMATION_REQUIRED");

    // Confirmed delete succeeds.
    let confirmed_del = run(&["clipboard", "delete", &id2, "--confirm"]);
    assert_eq!(confirmed_del.status.code(), Some(0));
    assert_eq!(parse_single_json_stdout(&confirmed_del.stdout)["data"]["deleted"], true);

    // Toggle pin off and clear-unpinned with --confirm.
    let unpin = run(&["clipboard", "pin", &id1]);
    assert_eq!(unpin.status.code(), Some(0));
    assert_eq!(parse_single_json_stdout(&unpin.stdout)["data"]["pinned"], false);

    let clear_no_confirm = run(&["clipboard", "clear-unpinned"]);
    assert_eq!(clear_no_confirm.status.code(), Some(1));
    assert_eq!(
        parse_single_json_stdout(&clear_no_confirm.stdout)["error"]["code"],
        "CONFIRMATION_REQUIRED"
    );

    let clear_ok = run(&["clipboard", "clear-unpinned", "--confirm"]);
    assert_eq!(clear_ok.status.code(), Some(0));
    assert_eq!(parse_single_json_stdout(&clear_ok.stdout)["data"]["removed_count"], 1);

    // 8. Settings & Quicklinks mutations.
    let set_theme = run(&["settings", "set", "--theme", "dark", "--locale", "zh-CN"]);
    assert_eq!(set_theme.status.code(), Some(0));
    let got_settings = parse_single_json_stdout(&run(&["settings", "get"]).stdout);
    assert_eq!(got_settings["data"]["theme"], "dark");
    assert_eq!(got_settings["data"]["locale"], "zh-CN");

    let ql_add = run(&[
        "quicklinks",
        "add",
        "rustdoc",
        "Rust Docs",
        "https://docs.rs/releases/search?query={query}",
    ]);
    assert_eq!(ql_add.status.code(), Some(0));
    let ql_rm_unconfirmed = run(&["quicklinks", "remove", "rustdoc"]);
    assert_eq!(ql_rm_unconfirmed.status.code(), Some(1));
    assert_eq!(
        parse_single_json_stdout(&ql_rm_unconfirmed.stdout)["error"]["code"],
        "CONFIRMATION_REQUIRED"
    );
    let ql_rm = run(&["quicklinks", "remove", "rustdoc", "--confirm"]);
    assert_eq!(ql_rm.status.code(), Some(0));

    // 9. Audit trail recorded in daily rolling JSONL logs.
    let logs = run(&["logs", "--lines", "100"]);
    assert_eq!(logs.status.code(), Some(0));
    let logs_json = parse_single_json_stdout(&logs.stdout);
    let lines = logs_json["data"]["lines"].as_array().expect("log lines array");
    for expected_action in [
        "add_clipboard_text",
        "delete_clip",
        "toggle_pin_clip",
        "clear_unpinned_clips",
        "update_settings",
        "add_quicklink",
        "remove_quicklink",
    ] {
        let found = lines.iter().any(|line| {
            line["target"] == "audit"
                && line["fields"]["source"] == "cli"
                && line["fields"]["action"] == expected_action
        });
        assert!(
            found,
            "missing audit event for action '{expected_action}' in logs: {logs_json}"
        );
    }

    // 10. debug-bundle creates a valid redacted ZIP archive.
    let bundle_path = profile.join("palex-debug.zip");
    let bundle = run(&["debug-bundle", "--out", bundle_path.to_str().unwrap()]);
    assert_eq!(bundle.status.code(), Some(0));
    let bundle_json = parse_single_json_stdout(&bundle.stdout);
    assert_eq!(bundle_json["ok"], true);
    assert!(bundle_path.is_file());

    let zip_file = File::open(&bundle_path).expect("open debug zip");
    let mut archive = zip::ZipArchive::new(zip_file).expect("valid zip archive");
    let mut names = Vec::new();
    for i in 0..archive.len() {
        names.push(archive.by_index(i).expect("zip entry").name().to_string());
    }
    for required in [
        "version.json",
        "doctor.json",
        "status.json",
        "settings.redacted.json",
    ] {
        assert!(
            names.iter().any(|n| n == required),
            "missing '{required}' in debug bundle: {names:?}"
        );
    }
    assert!(
        names.iter().any(|n| n.starts_with("logs/app.jsonl")),
        "missing rolling JSONL log in debug bundle: {names:?}"
    );

    // 11. Legacy PALEX_DATA_DIR env alias works identically for profile isolation.
    let legacy_dir = temp_profile("legacy-env");
    let legacy_out = Command::new(env!("CARGO_BIN_EXE_palex"))
        .env_remove("PALEX_PROFILE")
        .env("PALEX_DATA_DIR", &legacy_dir)
        .args(["--json", "doctor"])
        .output()
        .expect("spawn with PALEX_DATA_DIR");
    assert_eq!(legacy_out.status.code(), Some(0));
    let legacy_json = parse_single_json_stdout(&legacy_out.stdout);
    assert_eq!(legacy_json["ok"], true);
    assert_eq!(legacy_json["data"]["isolated"], true);

    // 12. mcp --print-config outputs valid copy-paste client snippet.
    #[cfg(feature = "mcp")]
    {
        let cfg_out = Command::new(env!("CARGO_BIN_EXE_palex"))
            .args(["mcp", "--print-config"])
            .output()
            .expect("spawn mcp --print-config");
        assert_eq!(cfg_out.status.code(), Some(0));
        let cfg_json = parse_single_json_stdout(&cfg_out.stdout);
        assert!(cfg_json["mcpServers"]["palex"]["command"].as_str().is_some());
        assert_eq!(cfg_json["mcpServers"]["palex"]["args"], serde_json::json!(["mcp"]));
    }

    let _ = std::fs::remove_dir_all(&profile);
    let _ = std::fs::remove_dir_all(&legacy_dir);
}
