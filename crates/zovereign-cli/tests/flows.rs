//! End-to-end flows: the real binary against a stateful fake Docker.

use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn executable(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions).unwrap();
    }
    #[cfg(not(unix))]
    let _ = path;
}

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "zov-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("home")).unwrap();
        fs::create_dir_all(root.join("launchd")).unwrap();
        fs::create_dir_all(root.join("systemd")).unwrap();

        let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fake_docker.py");
        let docker = root.join("bin").join("docker");
        fs::copy(fake, &docker).unwrap();
        executable(&docker);
        for name in ["launchctl", "systemctl"] {
            let script = root.join("bin").join(name);
            fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
            executable(&script);
        }
        Self { root }
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    fn base_env(&self) -> Vec<(String, String)> {
        let path = format!(
            "{}:{}",
            self.root.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        vec![
            ("PATH".into(), path),
            (
                "ZOVEREIGN_CONFIG_DIR".into(),
                self.home().display().to_string(),
            ),
            (
                "ZOVEREIGN_LAUNCHD_DIR".into(),
                self.root.join("launchd").display().to_string(),
            ),
            (
                "ZOVEREIGN_SYSTEMD_DIR".into(),
                self.root.join("systemd").display().to_string(),
            ),
            (
                "FAKE_DOCKER_STATE".into(),
                self.root.join("docker-state.json").display().to_string(),
            ),
            (
                "FAKE_DOCKER_LOG".into(),
                self.root.join("docker-args.log").display().to_string(),
            ),
            ("NO_COLOR".into(), "1".into()),
        ]
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_with(args, &[])
    }

    fn run_with(&self, args: &[&str], extra: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zovereign"));
        command.args(args).stdin(Stdio::null());
        for (key, value) in self.base_env() {
            command.env(key, value);
        }
        for (key, value) in extra {
            command.env(key, value);
        }
        command.output().expect("failed to run zovereign")
    }

    fn state(&self) -> Value {
        let path = self.root.join("docker-state.json");
        fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_else(|| json!({}))
    }

    /// Merge top-level keys into the fake Docker state.
    fn seed(&self, patch: Value) {
        let mut state = self.state();
        if !state.is_object() {
            state = json!({});
        }
        for (key, value) in patch.as_object().unwrap() {
            state[key] = value.clone();
        }
        fs::write(
            self.root.join("docker-state.json"),
            serde_json::to_string_pretty(&state).unwrap(),
        )
        .unwrap();
    }

    fn installation(&self) -> Value {
        fs::read_to_string(self.home().join("installation.json"))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_else(|| json!({}))
    }

    fn calls(&self) -> Vec<Vec<String>> {
        fs::read_to_string(self.root.join("docker-args.log"))
            .map(|text| {
                text.lines()
                    .filter_map(|line| serde_json::from_str::<Vec<String>>(line).ok())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn install(&self) -> Output {
        self.run(&["install", "-y", "--min-free-gb", "0"])
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).to_string()
}

fn combined(output: &Output) -> String {
    format!(
        "{}{}",
        stdout(output),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn code(output: &Output) -> i32 {
    output.status.code().unwrap_or(-1)
}

#[test]
fn check_reports_capabilities() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(&["check", "--min-free-gb", "0"]);
    assert_eq!(code(&output), 0, "{}", combined(&output));
    let text = stdout(&output);
    assert!(text.contains("docker"), "{text}");
    assert!(text.contains("architecture"), "{text}");
    assert!(text.contains("This machine can run zovereign"), "{text}");
}

#[test]
fn check_fails_when_the_disk_is_too_small() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(&["check", "--min-free-gb", "100000"]);
    assert_eq!(code(&output), 3, "{}", combined(&output));
    assert!(stdout(&output).contains("storage"), "{}", stdout(&output));
}

#[test]
fn check_reports_an_absent_engine() {
    let sandbox = Sandbox::new();
    sandbox.seed(json!({"fail_engine": true}));
    let output = sandbox.run(&["check", "--min-free-gb", "0"]);
    assert_eq!(code(&output), 3, "{}", combined(&output));
    assert!(
        stdout(&output).contains("not reachable"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn install_refuses_without_confirmation_in_a_pipeline() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(&["install", "--min-free-gb", "0"]);
    assert_eq!(code(&output), 1, "{}", combined(&output));
    assert!(
        combined(&output).contains("non-interactive"),
        "{}",
        combined(&output)
    );
    assert!(sandbox.calls().is_empty(), "nothing should reach docker");
}

#[test]
fn install_dry_run_changes_nothing() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(&["install", "-y", "--min-free-gb", "0", "--dry-run"]);
    assert_eq!(code(&output), 0, "{}", combined(&output));
    assert!(
        stdout(&output).contains("Dry run complete"),
        "{}",
        stdout(&output)
    );
    assert!(
        sandbox
            .state()
            .get("containers")
            .and_then(Value::as_object)
            .is_none_or(|items| items.is_empty()),
        "a dry run must not create a container"
    );
}

#[test]
fn install_creates_the_volume_container_and_state() {
    let sandbox = Sandbox::new();
    let output = sandbox.install();
    assert_eq!(code(&output), 0, "{}", combined(&output));
    let state = sandbox.state();
    assert!(
        state["containers"]["zovereign"]["Config"]["Labels"]["dev.zovereign.managed"]
            .as_str()
            .map(|value| value == "1")
            .unwrap_or(false)
    );
    assert!(state["volumes"]["zovereign-data"].is_object());
    let installation = sandbox.installation();
    assert!(installation["runtime"]["digest"]
        .as_str()
        .unwrap_or("")
        .starts_with("sha256:"));
    assert_eq!(
        installation["config"]["image"],
        "ghcr.io/zcashlabs/zovereign:latest"
    );
    assert_eq!(installation["engine_id"], "engine-1");
}

#[test]
fn install_always_mounts_a_named_volume() {
    let sandbox = Sandbox::new();
    sandbox.install();
    let run = sandbox
        .calls()
        .into_iter()
        .find(|call| call[0] == "run" && call.contains(&"-d".to_string()))
        .expect("no docker run");
    let joined = run.join(" ");
    assert!(joined.contains("type=volume,src=zovereign-data,dst=/data"));
    assert!(!joined.contains(" -v "), "{joined}");
    assert!(joined.contains("--restart unless-stopped"));
}

#[test]
fn install_fails_fast_when_the_bootstrap_reports_an_error() {
    let sandbox = Sandbox::new();
    sandbox.seed(json!({
        "health": "unhealthy",
        "probe": {"status": {"phase": "error", "message": "Insufficient free disk", "updated_at": now()}}
    }));
    let output = sandbox.install();
    assert_eq!(code(&output), 1, "{}", combined(&output));
    assert!(
        combined(&output).contains("reported an error"),
        "{}",
        combined(&output)
    );
    assert!(
        !stdout(&output).contains("[5/5] Ready"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn install_reports_a_timeout_without_claiming_success() {
    let sandbox = Sandbox::new();
    sandbox.seed(json!({
        "health": "starting",
        "probe": {"status": {"phase": "downloading", "completed_bytes": 1, "total_bytes": 200,
                             "updated_at": now()}}
    }));
    let output = sandbox.run(&["install", "-y", "--min-free-gb", "0", "--timeout", "1"]);
    assert_eq!(code(&output), 0, "{}", combined(&output));
    assert!(
        combined(&output).contains("still running"),
        "{}",
        combined(&output)
    );
    assert!(
        !stdout(&output).contains("[5/5] Ready"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn status_json_reports_progress_and_components() {
    let sandbox = Sandbox::new();
    sandbox.install();
    sandbox.seed(json!({
        "probe": {
            "status": {"phase": "downloading", "service": "zakura",
                       "completed_bytes": 128 * 1024 * 1024, "total_bytes": 256 * 1024 * 1024,
                       "bytes_per_second": 5 * 1024 * 1024, "eta_seconds": 120, "updated_at": now()},
            "components": {"zakura": {"present": true, "marker": false, "valid": false},
                            "lightwalletd": {"present": true, "marker": true, "valid": true}}
        }
    }));
    let output = sandbox.run(&["status", "--json"]);
    assert_eq!(code(&output), 0, "{}", combined(&output));
    let report: Value = serde_json::from_str(&stdout(&output)).expect("status is JSON");
    assert_eq!(report["installed"], true);
    assert_eq!(report["container"]["running"], true);
    assert_eq!(report["progress"]["phase"], "downloading");
    assert_eq!(report["components"]["lightwalletd"]["valid"], true);
    assert_eq!(report["progress"]["completed_bytes"], 128 * 1024 * 1024);
}

#[test]
fn status_accepts_the_older_progress_schema() {
    let sandbox = Sandbox::new();
    sandbox.install();
    sandbox.seed(json!({
        "probe": {"status": {"phase": "download", "kind": "zakura", "done_bytes": 5,
                             "total_bytes": 10, "bytes_per_second": 1, "eta_seconds": 5}}
    }));
    let output = sandbox.run(&["status", "--json"]);
    let report: Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(report["progress"]["service"], "zakura");
    assert_eq!(report["progress"]["completed_bytes"], 5);
}

#[test]
fn status_explains_that_nothing_is_installed() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(&["status"]);
    assert_eq!(code(&output), 1);
    assert!(
        stdout(&output).contains("not installed"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn doctor_on_a_clean_machine_says_not_installed() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(&["doctor", "--min-free-gb", "0"]);
    assert_eq!(code(&output), 0, "{}", combined(&output));
    assert!(
        stdout(&output).contains("not installed"),
        "{}",
        stdout(&output)
    );
    assert!(
        !stdout(&output).contains("Recreate it"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn doctor_reports_an_incomplete_database() {
    let sandbox = Sandbox::new();
    sandbox.install();
    sandbox.seed(json!({
        "health": "unhealthy",
        "probe": {"components": {
            "zakura": {"present": true, "marker": true, "valid": false, "detail": "database missing or incomplete"},
            "lightwalletd": {"present": true, "marker": true, "valid": true, "detail": "database present"}}}
    }));
    let output = sandbox.run(&["doctor", "--min-free-gb", "0"]);
    assert_eq!(code(&output), 4, "{}", combined(&output));
    assert!(
        stdout(&output).contains("zakura database is incomplete"),
        "{}",
        stdout(&output)
    );
    assert!(
        stdout(&output).contains("zovereign repair"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn repair_resets_only_the_broken_component() {
    let sandbox = Sandbox::new();
    sandbox.install();
    sandbox.seed(json!({
        "health": "healthy",
        "probe": {"components": {
            "zakura": {"present": true, "marker": true, "valid": false, "detail": "database missing or incomplete"},
            "lightwalletd": {"present": true, "marker": true, "valid": true, "detail": "database present"}}}
    }));
    let output = sandbox.run(&["repair", "-y", "--timeout", "1"]);
    assert_eq!(code(&output), 0, "{}", combined(&output));
    let state = sandbox.state();
    assert_eq!(state["deleted"], json!(["/data/zakura"]));
    assert!(
        state["volumes"]["zovereign-data"].is_object(),
        "the volume must survive"
    );
    assert!(
        state["containers"]["zovereign"].is_object(),
        "the container must be recreated"
    );
}

#[test]
fn repair_starts_a_stopped_container_without_deleting_data() {
    let sandbox = Sandbox::new();
    sandbox.install();
    sandbox.run(&["stop"]);
    sandbox.seed(json!({
        "probe": {"components": {
            "zakura": {"present": true, "marker": true, "valid": true},
            "lightwalletd": {"present": true, "marker": true, "valid": true}}}
    }));
    let output = sandbox.run(&["repair", "-y", "--timeout", "1"]);
    assert_eq!(code(&output), 0, "{}", combined(&output));
    let state = sandbox.state();
    assert_eq!(state["deleted"], json!([]));
    assert_eq!(state["containers"]["zovereign"]["State"]["Running"], true);
}

#[test]
fn repair_never_recreates_without_the_image_locally() {
    let sandbox = Sandbox::new();
    sandbox.install();
    let after_install = sandbox.calls().len();
    let mut state = sandbox.state();
    state["images"] = json!({});
    state["containers"]["zovereign"]["State"]["Running"] = json!(false);
    state["containers"]["zovereign"]["State"]["Status"] = json!("exited");
    state["containers"]["zovereign"]["RestartCount"] = json!(9);
    fs::write(
        sandbox.root.join("docker-state.json"),
        serde_json::to_string(&state).unwrap(),
    )
    .unwrap();
    sandbox.seed(json!({
        "probe": {"components": {
            "zakura": {"present": true, "marker": true, "valid": true},
            "lightwalletd": {"present": true, "marker": true, "valid": true}}}
    }));
    let output = sandbox.run(&["repair", "-y", "--timeout", "1"]);
    assert_eq!(code(&output), 1, "{}", combined(&output));
    assert!(
        combined(&output).contains("not available locally"),
        "{}",
        combined(&output)
    );
    assert!(
        sandbox.state()["containers"]["zovereign"].is_object(),
        "a failed recreate must leave the container in place"
    );
    assert!(
        !sandbox.calls()[after_install..]
            .iter()
            .any(|call| call[0] == "pull"),
        "repair must never pull"
    );
}

#[test]
fn update_reports_when_already_current() {
    let sandbox = Sandbox::new();
    sandbox.install();
    let output = sandbox.run(&["update", "-y"]);
    assert_eq!(code(&output), 0, "{}", combined(&output));
    assert!(
        stdout(&output).contains("Already up to date"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn update_recreates_on_a_new_digest_and_keeps_the_volume() {
    let sandbox = Sandbox::new();
    sandbox.install();
    let output = sandbox.run_with(
        &["update", "-y", "--timeout", "1"],
        &[("FAKE_DOCKER_PULL_DIGEST", "sha256:bbbb2222")],
    );
    assert_eq!(code(&output), 0, "{}", combined(&output));
    assert!(
        stdout(&output).contains("update available"),
        "{}",
        stdout(&output)
    );
    let state = sandbox.state();
    assert!(state["volumes"]["zovereign-data"].is_object());
    let installation = sandbox.installation();
    assert_eq!(installation["runtime"]["digest"], "sha256:bbbb2222");
    assert_eq!(
        installation["runtime"]["previous_image"],
        "ghcr.io/zcashlabs/zovereign:latest"
    );
}

#[test]
fn update_blocks_on_a_database_major_change() {
    let sandbox = Sandbox::new();
    sandbox.install();
    let output = sandbox.run_with(
        &["update", "-y", "--timeout", "1"],
        &[
            ("FAKE_DOCKER_PULL_DIGEST", "sha256:cccc3333"),
            ("FAKE_DOCKER_PULL_DB_MAJOR", "31"),
        ],
    );
    assert_eq!(code(&output), 0, "{}", combined(&output));
    assert!(
        stdout(&output).contains("database major version (30 -> 31)"),
        "{}",
        stdout(&output)
    );
    assert!(
        stdout(&output).contains("re-download"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn update_refuses_without_confirmation_in_a_pipeline() {
    let sandbox = Sandbox::new();
    sandbox.install();
    let output = sandbox.run(&["update"]);
    assert_eq!(code(&output), 1, "{}", combined(&output));
    assert!(
        combined(&output).contains("non-interactive"),
        "{}",
        combined(&output)
    );
}

#[test]
fn update_check_reports_a_newer_registry_digest_without_pulling() {
    let sandbox = Sandbox::new();
    sandbox.install();
    let pulls_before = sandbox.state()["pulls"].clone();
    sandbox.seed(
        json!({"registry": {"ghcr.io/zcashlabs/zovereign:latest": {"manifests": [
        {"platform": {"os": "linux", "architecture": "arm64"}, "digest": "sha256:bbbb2222"}]}}}),
    );
    let output = sandbox.run(&["update", "--check", "--json"]);
    assert_eq!(code(&output), 0, "{}", combined(&output));
    let report: Value = serde_json::from_str(&stdout(&output)).expect("stdout must be JSON only");
    assert_eq!(report["available"], true);
    assert_eq!(report["runtime"]["available"], true);
    assert_eq!(
        report["runtime"]["remote_digest"].as_str().unwrap_or(""),
        "sha256:bbbb2222"
    );
    assert_eq!(
        sandbox.state()["pulls"],
        pulls_before,
        "--check must not pull"
    );
}

#[test]
fn update_check_reports_when_the_registry_matches() {
    let sandbox = Sandbox::new();
    sandbox.install();
    sandbox.seed(
        json!({"registry": {"ghcr.io/zcashlabs/zovereign:latest": {"manifests": [
        {"platform": {"os": "linux", "architecture": "arm64"}, "digest": "sha256:aaaa1111"}]}}}),
    );
    let output = sandbox.run(&["update", "--search", "--json"]);
    assert_eq!(code(&output), 0, "{}", combined(&output));
    let report: Value = serde_json::from_str(&stdout(&output)).expect("stdout must be JSON only");
    assert_eq!(report["available"], false);
    assert_eq!(report["runtime"]["available"], false);
}

#[test]
fn update_cli_only_reports_source_builds_as_unavailable() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(&["update", "--cli-only", "-y"]);
    assert_eq!(code(&output), 0, "{}", combined(&output));
    assert!(
        combined(&output).contains("source builds"),
        "{}",
        combined(&output)
    );
    assert!(
        !sandbox.calls().iter().any(|call| call[0] == "pull"),
        "nothing should be pulled"
    );
}

#[test]
fn update_check_reports_without_changing_anything() {
    let sandbox = Sandbox::new();
    sandbox.install();
    let before = sandbox.state();
    let output = sandbox.run_with(
        &["update", "--check"],
        &[("FAKE_DOCKER_PULL_DIGEST", "sha256:dddd4444")],
    );
    assert_eq!(code(&output), 0, "{}", combined(&output));
    assert_eq!(sandbox.state()["containers"], before["containers"]);
    assert_eq!(
        sandbox.state()["pulls"],
        before["pulls"],
        "--check must not pull"
    );
}

#[test]
fn uninstall_keeps_the_volume_by_default() {
    let sandbox = Sandbox::new();
    sandbox.install();
    let output = sandbox.run(&["uninstall", "-y"]);
    assert_eq!(code(&output), 0, "{}", combined(&output));
    let state = sandbox.state();
    assert!(state["volumes"]["zovereign-data"].is_object());
    assert!(state["containers"]["zovereign"].is_null());
}

#[test]
fn purge_removes_the_volume_only_when_asked() {
    let sandbox = Sandbox::new();
    sandbox.install();
    let output = sandbox.run(&["uninstall", "-y", "--purge"]);
    assert_eq!(code(&output), 0, "{}", combined(&output));
    assert!(sandbox.state()["volumes"]["zovereign-data"].is_null());
}

#[test]
fn service_install_writes_a_unit_that_runs_the_agent() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(&["service", "install"]);
    assert_eq!(code(&output), 0, "{}", combined(&output));
    let mut found = Vec::new();
    for dir in ["launchd", "systemd"] {
        if let Ok(entries) = fs::read_dir(sandbox.root.join(dir)) {
            for entry in entries.flatten() {
                found.push(fs::read_to_string(entry.path()).unwrap());
            }
        }
    }
    assert_eq!(found.len(), 1, "expected exactly one unit, got {found:?}");
    let unit = &found[0];
    assert!(unit.contains("agent"), "{unit}");
    assert!(unit.contains("zovereign"), "{unit}");
    assert!(
        unit.contains("Restart=always") || unit.contains("KeepAlive"),
        "the unit must restart the agent: {unit}"
    );
}

#[test]
fn agent_once_recreates_a_missing_container() {
    let sandbox = Sandbox::new();
    sandbox.install();
    sandbox.seed(json!({"containers": {}}));
    let output = sandbox.run(&["agent", "--once"]);
    assert_eq!(code(&output), 0, "{}", combined(&output));
    assert!(sandbox.state()["containers"]["zovereign"].is_object());
}

#[test]
fn no_flow_can_delete_a_volume_or_prune() {
    let sandbox = Sandbox::new();
    sandbox.install();
    for args in [
        vec!["status"],
        vec!["doctor", "--min-free-gb", "0"],
        vec!["repair", "--dry-run"],
        vec!["update", "--check"],
        vec!["service", "status"],
        vec!["start"],
        vec!["stop"],
        vec!["agent", "--once"],
    ] {
        let _ = sandbox.run(&args);
    }
    for call in sandbox.calls() {
        let text = call.join(" ");
        for forbidden in ["volume rm", "prune", "compose down", "down -v"] {
            assert!(!text.contains(forbidden), "destructive call: {text}");
        }
        if call.first().map(String::as_str) == Some("run") && call.iter().any(|arg| arg == "--rm") {
            assert!(
                call.iter().any(|arg| arg == "--pull=never"),
                "helper containers must never pull: {text}"
            );
        }
    }
}
