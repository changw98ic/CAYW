#![cfg(unix)]
//! OS sandbox (`srt`) wrapping for profile processes.
//!
//! The fake-`srt` tests run everywhere and check the wiring, fail-closed and
//! audit behaviour. `real_srt_*` tests launch the actual `sandbox-runtime`
//! when `srt` is on `PATH`; set `CAYW_REQUIRE_SRT_TESTS=1` to make its absence
//! a failure instead of a reported skip.

use async_trait::async_trait;
use cayw_ai::CancellationToken;
use cayw_codemode::{CapabilityError, CapabilityHost};
use cayw_host::{
    AuditSink, Host, HostConfig, PermissionGate, Profile, ProfileKind, SandboxConfig, SandboxMode,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

static NEXT: AtomicU64 = AtomicU64::new(0);
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!(
                "cayw-host-sandbox-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir(&path).unwrap();
        fs::create_dir(path.join("ws")).unwrap();
        fs::create_dir(path.join("outside")).unwrap();
        Self(path)
    }
    fn ws(&self) -> PathBuf {
        self.0.join("ws")
    }
    fn outside(&self) -> PathBuf {
        self.0.join("outside")
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Allow;
#[async_trait]
impl PermissionGate for Allow {
    async fn authorize(
        &self,
        _: &str,
        _: &Value,
        _: CancellationToken,
    ) -> Result<(), CapabilityError> {
        Ok(())
    }
}
#[derive(Default)]
struct Audit(Mutex<Vec<Value>>);
#[async_trait]
impl AuditSink for Audit {
    async fn started(&self, name: &str, _: &Value) -> Result<String, CapabilityError> {
        let mut records = self.0.lock().unwrap();
        let id = records.len().to_string();
        records.push(json!({"id":id,"phase":"running","name":name}));
        Ok(id)
    }
    async fn settled(
        &self,
        id: &str,
        result: &Result<Value, CapabilityError>,
    ) -> Result<(), CapabilityError> {
        self.0.lock().unwrap().push(match result {
            Ok(value) => json!({"id":id,"phase":"succeeded","value":value}),
            Err(error) => json!({"id":id,"phase":if error.outcome_unknown {"unknown"} else {"failed"},"message":error.message}),
        });
        Ok(())
    }
    fn dropped(&self, id: &str) -> Result<(), CapabilityError> {
        self.0
            .lock()
            .unwrap()
            .push(json!({"id":id,"phase":"unknown","dropped":true}));
        Ok(())
    }
}

fn shell_profile(script: &str) -> Profile {
    Profile {
        kind: ProfileKind::Test,
        program: "/bin/sh".into(),
        args: vec!["-c".into(), script.into()],
        env: BTreeMap::new(),
        timeout: Some(Duration::from_secs(60)),
        max_output_bytes: Some(64 * 1024),
        allow_filter: false,
        io: cayw_device::ProcessIo::Pipes,
    }
}

fn config(sandbox: SandboxConfig, profiles: &[(&str, Profile)]) -> HostConfig {
    HostConfig {
        profiles: profiles
            .iter()
            .map(|(name, profile)| ((*name).to_string(), profile.clone()))
            .collect(),
        sandbox,
        ..Default::default()
    }
}

fn host(root: &Path, config: HostConfig) -> (Host, Arc<Audit>) {
    let audit = Arc::new(Audit::default());
    (
        Host::new(root, Arc::new(Allow), audit.clone(), config).unwrap(),
        audit,
    )
}

async fn run(host: &Host, profile: &str) -> Result<Value, CapabilityError> {
    host.call(
        "test.run",
        json!({"profile": profile}),
        CancellationToken::new(),
    )
    .await
}

/// A stand-in `srt` that records how it was invoked, then runs the command
/// after `--` without any sandbox. It checks only the CAYW side of the wiring.
fn fake_srt(dir: &Path) -> PathBuf {
    let path = dir.join("fake-srt");
    fs::write(
        &path,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > srt-argv\ncp \"$2\" srt-settings.json\nshift 3\nexec \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[tokio::test]
async fn off_mode_records_that_no_sandbox_was_enforced() {
    let scratch = Scratch::new();
    let (host, audit) = host(
        &scratch.ws(),
        config(
            SandboxConfig {
                mode: SandboxMode::Off,
                ..Default::default()
            },
            &[("p", shell_profile("echo ok"))],
        ),
    );
    let value = run(&host, "p").await.unwrap();
    assert_eq!(value["stdout"], "ok\n");
    assert_eq!(
        value["sandbox"],
        json!({"mode":"off","enforced":false,"reason":"sandbox disabled by configuration"})
    );
    let records = audit.0.lock().unwrap();
    assert_eq!(
        records.last().unwrap()["value"]["sandbox"]["enforced"],
        false
    );
}

#[tokio::test]
async fn required_mode_without_srt_fails_before_launch() {
    let scratch = Scratch::new();
    let marker = scratch.ws().join("launched");
    let sandbox = SandboxConfig {
        mode: SandboxMode::Required,
        srt_program: Some(scratch.0.join("missing-srt")),
        ..Default::default()
    };
    let (host, audit) = host(
        &scratch.ws(),
        config(sandbox, &[("p", shell_profile("echo x > launched"))]),
    );
    let error = run(&host, "p").await.unwrap_err();
    assert!(!error.outcome_unknown, "{error:?}");
    assert!(
        error
            .message
            .starts_with("sandbox is required but unavailable: srt at "),
        "{}",
        error.message
    );
    assert!(!marker.exists());
    let records = audit.0.lock().unwrap();
    assert_eq!(records.last().unwrap()["phase"], "failed");
}

#[tokio::test]
async fn default_mode_is_auto_and_runs_unsandboxed_with_a_record_when_srt_is_missing() {
    let scratch = Scratch::new();
    assert_eq!(SandboxConfig::default().mode, SandboxMode::Auto);
    let sandbox = SandboxConfig {
        srt_program: Some(scratch.0.join("missing-srt")),
        ..Default::default()
    };
    let (host, audit) = host(
        &scratch.ws(),
        config(sandbox, &[("p", shell_profile("echo ok"))]),
    );
    let value = run(&host, "p").await.unwrap();
    assert_eq!(value["stdout"], "ok\n");
    assert_eq!(value["sandbox"]["mode"], "auto");
    assert_eq!(value["sandbox"]["enforced"], false);
    assert!(
        value["sandbox"]["reason"]
            .as_str()
            .unwrap()
            .starts_with("srt unavailable: srt at "),
        "{value}"
    );
    assert_eq!(
        audit.0.lock().unwrap().last().unwrap()["value"]["sandbox"],
        value["sandbox"]
    );
}

#[tokio::test]
async fn auto_mode_without_srt_runs_unsandboxed_and_says_so_in_the_audit() {
    let scratch = Scratch::new();
    let sandbox = SandboxConfig {
        mode: SandboxMode::Auto,
        srt_program: Some(scratch.0.join("missing-srt")),
        ..Default::default()
    };
    let (host, audit) = host(
        &scratch.ws(),
        config(sandbox, &[("p", shell_profile("echo ok"))]),
    );
    let value = run(&host, "p").await.unwrap();
    assert_eq!(value["stdout"], "ok\n");
    assert_eq!(value["sandbox"]["mode"], "auto");
    assert_eq!(value["sandbox"]["enforced"], false);
    assert!(
        value["sandbox"]["reason"]
            .as_str()
            .unwrap()
            .starts_with("srt unavailable: srt at "),
        "{value}"
    );
    let records = audit.0.lock().unwrap();
    assert_eq!(
        records.last().unwrap()["value"]["sandbox"],
        value["sandbox"]
    );
}

#[tokio::test]
async fn enforced_launch_goes_through_srt_with_workspace_only_writes_and_no_network() {
    let scratch = Scratch::new();
    let srt = fake_srt(&scratch.0);
    let sandbox = SandboxConfig {
        mode: SandboxMode::Required,
        srt_program: Some(srt.clone()),
        ..Default::default()
    };
    let (host, audit) = host(
        &scratch.ws(),
        config(
            sandbox,
            &[("p", shell_profile("echo \"tmp=$TMPDIR\"; exit 4"))],
        ),
    );
    let value = run(&host, "p").await.unwrap();
    assert_eq!(value["exit_code"], 4);
    assert_eq!(value["sandbox"]["enforced"], true);
    assert_eq!(value["sandbox"]["backend"], "srt");
    assert_eq!(value["sandbox"]["srt"], json!(srt.to_string_lossy()));
    assert_eq!(value["sandbox"]["allowed_domains"], json!([]));
    let allow_write = value["sandbox"]["allow_write"].as_array().unwrap().clone();
    // Workspace, private temp directory, then the default toolchain caches.
    let caches: Vec<Value> = cayw_host::default_tool_cache_dirs()
        .iter()
        .map(|path| json!(path.to_string_lossy()))
        .collect();
    assert_eq!(allow_write.len(), 2 + caches.len());
    assert_eq!(allow_write[0], json!(scratch.ws().to_string_lossy()));
    assert_eq!(&allow_write[2..], &caches[..]);
    let tmp = allow_write[1].as_str().unwrap().to_string();
    assert_eq!(value["stdout"], format!("tmp={tmp}\n"));
    // The lease is removed once the process has finished.
    assert!(!Path::new(&tmp).exists());

    let argv = fs::read_to_string(scratch.ws().join("srt-argv")).unwrap();
    let argv: Vec<&str> = argv.lines().collect();
    assert_eq!(argv[0], "--settings");
    assert_eq!(
        &argv[2..5],
        ["--", "/usr/bin/env", &format!("TMPDIR={tmp}")]
    );
    assert_eq!(
        argv[5],
        fs::canonicalize("/bin/sh").unwrap().to_string_lossy()
    );
    assert_eq!(argv[6], "-c");
    let settings: Value =
        serde_json::from_slice(&fs::read(scratch.ws().join("srt-settings.json")).unwrap()).unwrap();
    assert_eq!(settings["network"]["allowedDomains"], json!([]));
    assert_eq!(settings["filesystem"]["allowWrite"], json!(allow_write));
    let records = audit.0.lock().unwrap();
    assert_eq!(
        records.last().unwrap()["value"]["sandbox"]["enforced"],
        true
    );
}

#[tokio::test]
async fn renamed_workspace_uses_the_current_path_of_the_held_root() {
    let scratch = Scratch::new();
    let srt = fake_srt(&scratch.0);
    let sandbox = SandboxConfig {
        mode: SandboxMode::Required,
        srt_program: Some(srt),
        ..Default::default()
    };
    let (host, _) = host(
        &scratch.ws(),
        config(sandbox, &[("p", shell_profile("echo x > launched"))]),
    );
    fs::rename(scratch.ws(), scratch.0.join("moved")).unwrap();
    fs::create_dir(scratch.ws()).unwrap();
    let value = run(&host, "p").await.unwrap();
    assert_eq!(value["exit_code"], 0, "{value}");
    assert_eq!(value["sandbox"]["enforced"], true);
    let allow_write = value["sandbox"]["allow_write"].as_array().unwrap();
    let workspace = allow_write[0].as_str().unwrap();
    assert_eq!(
        fs::canonicalize(workspace).unwrap(),
        fs::canonicalize(scratch.0.join("moved")).unwrap(),
        "{value}"
    );
    assert!(scratch.0.join("moved/launched").exists());
    assert!(!scratch.ws().join("launched").exists());
    // The fake srt recorded its settings in the held (moved) directory.
    let settings: Value =
        serde_json::from_slice(&fs::read(scratch.0.join("moved/srt-settings.json")).unwrap())
            .unwrap();
    assert_eq!(settings["filesystem"]["allowWrite"][0], json!(workspace));
}

#[cfg(unix)]
#[tokio::test]
async fn unexecutable_profile_program_stays_a_known_failure_when_sandboxed() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = Scratch::new();
    let srt = fake_srt(&scratch.0);
    let denied = scratch.ws().join("denied");
    fs::write(&denied, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&denied, fs::Permissions::from_mode(0o600)).unwrap();
    let mut profile = shell_profile("");
    profile.program = denied;
    profile.args = vec![];
    let sandbox = SandboxConfig {
        mode: SandboxMode::Required,
        srt_program: Some(srt),
        ..Default::default()
    };
    let (host, audit) = host(&scratch.ws(), config(sandbox, &[("p", profile)]));
    let error = run(&host, "p").await.unwrap_err();
    assert!(!error.outcome_unknown, "{error:?}");
    assert!(
        error.message.starts_with("launch process: cannot execute "),
        "{}",
        error.message
    );
    assert!(!scratch.ws().join("srt-argv").exists());
    assert_eq!(audit.0.lock().unwrap().last().unwrap()["phase"], "failed");
}

#[test]
fn sandbox_config_is_validated_and_only_required_rejects_terminal_handoffs() {
    let scratch = Scratch::new();
    let invalid = config(
        SandboxConfig {
            mode: SandboxMode::Auto,
            allow_write: vec!["relative".into()],
            ..Default::default()
        },
        &[],
    );
    let error = Host::new(
        scratch.ws(),
        Arc::new(Allow),
        Arc::new(Audit::default()),
        invalid,
    )
    .err()
    .unwrap();
    assert!(
        error
            .message
            .contains("allow_write entry must be an absolute path")
    );
    let terminal = |mode: SandboxMode, srt: Option<PathBuf>| {
        let mut config = config(
            SandboxConfig {
                mode,
                srt_program: srt,
                ..Default::default()
            },
            &[],
        );
        config.terminal_handoffs = Some(cayw_host::TerminalConfig {
            profiles: BTreeMap::from([("t".into(), shell_profile("true"))]),
            limits: Default::default(),
        });
        Host::new(
            scratch.ws(),
            Arc::new(Allow),
            Arc::new(Audit::default()),
            config,
        )
    };
    let srt = fake_srt(&scratch.0);
    let missing = scratch.0.join("missing-srt");
    // Default Auto, with or without srt, and explicit Off keep terminal handoffs.
    for srt in [None, Some(srt.clone()), Some(missing.clone())] {
        terminal(SandboxConfig::default().mode, srt).unwrap();
    }
    terminal(SandboxMode::Off, Some(srt.clone())).unwrap();
    // Only the explicit demand for an enforced sandbox rejects them.
    for srt in [Some(srt), Some(missing)] {
        let error = terminal(SandboxMode::Required, srt).err().unwrap();
        assert_eq!(
            error.message,
            "sandbox does not cover terminal handoffs; disable one of them"
        );
    }
}

fn terminal_profile() -> Profile {
    Profile {
        io: cayw_device::ProcessIo::Pipes,
        ..shell_profile("true")
    }
}

async fn exec_terminal(host: &Host) -> Result<Value, CapabilityError> {
    host.call(
        "exec_command",
        json!({"profile": "t"}),
        CancellationToken::new(),
    )
    .await
}

async fn wait_terminal(host: &Host, started: &Value) {
    let waited = host
        .call(
            "write_stdin",
            json!({
                "session_id": started["session_id"].clone(),
                "action": "wait",
                "request_id": "wait-exit",
                "wait_ms": 10_000,
            }),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(waited["status"]["state"], "exited", "{waited}");
}

fn terminal_config(sandbox: SandboxConfig) -> HostConfig {
    let mut config = config(sandbox, &[]);
    config.terminal_handoffs = Some(cayw_host::TerminalConfig {
        profiles: BTreeMap::from([("t".into(), terminal_profile())]),
        limits: Default::default(),
    });
    config
}

#[tokio::test]
async fn auto_with_srt_keeps_terminal_handoffs_and_audits_them_as_not_sandboxed() {
    let scratch = Scratch::new();
    let srt = fake_srt(&scratch.0);
    let (host, audit) = host(
        &scratch.ws(),
        terminal_config(SandboxConfig {
            mode: SandboxMode::Auto,
            srt_program: Some(srt),
            ..Default::default()
        }),
    );
    let value = exec_terminal(&host).await.unwrap();
    assert!(
        value["session_id"].as_str().unwrap().starts_with("term-"),
        "{value}"
    );
    assert_eq!(
        value["sandbox"],
        json!({
            "mode": "auto",
            "enforced": false,
            "reason": "terminal handoffs are not covered by the OS sandbox",
        })
    );
    {
        let records = audit.0.lock().unwrap();
        let settled = records
            .iter()
            .find(|record| record["phase"] == "succeeded")
            .expect("exec_command settled");
        assert_eq!(settled["value"]["sandbox"], value["sandbox"]);
    }
    wait_terminal(&host, &value).await;
    host.drain_processes().await.unwrap();
}

#[tokio::test]
async fn auto_without_srt_keeps_terminal_handoffs_and_records_them_as_not_sandboxed() {
    let scratch = Scratch::new();
    let (host, _) = host(
        &scratch.ws(),
        terminal_config(SandboxConfig {
            srt_program: Some(scratch.0.join("missing-srt")),
            ..Default::default()
        }),
    );
    let value = exec_terminal(&host).await.unwrap();
    assert_eq!(
        value["sandbox"],
        json!({
            "mode": "auto",
            "enforced": false,
            "reason": "terminal handoffs are not covered by the OS sandbox",
        })
    );
    wait_terminal(&host, &value).await;
    host.drain_processes().await.unwrap();
}

/// Real `srt` from PATH, or `None` when this machine has none.
fn real_srt() -> Option<PathBuf> {
    let resolved = SandboxConfig {
        mode: SandboxMode::Required,
        ..Default::default()
    }
    .resolve();
    match resolved.launcher_program() {
        Some(_) => Some(PathBuf::from("srt")),
        None if std::env::var_os("CAYW_REQUIRE_SRT_TESTS").is_some() => panic!(
            "CAYW_REQUIRE_SRT_TESTS is set but srt is unavailable: {}",
            resolved.unavailable_reason().unwrap_or("unknown")
        ),
        None => {
            eprintln!(
                "real srt not run: {}",
                resolved.unavailable_reason().unwrap_or("unknown")
            );
            None
        }
    }
}

#[tokio::test]
async fn real_srt_blocks_outside_writes_and_unlisted_network_but_runs_normal_work() {
    if real_srt().is_none() {
        return;
    }
    let scratch = Scratch::new();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let outside = scratch.outside().join("escaped");
    let script = format!(
        "echo inside > inside.txt && echo inside-ok; \
         echo t > \"$TMPDIR/t\" && echo tmp-ok; \
         if echo escaped > '{outside}' 2>/dev/null; then echo WROTE-OUTSIDE; else echo outside-denied; fi; \
         if /usr/bin/curl -sS -m 10 -o /dev/null http://127.0.0.1:{port}/ 2>/dev/null; then echo LOOPBACK-REACHED; else echo loopback-denied; fi; \
         code=$(/usr/bin/curl -s -m 10 -o /dev/null -w '%{{http_code}}' http://example.com/); echo \"proxy=$code\"",
        outside = outside.display()
    );
    let sandbox = SandboxConfig {
        mode: SandboxMode::Required,
        ..Default::default()
    };
    let (host, audit) = host(
        &scratch.ws(),
        config(
            sandbox,
            &[
                ("work", shell_profile(&script)),
                ("status", shell_profile("exit 3")),
            ],
        ),
    );
    let value = run(&host, "work").await.unwrap();
    let stdout = value["stdout"].as_str().unwrap();
    assert_eq!(value["exit_code"], 0, "{value}");
    assert_eq!(value["sandbox"]["enforced"], true, "{value}");
    assert_eq!(
        stdout, "inside-ok\ntmp-ok\noutside-denied\nloopback-denied\nproxy=403\n",
        "{value}"
    );
    assert_eq!(
        fs::read_to_string(scratch.ws().join("inside.txt")).unwrap(),
        "inside\n"
    );
    assert!(!outside.exists());
    assert!(
        matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
        "sandboxed process reached a host loopback listener"
    );
    let status = run(&host, "status").await.unwrap();
    assert_eq!(status["exit_code"], 3);
    assert_eq!(status["sandbox"]["enforced"], true);
    host.drain_processes().await.unwrap();
    assert_eq!(audit.0.lock().unwrap().len(), 4);
}

/// Needs real `srt` and Internet access to example.com, so it runs only when
/// `CAYW_SRT_NETWORK_TESTS=1`; otherwise it reports that it did not run.
#[tokio::test]
async fn real_srt_allows_only_listed_domains_when_network_tests_are_enabled() {
    if std::env::var_os("CAYW_SRT_NETWORK_TESTS").is_none() {
        eprintln!("real srt network allowlist not run: set CAYW_SRT_NETWORK_TESTS=1");
        return;
    }
    assert!(
        real_srt().is_some(),
        "CAYW_SRT_NETWORK_TESTS requires srt on PATH"
    );
    let scratch = Scratch::new();
    let script = "for url in https://example.com/ https://www.iana.org/; do \
         code=$(/usr/bin/curl -s -m 20 -o /dev/null -w '%{http_code}' \"$url\"); echo \"$url=$code\"; done";
    let sandbox = SandboxConfig {
        mode: SandboxMode::Required,
        allowed_domains: vec!["example.com".into()],
        ..Default::default()
    };
    let (host, _) = host(
        &scratch.ws(),
        config(sandbox, &[("net", shell_profile(script))]),
    );
    let value = run(&host, "net").await.unwrap();
    assert_eq!(value["sandbox"]["allowed_domains"], json!(["example.com"]));
    assert_eq!(
        value["stdout"], "https://example.com/=200\nhttps://www.iana.org/=000\n",
        "{value}"
    );
    host.drain_processes().await.unwrap();
}
