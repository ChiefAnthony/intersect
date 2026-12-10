//! Process isolation backend: ephemeral workdir, cleared environment, bounded output,
//! wall-clock timeout with process-group kill, POSIX resource limits, and macOS `sandbox-exec`.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::{BoxFuture, ExecError, ExecutionLimits, truncate_utf8};

#[derive(Debug, Clone)]
pub struct RunSpec {
    pub program: String,
    pub args: Vec<String>,
    pub workdir: PathBuf,
    pub denied_read_paths: Vec<PathBuf>,
    pub stdin: Option<String>,
    pub limits: ExecutionLimits,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawProcessOutput {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
}

pub trait IsolationBackend: Send + Sync {
    fn run<'a>(&'a self, spec: &'a RunSpec) -> BoxFuture<'a, Result<RawProcessOutput, ExecError>>;
}

/// Controls how macOS `sandbox-exec` is applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacSandboxMode {
    /// Use `sandbox-exec` on macOS when `deny_network` is true; fail if Seatbelt fails.
    Require,
    /// Use `sandbox-exec` when available; fall back to unsandboxed rlimits only if the host
    /// itself is already running inside a nested Seatbelt sandbox (`sandbox_init` EPERM).
    Auto,
    /// Disable `sandbox-exec` (still applies cleared env, temp workdir, timeout, and rlimits).
    Off,
}

#[derive(Debug, Clone)]
pub struct ProcessIsolation {
    pub mac_sandbox: MacSandboxMode,
}

impl Default for ProcessIsolation {
    fn default() -> Self {
        Self {
            mac_sandbox: MacSandboxMode::Auto,
        }
    }
}

impl ProcessIsolation {
    pub fn new(mac_sandbox: MacSandboxMode) -> Self {
        Self { mac_sandbox }
    }

    pub fn build_seatbelt_profile(
        workdir: &Path,
        denied_read_paths: &[PathBuf],
        deny_network: bool,
    ) -> Result<String, ExecError> {
        let mut profile = String::from("(version 1)\n(allow default)\n");
        if deny_network {
            profile.push_str("(deny network*)\n");
        }
        profile.push_str("(deny file-write*)\n");
        profile.push_str("(allow file-write* (literal \"/dev/null\"))\n");
        for path in canonical_and_raw(workdir) {
            let escaped = escape_seatbelt_path(&path)?;
            profile.push_str(&format!("(allow file-write* (subpath \"{escaped}\"))\n"));
        }
        for denied in denied_read_paths {
            for path in canonical_and_raw(denied) {
                let escaped = escape_seatbelt_path(&path)?;
                profile.push_str(&format!("(deny file-read* (subpath \"{escaped}\"))\n"));
            }
        }
        Ok(profile)
    }

