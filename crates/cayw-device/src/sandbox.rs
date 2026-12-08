//! Optional OS-level sandbox for host-launched processes, backed by Anthropic's
//! open-source `sandbox-runtime` CLI (`srt`, npm `@anthropic-ai/sandbox-runtime`).
//!
//! `srt` applies Seatbelt (`sandbox-exec`) on macOS and bubblewrap plus a
//! removed network namespace on Linux. Writes are allowed only below the paths
//! listed in the generated settings file (the workspace, one private temporary
//! directory per launch, and explicitly configured extra paths). Network access
//! goes only through `srt`'s host-side proxies, which allow nothing unless a
//! domain is listed. Reads stay unrestricted unless `deny_read` names paths:
//! this is `srt`'s own default, and it is recorded as a residual risk.
//!
//! Wrapping never weakens silently. [`SandboxMode::Required`] refuses to start
//! a process when `srt` cannot be resolved; [`SandboxMode::Auto`] starts it
//! unsandboxed only with a [`SandboxRecord`] whose `enforced` is false and whose
//! reason names the missing piece, so callers can put it into their audit
//! result. When `srt` itself cannot apply its sandbox (for example bubblewrap or
//! socat is missing on Linux) it exits non-zero without running the command;
//! that surfaces as an ordinary failed process, never as an unsandboxed run.
//!
//! macOS (Seatbelt) behaviour comes from `srt`; this module only builds the
//! command line and settings, and was validated on Linux only.

use crate::DirectoryProcessSpec;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// How a host applies the sandbox to the processes it launches.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SandboxMode {
    /// No OS sandbox. Results still carry an explicit `enforced: false` record.
    Off,
    /// Use `srt` when it resolves; otherwise run unsandboxed with a recorded reason.
    /// This is the default: a machine without `srt` keeps running as before.
    #[default]
    Auto,
    /// Use `srt`; refuse to launch when it does not resolve.
    Required,
}

impl SandboxMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::Required => "required",
        }
    }
}

/// Host-owned sandbox policy. Paths must be absolute.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SandboxConfig {
    pub mode: SandboxMode,
    /// Absolute path to `srt`. `None` searches the host process `PATH`.
    pub srt_program: Option<PathBuf>,
    /// Absolute Node.js used when `srt` is a Node script. `None` searches `PATH`.
    pub node_program: Option<PathBuf>,
    /// Extra writable paths besides the workspace and the private temp directory.
    pub allow_write: Vec<PathBuf>,
    /// Domains reachable through the `srt` proxy (`example.com`, `*.example.com`,
    /// optional `:port`). Empty means no network access.
    pub allowed_domains: Vec<String>,
    /// Paths the sandboxed process may not read.
    pub deny_read: Vec<PathBuf>,
    /// Also allow writes to the common toolchain cache directories (Cargo,
    /// rustup, npm, pnpm, Yarn, Bun) of the host user. On by default; `false`
    /// keeps writes to the workspace, the private temp directory and
    /// `allow_write` only. See [`default_tool_cache_dirs`].
    pub default_tool_caches: bool,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            mode: SandboxMode::default(),
            srt_program: None,
            node_program: None,
            allow_write: Vec::new(),
            allowed_domains: Vec::new(),
            deny_read: Vec::new(),
            default_tool_caches: true,
        }
    }
}

/// Why a sandbox configuration or launch was refused.
#[derive(Debug, thiserror::Error, Eq, PartialEq)]
pub enum SandboxError {
    #[error("invalid sandbox configuration: {0}")]
    InvalidConfig(String),
    #[error("sandbox is required but unavailable: {0}")]
    Unavailable(String),
    #[error("sandbox could not prepare the launch: {0}")]
    Prepare(String),
}

