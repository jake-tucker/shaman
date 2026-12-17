//! Real sandboxed Chrome Headless Shell installation and launch smoke-check
//! (`#[ignore]`, gated by `SHAMAN_PREVIEW_BROWSER_SMOKE=1`).
//!
//! Downloads the pinned Chrome Headless Shell archive for this host from
//! Google's official Chrome for Testing CDN, verifies its pinned byte length
//! and SHA-256 digest, unpacks it beneath a temporary Shaman data directory,
//! executes a real sandboxed launch through `shaman server preview-browser`,
//! and verifies that a second `install` reuses the verified installation
//! without re-downloading.
//!
//! Run on Linux, macOS, or Windows with:
//!
//! ```text
//! SHAMAN_PREVIEW_BROWSER_SMOKE=1 cargo nextest run --test integration_server --run-ignored ignored-only --no-capture preview_browser_smoke::
//! ```

use std::process::Stdio;

use shaman::preview_browser::PINNED_VERSION;

const GATE: &str = "SHAMAN_PREVIEW_BROWSER_SMOKE";

fn gate_enabled() -> bool {
    std::env::var(GATE).is_ok_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
}

#[tokio::test]
#[ignore = "downloads the real pinned Chrome Headless Shell (~110-130 MiB) and runs a real sandboxed launch; set SHAMAN_PREVIEW_BROWSER_SMOKE=1"]
async fn installs_verifies_and_launches_real_sandboxed_chrome_headless_shell() {
    if !gate_enabled() {
        eprintln!("skipping preview_browser_smoke: set {GATE}=1 to run");
        return;
    }

    let state_dir = tempfile::tempdir().expect("create temporary state directory");
    let data_dir = tempfile::tempdir().expect("create temporary data directory");

    let run_cli = |args: &[&str]| {
        let state_dir = state_dir.path().to_path_buf();
        let data_dir = data_dir.path().to_path_buf();
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        async move {
            tokio::process::Command::new(env!("CARGO_BIN_EXE_shaman"))
                .args(&args)
                .env("SHAMAN_STATE_DIR", &state_dir)
                .env("SHAMAN_DATA_DIR", &data_dir)
                .env("SHAMAN_CHANNEL", "preview-browser-smoke")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .await
                .expect("run shaman server preview-browser")
        }
    };

    // 1. Fresh install + real sandboxed launch check.
    let first = run_cli(&["server", "preview-browser", "install", "--json"]).await;
    let first_stdout = String::from_utf8_lossy(&first.stdout);
    let first_stderr = String::from_utf8_lossy(&first.stderr);
    assert!(
        first.status.success(),
        "real preview browser install/diagnose failed ({:?})\nstdout:\n{first_stdout}\nstderr:\n{first_stderr}",
        first.status
    );
    let first_json: serde_json::Value =
        serde_json::from_str(&first_stdout).expect("parse install --json output");
    assert_eq!(first_json["installed"], true);
    assert_eq!(first_json["reused"], false);
    assert_eq!(first_json["diagnostics"]["ready"], true);
    assert_eq!(first_json["diagnostics"]["pinned_version"], PINNED_VERSION);

    // 2. Second install reuses the verified installation immediately.
    let second = run_cli(&["server", "preview-browser", "install", "--json"]).await;
    let second_stdout = String::from_utf8_lossy(&second.stdout);
    assert!(
        second.status.success(),
        "second install failed\nstdout:\n{second_stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&second.stderr)
    );
    let second_json: serde_json::Value =
        serde_json::from_str(&second_stdout).expect("parse second install --json output");
    assert_eq!(second_json["installed"], true);
    assert_eq!(second_json["reused"], true);
    assert_eq!(second_json["diagnostics"]["ready"], true);

    // 3. Standalone diagnose succeeds without starting any server.
    let diag = run_cli(&["server", "preview-browser", "diagnose", "--json"]).await;
    let diag_stdout = String::from_utf8_lossy(&diag.stdout);
    assert!(
        diag.status.success(),
        "diagnose failed\nstdout:\n{diag_stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&diag.stderr)
    );
    let diag_json: serde_json::Value =
        serde_json::from_str(&diag_stdout).expect("parse diagnose --json output");
    assert_eq!(diag_json["ready"], true);
    assert!(diag_json["problem"].is_null());
    let checks = diag_json["checks"]
        .as_array()
        .expect("diagnose checks array");
    assert!(
        checks
            .iter()
            .any(|check| check["name"] == "sandbox" && check["status"] == "pass"),
        "expected passing sandbox check: {checks:?}"
    );
}