    async fn run_once(
        &self,
        spec: &RunSpec,
        use_seatbelt: bool,
    ) -> Result<RawProcessOutput, ExecError> {
        let mut cmd = if use_seatbelt {
            let profile = Self::build_seatbelt_profile(
                &spec.workdir,
                &spec.denied_read_paths,
                spec.limits.deny_network,
            )?;
            let mut c = Command::new("/usr/bin/sandbox-exec");
            c.arg("-p").arg(profile).arg(&spec.program).args(&spec.args);
            c
        } else {
            let mut c = Command::new(&spec.program);
            c.args(&spec.args);
            c
        };

        cmd.current_dir(&spec.workdir);
        cmd.env_clear();
        let path_env =
            std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".to_owned());
        cmd.env("PATH", path_env);
        cmd.env("TMPDIR", &spec.workdir);
        cmd.env("TEMP", &spec.workdir);
        cmd.env("TMP", &spec.workdir);
        // Preserve rustup/cargo toolchain lookup vars if set so `rustc` shims work offline.
        for var in ["RUSTUP_HOME", "CARGO_HOME", "RUSTUP_TOOLCHAIN"] {
            if let Ok(val) = std::env::var(var) {
                cmd.env(var, val);
            }
        }
        if let Ok(home) = std::env::var("HOME")
            && std::env::var_os("RUSTUP_HOME").is_none()
        {
            let candidate = PathBuf::from(&home).join(".rustup");
            if candidate.exists() {
                cmd.env("RUSTUP_HOME", candidate);
            }
        }

        cmd.stdin(if spec.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
        cmd.kill_on_drop(true);

        #[cfg(unix)]
        unix::configure_rlimits(&mut cmd, &spec.limits);

        let mut child = cmd.spawn().map_err(|e| {
            ExecError::Isolation(format!("failed to spawn `{}`: {e}", spec.program))
        })?;

        #[cfg(unix)]
        let pgid = child.id();

        if let Some(input) = &spec.stdin
            && let Some(mut stdin) = child.stdin.take()
        {
            let _ = stdin.write_all(input.as_bytes()).await;
            let _ = stdin.shutdown().await;
        }

        let max_bytes = spec.limits.max_output_bytes;
        let stdout_task = child
            .stdout
            .take()
            .map(|r| tokio::spawn(read_capped(r, max_bytes)));
        let stderr_task = child
            .stderr
            .take()
            .map(|r| tokio::spawn(read_capped(r, max_bytes)));

        let timeout = spec.limits.timeout.max(Duration::from_millis(50));
        let (exit_code, timed_out) = match tokio::time::timeout(timeout, child.wait()).await {
            Ok(Ok(status)) => (status.code(), false),
            Ok(Err(err)) => return Err(ExecError::Io(err)),
            Err(_) => {
                #[cfg(unix)]
                if let Some(pid) = pgid {
                    unix::kill_process_group(pid);
                }
                let _ = child.kill().await;
                let _ = child.wait().await;
                (None, true)
            }
        };

        let stdout_bytes = match stdout_task {
            Some(handle) => handle.await.unwrap_or_default(),
            None => Vec::new(),
        };
        let stderr_bytes = match stderr_task {
            Some(handle) => handle.await.unwrap_or_default(),
            None => Vec::new(),
        };

        let (stdout, _) = truncate_utf8(&stdout_bytes, max_bytes);
        let (stderr, _) = truncate_utf8(&stderr_bytes, max_bytes);

        Ok(RawProcessOutput {
            exit_code,
            timed_out,
            stdout,
            stderr,
        })
    }
}

impl IsolationBackend for ProcessIsolation {
    fn run<'a>(&'a self, spec: &'a RunSpec) -> BoxFuture<'a, Result<RawProcessOutput, ExecError>> {
        Box::pin(async move {
            let want_seatbelt = cfg!(target_os = "macos")
                && self.mac_sandbox != MacSandboxMode::Off
                && Path::new("/usr/bin/sandbox-exec").exists();

            if !want_seatbelt {
                return self.run_once(spec, false).await;
            }

            let out = self.run_once(spec, true).await?;
            if self.mac_sandbox == MacSandboxMode::Auto && is_nested_seatbelt_failure(&out) {
                return self.run_once(spec, false).await;
            }
            if self.mac_sandbox == MacSandboxMode::Require && is_nested_seatbelt_failure(&out) {
                return Err(ExecError::Isolation(format!(
                    "sandbox-exec failed (nested sandbox?): {}",
                    out.stderr.trim()
                )));
            }
            Ok(out)
        })
    }
}

fn is_nested_seatbelt_failure(out: &RawProcessOutput) -> bool {
    out.exit_code == Some(71)
        || (out.exit_code.is_some_and(|c| c != 0)
            && out.stderr.contains("sandbox-exec:")
            && (out.stderr.contains("Operation not permitted")
                || out.stderr.contains("sandbox_apply")))
}

fn canonical_and_raw(path: &Path) -> Vec<PathBuf> {
    let mut out = vec![path.to_path_buf()];
    if let Ok(canon) = std::fs::canonicalize(path)
        && !out.contains(&canon)
    {
        out.push(canon);
    }
    out
}

fn escape_seatbelt_path(path: &Path) -> Result<String, ExecError> {
    let raw = path.to_str().ok_or_else(|| {
        ExecError::Isolation(format!("non-UTF-8 path in sandbox profile: {path:?}"))
    })?;
    if raw.chars().any(|c| c.is_control()) {
        return Err(ExecError::Isolation(
            "control character in sandbox profile path".into(),
        ));
    }
    Ok(raw.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Reads from a pipe up to `cap + 1` bytes while draining any excess so the child does not stall
/// on a full pipe buffer and the daemon cannot be OOMed by infinite stdout loops.
async fn read_capped<R: AsyncRead + Unpin>(mut reader: R, cap: usize) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut buf = [0u8; 4096];
    let limit = cap.saturating_add(1);
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if kept.len() < limit {
                    let take = (limit - kept.len()).min(n);
                    kept.extend_from_slice(&buf[..take]);
                }
            }
        }
    }
    kept
}

#[cfg(unix)]
mod unix {
    use crate::ExecutionLimits;
    use tokio::process::Command;

    pub(super) fn configure_rlimits(cmd: &mut Command, limits: &ExecutionLimits) {
        let cpu = limits.max_cpu_seconds.max(1);
        let fsize = (limits.max_output_bytes.max(1024 * 1024) * 8) as u64;
        let mem = limits.max_memory_bytes;
        // SAFETY: `pre_exec` runs async-signal-safe syscalls (`setpgid`, `setrlimit`) only.
        unsafe {
            cmd.pre_exec(move || {
                let _ = libc::setpgid(0, 0);
                set_limit(libc::RLIMIT_CPU, cpu);
                set_limit(libc::RLIMIT_FSIZE, fsize);
                set_limit(libc::RLIMIT_NOFILE, 256);
                // On Linux, `RLIMIT_AS` caps virtual memory cleanly. On macOS, dyld shared cache
                // maps gigabytes of virtual space, so capping `RLIMIT_AS` breaks `rustc`/`python3`.
                #[cfg(target_os = "linux")]
                if mem > 0 {
                    set_limit(libc::RLIMIT_AS, mem);
                }
                #[cfg(not(target_os = "linux"))]
                let _ = mem;
                Ok(())
            });
        }
    }

    pub(super) fn kill_process_group(pid: u32) {
        if let Ok(pid) = i32::try_from(pid)
            && pid > 0
        {
            // SAFETY: sends SIGKILL to the child's own process group created via `setpgid(0, 0)`.
            unsafe {
                let _ = libc::kill(-pid, libc::SIGKILL);
            }
        }
    }

    fn set_limit(resource: libc::c_int, soft_cap: u64) {
        // SAFETY: `getrlimit` / `setrlimit` are POSIX syscalls operating on stack `rlimit`.
        unsafe {
            let mut current = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            if libc::getrlimit(resource, &mut current) == 0 {
                let target = (soft_cap as libc::rlim_t).min(current.rlim_max);
                let next = libc::rlimit {
                    rlim_cur: target,
                    rlim_max: target,
                };
                let _ = libc::setrlimit(resource, &next);
            }
        }
    }
}