impl SandboxConfig {
    pub fn validate(&self) -> Result<(), SandboxError> {
        let absolute = |label: &str, path: &Path| {
            if path.is_absolute() && !path.as_os_str().is_empty() {
                Ok(())
            } else {
                Err(SandboxError::InvalidConfig(format!(
                    "{label} must be an absolute path"
                )))
            }
        };
        if let Some(path) = &self.srt_program {
            absolute("srt_program", path)?;
        }
        if let Some(path) = &self.node_program {
            absolute("node_program", path)?;
        }
        for path in &self.allow_write {
            absolute("allow_write entry", path)?;
            if path == Path::new("/") {
                return Err(SandboxError::InvalidConfig(
                    "allow_write must not grant the filesystem root".into(),
                ));
            }
        }
        for path in &self.deny_read {
            absolute("deny_read entry", path)?;
        }
        for domain in &self.allowed_domains {
            let valid = !domain.is_empty()
                && domain != "*"
                && domain.chars().all(|c| {
                    c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '*' | ':' | '[' | ']')
                });
            if !valid {
                return Err(SandboxError::InvalidConfig(format!(
                    "allowed_domains entry {domain:?} is not a host pattern"
                )));
            }
        }
        Ok(())
    }

    /// Resolves `srt` (and Node when needed) once, from config or `PATH`.
    pub fn resolve(&self) -> SandboxResolution {
        let launcher = match self.mode {
            SandboxMode::Off => Err("sandbox disabled by configuration".to_string()),
            SandboxMode::Auto | SandboxMode::Required => {
                resolve_launcher(self, std::env::var_os("PATH").as_deref())
            }
        };
        SandboxResolution {
            config: self.clone(),
            launcher,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Launcher {
    /// What Device executes: Node for a script `srt`, otherwise `srt` itself.
    program: PathBuf,
    /// The `srt` script passed to Node, when `program` is Node.
    script: Option<PathBuf>,
    srt: PathBuf,
}

fn search_path(name: &str, path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    std::env::split_paths(path?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        fs::metadata(path).is_ok_and(|meta| meta.is_file())
    }
}

fn resolve_launcher(
    config: &SandboxConfig,
    path: Option<&std::ffi::OsStr>,
) -> Result<Launcher, String> {
    let srt = match &config.srt_program {
        Some(program) => program.clone(),
        None => search_path("srt", path).ok_or_else(|| "srt was not found on PATH".to_string())?,
    };
    let srt = fs::canonicalize(&srt)
        .map_err(|error| format!("srt at {} cannot be resolved: {error}", srt.display()))?;
    let mut head = [0_u8; 256];
    let read = fs::File::open(&srt)
        .and_then(|mut file| file.read(&mut head))
        .map_err(|error| format!("srt at {} cannot be read: {error}", srt.display()))?;
    let first_line = head[..read]
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or(&[]);
    let node_script =
        first_line.starts_with(b"#!") && String::from_utf8_lossy(first_line).contains("node");
    if !node_script {
        if !is_executable(&srt) {
            return Err(format!("srt at {} is not executable", srt.display()));
        }
        return Ok(Launcher {
            program: srt.clone(),
            script: None,
            srt,
        });
    }
    // Device clears the environment, so a `#!/usr/bin/env node` script cannot
    // find Node by itself. Execute the resolved Node explicitly.
    let node = match &config.node_program {
        Some(program) => program.clone(),
        None => search_path("node", path)
            .ok_or_else(|| "srt is a Node.js script but node was not found on PATH".to_string())?,
    };
    let node = fs::canonicalize(&node)
        .map_err(|error| format!("node at {} cannot be resolved: {error}", node.display()))?;
    if !is_executable(&node) {
        return Err(format!("node at {} is not executable", node.display()));
    }
    Ok(Launcher {
        program: node,
        script: Some(srt.clone()),
        srt,
    })
}

/// A resolved sandbox policy. Cheap to clone; reused for every launch.
#[derive(Clone, Debug)]
pub struct SandboxResolution {
    config: SandboxConfig,
    launcher: Result<Launcher, String>,
}

impl Default for SandboxResolution {
    fn default() -> Self {
        SandboxConfig::default().resolve()
    }
}

/// What actually applied to one launch. Hosts place it in the audited result.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SandboxRecord {
    pub mode: SandboxMode,
    pub enforced: bool,
    /// `srt` when enforced.
    pub backend: Option<&'static str>,
    pub srt: Option<PathBuf>,
    /// Why the launch is not sandboxed, when `enforced` is false.
    pub reason: Option<String>,
    pub allow_write: Vec<PathBuf>,
    pub allowed_domains: Vec<String>,
    pub deny_read: Vec<PathBuf>,
}

/// Keeps the generated settings file and private temp directory alive until
/// the sandboxed process has finished. Dropping removes them.
#[derive(Debug)]
pub struct SandboxLease {
    dir: PathBuf,
}

impl SandboxLease {
    pub fn settings_path(&self) -> PathBuf {
        self.dir.join("srt-settings.json")
    }
    pub fn temp_dir(&self) -> PathBuf {
        self.dir.join("tmp")
    }
}

impl Drop for SandboxLease {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

static NEXT_LEASE: AtomicU64 = AtomicU64::new(0);

impl SandboxResolution {
    pub fn mode(&self) -> SandboxMode {
        self.config.mode
    }

    /// The program Device must allow for wrapped launches, when enforced.
    pub fn launcher_program(&self) -> Option<PathBuf> {
        self.launcher
            .as_ref()
            .ok()
            .map(|launcher| launcher.program.clone())
    }

    /// Record for a launch path this layer does not wrap (for example terminal
    /// handoffs). `enforced` is always false; in `Off` mode the reason is the
    /// disabled configuration, otherwise the caller's reason.
    pub fn uncovered_record(&self, reason: &str) -> SandboxRecord {
        match self.config.mode {
            SandboxMode::Off => self.unsandboxed("sandbox disabled by configuration".into()),
            SandboxMode::Auto | SandboxMode::Required => self.unsandboxed(reason.into()),
        }
    }

    /// The resolution failure, when the sandbox is not usable.
    pub fn unavailable_reason(&self) -> Option<&str> {
        self.launcher.as_ref().err().map(String::as_str)
    }

    fn unsandboxed(&self, reason: String) -> SandboxRecord {
        SandboxRecord {
            mode: self.config.mode,
            enforced: false,
            backend: None,
            srt: None,
            reason: Some(reason),
            allow_write: Vec::new(),
            allowed_domains: Vec::new(),
            deny_read: Vec::new(),
        }
    }

    /// Wraps a host process so that `srt` launches it. `workspace` is the
    /// absolute path of the directory the caller verified to be `spec.cwd`.
    pub fn wrap(
        &self,
        spec: DirectoryProcessSpec,
        workspace: &Path,
    ) -> Result<(DirectoryProcessSpec, SandboxRecord, Option<SandboxLease>), SandboxError> {
        let launcher = match (&self.launcher, self.config.mode) {
            (_, SandboxMode::Off) => {
                let record = self.unsandboxed("sandbox disabled by configuration".into());
                return Ok((spec, record, None));
            }
            (Err(reason), SandboxMode::Auto) => {
                let record = self.unsandboxed(format!("srt unavailable: {reason}"));
                return Ok((spec, record, None));
            }
            (Err(reason), SandboxMode::Required) => {
                return Err(SandboxError::Unavailable(reason.clone()));
            }
            (Ok(launcher), _) => launcher,
        };
        if !workspace.is_absolute() {
            return Err(SandboxError::Prepare(
                "workspace path must be absolute".into(),
            ));
        }
        let program = fs::canonicalize(&spec.program).map_err(|error| {
            SandboxError::Prepare(format!("resolve {}: {error}", spec.program.display()))
        })?;
        if program.as_os_str().to_string_lossy().contains('=') {
            // `/usr/bin/env` would read such a path as an assignment.
            return Err(SandboxError::Prepare(
                "sandboxed program path must not contain '='".into(),
            ));
        }
        let lease = create_lease()?;
        let temp = lease.temp_dir();
        let mut allow_write = vec![workspace.to_path_buf(), temp.clone()];
        if self.config.default_tool_caches {
            for path in default_tool_cache_dirs() {
                if !allow_write.contains(&path) {
                    allow_write.push(path);
                }
            }
        }
        for path in &self.config.allow_write {
            if !allow_write.contains(path) {
                allow_write.push(path.clone());
            }
        }
        let settings = settings_json(&allow_write, &self.config);
        write_private(&lease.settings_path(), settings.as_bytes())?;

        // srt replaces TMPDIR with its own path; restore the profile's value or
        // the private writable directory through /usr/bin/env inside the sandbox.
        let tmpdir = spec
            .env
            .get("TMPDIR")
            .cloned()
            .unwrap_or_else(|| temp.to_string_lossy().into_owned());
        let mut args = Vec::with_capacity(spec.args.len() + 8);
        if let Some(script) = &launcher.script {
            args.push(script.to_string_lossy().into_owned());
        }
        args.push("--settings".into());
        args.push(lease.settings_path().to_string_lossy().into_owned());
        args.push("--".into());
        args.push(ENV_PROGRAM.into());
        args.push(format!("TMPDIR={tmpdir}"));
        args.push(program.to_string_lossy().into_owned());
        args.extend(spec.args);
        let record = SandboxRecord {
            mode: self.config.mode,
            enforced: true,
            backend: Some("srt"),
            srt: Some(launcher.srt.clone()),
            reason: None,
            allow_write,
            allowed_domains: self.config.allowed_domains.clone(),
            deny_read: self.config.deny_read.clone(),
        };
        Ok((
            DirectoryProcessSpec {
                program: launcher.program.clone(),
                args,
                ..spec
            },
            record,
            Some(lease),
        ))
    }
}

/// Present on both macOS and Linux; runs inside the sandbox.
pub const ENV_PROGRAM: &str = "/usr/bin/env";

/// Toolchain cache directories allowed for writing by default, resolved from
/// the environment of the CAYW process (the child environment is cleared, so a
/// sandboxed tool finds its cache where the host user keeps it).
///
/// Only the cache directories themselves are listed, never `$HOME`, `~/.cache`
/// or `~/Library/Caches` as a whole. A directory that does not exist is still
/// listed: `srt` skips missing write paths, and the tool may create it later
/// only if its parent is writable, which is not granted here.
///
/// | tool | directories |
/// | --- | --- |
/// | Cargo | `$CARGO_HOME` or `~/.cargo` (registry, git) |
/// | rustup | `$RUSTUP_HOME` or `~/.rustup` |
/// | npm | `$npm_config_cache` or `~/.npm` |
/// | pnpm | Linux `$XDG_CACHE_HOME/pnpm`, macOS `~/Library/Caches/pnpm`; store `$XDG_DATA_HOME/pnpm` or `~/.local/share/pnpm` (Linux), `~/Library/pnpm` (macOS); `$PNPM_HOME` |
/// | Yarn | Linux `$XDG_CACHE_HOME/yarn`, macOS `~/Library/Caches/Yarn` |
/// | Bun | `$BUN_INSTALL_CACHE_DIR` or `$BUN_INSTALL/install/cache` or `~/.bun/install/cache` |
pub fn default_tool_cache_dirs() -> Vec<PathBuf> {
    default_tool_cache_dirs_from(|name| std::env::var_os(name).map(PathBuf::from))
}

fn default_tool_cache_dirs_from(var: impl Fn(&str) -> Option<PathBuf>) -> Vec<PathBuf> {
    let absolute = |path: PathBuf| path.is_absolute().then_some(path);
    let env_path = |name: &str| var(name).and_then(absolute);
    let home = env_path("HOME");
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut push = |path: Option<PathBuf>| {
        if let Some(path) = path
            && path.is_absolute()
            && path != Path::new("/")
            && home.as_deref() != Some(path.as_path())
            && !dirs.contains(&path)
        {
            dirs.push(path);
        }
    };
    let under_home = |suffix: &str| home.as_ref().map(|home| home.join(suffix));
    let macos = cfg!(target_os = "macos");
    let xdg_cache = env_path("XDG_CACHE_HOME").or_else(|| {
        if macos {
            under_home("Library/Caches")
        } else {
            under_home(".cache")
        }
    });
    let xdg_data = env_path("XDG_DATA_HOME").or_else(|| {
        if macos {
            under_home("Library")
        } else {
            under_home(".local/share")
        }
    });

    push(env_path("CARGO_HOME").or_else(|| under_home(".cargo")));
    push(env_path("RUSTUP_HOME").or_else(|| under_home(".rustup")));
    push(env_path("npm_config_cache").or_else(|| under_home(".npm")));
    push(xdg_cache.as_ref().map(|cache| cache.join("pnpm")));
    push(xdg_data.as_ref().map(|data| {
        if macos {
            data.join("pnpm")
        } else {
            data.join("pnpm/store")
        }
    }));
    push(env_path("PNPM_HOME"));
    push(env_path("YARN_CACHE_FOLDER").or_else(|| {
        xdg_cache
            .as_ref()
            .map(|cache| cache.join(if macos { "Yarn" } else { "yarn" }))
    }));
    push(
        env_path("BUN_INSTALL_CACHE_DIR")
            .or_else(|| env_path("BUN_INSTALL").map(|bun| bun.join("install/cache")))
            .or_else(|| under_home(".bun/install/cache")),
    );
    dirs
}

fn create_lease() -> Result<SandboxLease, SandboxError> {
    let base = fs::canonicalize(std::env::temp_dir())
        .map_err(|error| SandboxError::Prepare(format!("resolve temp dir: {error}")))?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.subsec_nanos());
    let dir = base.join(format!(
        "cayw-sandbox-{}-{}-{nanos}",
        std::process::id(),
        NEXT_LEASE.fetch_add(1, Ordering::Relaxed)
    ));
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(&dir)
        .map_err(|error| SandboxError::Prepare(format!("create {}: {error}", dir.display())))?;
    let lease = SandboxLease { dir };
    builder
        .create(lease.temp_dir())
        .map_err(|error| SandboxError::Prepare(format!("create sandbox temp dir: {error}")))?;
    Ok(lease)
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), SandboxError> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    use std::io::Write;
    options
        .open(path)
        .and_then(|mut file| file.write_all(bytes).and_then(|()| file.sync_all()))
        .map_err(|error| SandboxError::Prepare(format!("write srt settings: {error}")))
}

fn settings_json(allow_write: &[PathBuf], config: &SandboxConfig) -> String {
    let paths = |paths: &[PathBuf]| {
        paths
            .iter()
            .map(|path| serde_json::Value::String(path.to_string_lossy().into_owned()))
            .collect::<Vec<_>>()
    };
    serde_json::json!({
        "network": {
            "allowedDomains": config.allowed_domains,
            "deniedDomains": [],
        },
        "filesystem": {
            "denyRead": paths(&config.deny_read),
            "allowRead": [],
            "allowWrite": paths(allow_write),
            "denyWrite": [],
        },
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn spec(cwd: &Path) -> DirectoryProcessSpec {
        DirectoryProcessSpec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "echo hi".into()],
            cwd: fs::File::open(cwd).unwrap(),
            env: BTreeMap::new(),
            timeout: None,
            max_output_bytes: None,
            output_spill_dir: None,
            io: crate::ProcessIo::Pipes,
        }
    }

    fn fake_srt(dir: &Path, shebang: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("srt");
        fs::write(&path, format!("{shebang}\nexit 0\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("cayw-sandbox-unit-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn validation_requires_absolute_paths_and_host_patterns() {
        for config in [
            SandboxConfig {
                srt_program: Some("srt".into()),
                ..Default::default()
            },
            SandboxConfig {
                allow_write: vec!["relative".into()],
                ..Default::default()
            },
            SandboxConfig {
                allow_write: vec!["/".into()],
                ..Default::default()
            },
            SandboxConfig {
                allowed_domains: vec!["*".into()],
                ..Default::default()
            },
            SandboxConfig {
                allowed_domains: vec!["a b".into()],
                ..Default::default()
            },
        ] {
            assert!(matches!(
                config.validate(),
                Err(SandboxError::InvalidConfig(_))
            ));
        }
        SandboxConfig {
            mode: SandboxMode::Required,
            allowed_domains: vec!["*.github.com".into(), "example.com:443".into()],
            allow_write: vec!["/var/tmp/x".into()],
            ..Default::default()
        }
        .validate()
        .unwrap();
    }

    #[test]
    fn missing_srt_fails_required_and_records_auto_degradation() {
        let dir = scratch("missing");
        let missing = dir.join("no-such-srt");
        let required = SandboxConfig {
            mode: SandboxMode::Required,
            srt_program: Some(missing.clone()),
            ..Default::default()
        }
        .resolve();
        assert!(required.launcher_program().is_none());
        assert!(matches!(
            required.wrap(spec(&dir), &dir),
            Err(SandboxError::Unavailable(_))
        ));
        let auto = SandboxConfig {
            mode: SandboxMode::Auto,
            srt_program: Some(missing),
            ..Default::default()
        }
        .resolve();
        let (wrapped, record, lease) = auto.wrap(spec(&dir), &dir).unwrap();
        assert_eq!(wrapped.program, PathBuf::from("/bin/sh"));
        assert!(!record.enforced);
        assert_eq!(record.mode, SandboxMode::Auto);
        assert!(record.reason.unwrap().starts_with("srt unavailable: "));
        assert!(lease.is_none());
        let off = SandboxConfig {
            mode: SandboxMode::Off,
            ..Default::default()
        }
        .resolve();
        let (_, off, _) = off.wrap(spec(&dir), &dir).unwrap();
        assert!(!off.enforced);
        assert_eq!(
            off.reason.as_deref(),
            Some("sandbox disabled by configuration")
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn path_search_ignores_relative_entries() {
        let dir = scratch("search");
        fake_srt(&dir, "#!/bin/sh");
        let joined = std::env::join_paths([PathBuf::from("relative"), dir.clone()]).unwrap();
        assert_eq!(search_path("srt", Some(&joined)), Some(dir.join("srt")));
        let relative = std::env::join_paths([PathBuf::from(".")]).unwrap();
        assert_eq!(search_path("srt", Some(&relative)), None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn node_script_srt_runs_through_explicit_node_and_native_srt_runs_directly() {
        let dir = scratch("launcher");
        let srt = fake_srt(&dir, "#!/usr/bin/env node");
        let node = dir.join("node");
        fs::copy("/bin/sh", &node).unwrap();
        let config = SandboxConfig {
            mode: SandboxMode::Required,
            srt_program: Some(srt.clone()),
            node_program: Some(node.clone()),
            ..Default::default()
        };
        let launcher = resolve_launcher(&config, None).unwrap();
        assert_eq!(launcher.program, fs::canonicalize(&node).unwrap());
        assert_eq!(launcher.script, Some(fs::canonicalize(&srt).unwrap()));
        let no_node = SandboxConfig {
            node_program: None,
            ..config.clone()
        };
        assert!(
            resolve_launcher(&no_node, None)
                .unwrap_err()
                .contains("node was not found")
        );
        fs::remove_file(&srt).unwrap();
        let native = fake_srt(&dir, "#!/bin/sh");
        let launcher = resolve_launcher(&no_node, None).unwrap();
        assert_eq!(launcher.program, fs::canonicalize(native).unwrap());
        assert_eq!(launcher.script, None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn wrap_builds_srt_command_line_and_private_settings() {
        let dir = scratch("wrap");
        let srt = fake_srt(&dir, "#!/bin/sh");
        let workspace = dir.join("ws");
        fs::create_dir(&workspace).unwrap();
        let resolution = SandboxConfig {
            mode: SandboxMode::Required,
            srt_program: Some(srt.clone()),
            allowed_domains: vec!["example.com".into()],
            allow_write: vec!["/var/tmp/cayw-extra".into()],
            deny_read: vec!["/home/someone/.ssh".into()],
            default_tool_caches: false,
            ..Default::default()
        }
        .resolve();
        let mut input = spec(&workspace);
        input.env.insert("KEEP".into(), "1".into());
        let (wrapped, record, lease) = resolution.wrap(input, &workspace).unwrap();
        let lease = lease.unwrap();
        let srt = fs::canonicalize(srt).unwrap();
        assert_eq!(wrapped.program, srt);
        assert_eq!(wrapped.env.get("KEEP").map(String::as_str), Some("1"));
        let settings_path = lease.settings_path().to_string_lossy().into_owned();
        let tmp = lease.temp_dir().to_string_lossy().into_owned();
        assert_eq!(
            wrapped.args,
            vec![
                "--settings".to_string(),
                settings_path,
                "--".into(),
                ENV_PROGRAM.into(),
                format!("TMPDIR={tmp}"),
                fs::canonicalize("/bin/sh")
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
                "-c".into(),
                "echo hi".into(),
            ]
        );
        let settings: serde_json::Value =
            serde_json::from_slice(&fs::read(lease.settings_path()).unwrap()).unwrap();
        assert_eq!(
            settings,
            serde_json::json!({
                "network": {"allowedDomains": ["example.com"], "deniedDomains": []},
                "filesystem": {
                    "denyRead": ["/home/someone/.ssh"],
                    "allowRead": [],
                    "allowWrite": [workspace.to_string_lossy(), tmp, "/var/tmp/cayw-extra"],
                    "denyWrite": [],
                },
            })
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(lease.settings_path())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0);
        }
        assert!(record.enforced);
        assert_eq!(record.backend, Some("srt"));
        assert_eq!(record.srt, Some(srt));
        let lease_dir = lease.settings_path().parent().unwrap().to_path_buf();
        drop(lease);
        assert!(!lease_dir.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn profile_tmpdir_is_kept_and_relative_workspace_is_refused() {
        let dir = scratch("tmpdir");
        let srt = fake_srt(&dir, "#!/bin/sh");
        let resolution = SandboxConfig {
            mode: SandboxMode::Auto,
            srt_program: Some(srt),
            ..Default::default()
        }
        .resolve();
        let mut input = spec(&dir);
        input.env.insert("TMPDIR".into(), "/var/tmp/mine".into());
        let (wrapped, _, _lease) = resolution.wrap(input, &dir).unwrap();
        assert!(wrapped.args.contains(&"TMPDIR=/var/tmp/mine".to_string()));
        assert!(matches!(
            resolution.wrap(spec(&dir), Path::new("relative")),
            Err(SandboxError::Prepare(_))
        ));
        fs::remove_dir_all(&dir).unwrap();
    }

    fn env_map(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<PathBuf> {
        let map: BTreeMap<String, PathBuf> = pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), PathBuf::from(value)))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn default_tool_caches_cover_toolchain_caches_but_never_home_or_the_cache_root() {
        let linux = default_tool_cache_dirs_from(env_map(&[("HOME", "/home/u")]));
        let expect: Vec<PathBuf> = if cfg!(target_os = "macos") {
            vec![
                "/home/u/.cargo",
                "/home/u/.rustup",
                "/home/u/.npm",
                "/home/u/Library/Caches/pnpm",
                "/home/u/Library/pnpm",
                "/home/u/Library/Caches/Yarn",
                "/home/u/.bun/install/cache",
            ]
        } else {
            vec![
                "/home/u/.cargo",
                "/home/u/.rustup",
                "/home/u/.npm",
                "/home/u/.cache/pnpm",
                "/home/u/.local/share/pnpm/store",
                "/home/u/.cache/yarn",
                "/home/u/.bun/install/cache",
            ]
        }
        .into_iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(linux, expect);
        for forbidden in ["/home/u", "/home/u/.cache", "/home/u/Library/Caches", "/"] {
            assert!(!linux.contains(&PathBuf::from(forbidden)), "{forbidden}");
        }
    }

    #[test]
    fn toolchain_environment_variables_replace_the_default_cache_locations() {
        let dirs = default_tool_cache_dirs_from(env_map(&[
            ("HOME", "/home/u"),
            ("CARGO_HOME", "/srv/cargo"),
            ("RUSTUP_HOME", "/srv/rustup"),
            ("npm_config_cache", "/srv/npm-cache"),
            ("PNPM_HOME", "/srv/pnpm"),
            ("BUN_INSTALL", "/srv/bun"),
            ("XDG_CACHE_HOME", "/srv/cache"),
            // Relative values are ignored rather than turned into relative grants.
            ("BUN_INSTALL_CACHE_DIR", "relative/cache"),
        ]));
        for expected in [
            "/srv/cargo",
            "/srv/rustup",
            "/srv/npm-cache",
            "/srv/pnpm",
            "/srv/bun/install/cache",
            "/srv/cache/pnpm",
        ] {
            assert!(
                dirs.contains(&PathBuf::from(expected)),
                "{expected}: {dirs:?}"
            );
        }
        for absent in ["/home/u/.cargo", "/home/u/.rustup", "/home/u/.npm"] {
            assert!(!dirs.contains(&PathBuf::from(absent)), "{absent}: {dirs:?}");
        }
        assert!(dirs.iter().all(|dir| dir.is_absolute()), "{dirs:?}");
        // No HOME and no overrides: nothing is granted.
        assert!(default_tool_cache_dirs_from(env_map(&[])).is_empty());
        // A cache variable pointing at HOME itself does not grant all of HOME.
        let home = default_tool_cache_dirs_from(env_map(&[
            ("HOME", "/home/u"),
            ("CARGO_HOME", "/home/u"),
        ]));
        assert!(!home.contains(&PathBuf::from("/home/u")));
    }

    #[test]
    fn wrap_adds_default_tool_caches_before_configured_allow_write() {
        let dir = scratch("caches");
        let srt = fake_srt(&dir, "#!/bin/sh");
        let workspace = dir.join("ws");
        fs::create_dir(&workspace).unwrap();
        let resolution = SandboxConfig {
            mode: SandboxMode::Required,
            srt_program: Some(srt),
            allow_write: vec!["/var/tmp/cayw-extra".into()],
            ..Default::default()
        }
        .resolve();
        let (_, record, lease) = resolution.wrap(spec(&workspace), &workspace).unwrap();
        let lease = lease.unwrap();
        let settings: serde_json::Value =
            serde_json::from_slice(&fs::read(lease.settings_path()).unwrap()).unwrap();
        let allowed: Vec<PathBuf> = settings["filesystem"]["allowWrite"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| PathBuf::from(value.as_str().unwrap()))
            .collect();
        assert_eq!(allowed, record.allow_write);
        assert_eq!(allowed[0], workspace);
        assert_eq!(allowed[1], lease.temp_dir());
        let caches = default_tool_cache_dirs();
        assert_eq!(&allowed[2..2 + caches.len()], &caches[..]);
        assert_eq!(
            allowed.last().unwrap(),
            &PathBuf::from("/var/tmp/cayw-extra")
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
