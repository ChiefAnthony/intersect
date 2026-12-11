//! Endpoint resolution, daemon spawning, and reconnect scheduling.
//!
//! Everything here is a pure function or takes an injected [`DaemonSystem`], so the launch
//! policy is testable without a real `intersect` binary, a live socket, or a sleep.

use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::Duration;

use intersect_protocol::{SocketEnv, socket_path};

pub const DEFAULT_VAULT_DIR: &str = ".intersect/vault";
pub const DEFAULT_DAEMON_PROGRAM: &str = "intersect";

pub const RECONNECT_BASE: Duration = Duration::from_millis(250);
pub const RECONNECT_MAX: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchFlags {
    pub vault: Option<PathBuf>,
    pub daemon_socket: Option<PathBuf>,
    pub stdio: bool,
    pub fixture: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchEnv {
    pub vault: Option<PathBuf>,
    pub socket: Option<PathBuf>,
    pub intersect_bin: Option<PathBuf>,
    /// The daemon shipped inside the Mac app this process runs from.
    pub bundled_bin: Option<PathBuf>,
    pub home: Option<PathBuf>,
    pub xdg_runtime_dir: Option<PathBuf>,
}

impl LaunchEnv {
    pub fn from_process() -> Self {
        Self {
            vault: non_empty_env("INTERSECT_VAULT").map(PathBuf::from),
            socket: non_empty_env("INTERSECT_SOCKET").map(PathBuf::from),
            intersect_bin: non_empty_env("INTERSECT_BIN").map(PathBuf::from),
            bundled_bin: std::env::current_exe()
                .ok()
                .and_then(|exe| bundled_daemon(&exe))
                .filter(|bin| bin.is_file()),
            home: std::env::var_os("HOME").map(PathBuf::from),
            xdg_runtime_dir: non_empty_env("XDG_RUNTIME_DIR").map(PathBuf::from),
        }
    }
}

fn non_empty_env(name: &str) -> Option<OsString> {
    std::env::var_os(name).filter(|value| !value.is_empty())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedEndpoint {
    Fixture { scene: String },
    Stdio { vault: PathBuf },
    Socket { path: PathBuf, vault: PathBuf },
}

/// Resolve the transport endpoint. `--fixture` is the only way to select the fixture
/// transport; a bare launch always resolves to a socket.
/// Rune's offline tooling (`--list-scenes`, `--scene <name>`) renders fixtures, so it
/// must never reach for a daemon. Returns the fixture scene those flags imply.
pub fn offline_scene(rune_args: &[String]) -> Option<String> {
    let mut args = rune_args.iter();
    let mut listing = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--scene" => return args.next().cloned(),
            "--list-scenes" => listing = true,
            s => {
                if let Some(scene) = s.strip_prefix("--scene=") {
                    return Some(scene.to_owned());
                }
            }
        }
    }
    listing.then(|| "launcher".to_owned())
}

pub fn resolve_endpoint(flags: &LaunchFlags, env: &LaunchEnv) -> ResolvedEndpoint {
    if let Some(scene) = &flags.fixture {
        return ResolvedEndpoint::Fixture {
            scene: scene.clone(),
        };
    }
    let vault = resolve_vault(flags, env);
    if flags.stdio {
        return ResolvedEndpoint::Stdio { vault };
    }
    let default = socket_path(
        &vault,
        &SocketEnv {
            xdg_runtime_dir: env.xdg_runtime_dir.clone(),
            home: env.home.clone(),
        },
    );
    let path = flags
        .daemon_socket
        .clone()
        .or_else(|| env.socket.clone())
        .unwrap_or(default);
    ResolvedEndpoint::Socket { path, vault }
}

/// `--vault` beats `INTERSECT_VAULT`, which beats the default vault under `$HOME`.
pub fn resolve_vault(flags: &LaunchFlags, env: &LaunchEnv) -> PathBuf {
    flags
        .vault
        .clone()
        .or_else(|| env.vault.clone())
        .unwrap_or_else(|| {
            env.home
                .clone()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(DEFAULT_VAULT_DIR)
        })
}

pub fn daemon_binary(env: &LaunchEnv) -> PathBuf {
    env.intersect_bin
        .clone()
        .or_else(|| env.bundled_bin.clone())
        .unwrap_or_else(|| PathBuf::from(DEFAULT_DAEMON_PROGRAM))
}

/// Where the daemon sits if `exe` runs from inside a Mac app.
fn bundled_daemon(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    dir.ends_with("Contents/MacOS")
        .then(|| dir.join(DEFAULT_DAEMON_PROGRAM))
}

const PATH_MARKER: &str = "__INTERSECT_PATH__";
const SHELL_PATH_TIMEOUT: Duration = Duration::from_secs(5);

/// The `PATH` a terminal would have. An app opened from Finder gets a bare one, without the
/// folders the model CLIs (and the `node` some of them run on) live in.
pub(crate) fn login_shell_path() -> Option<OsString> {
    let shell = non_empty_env("SHELL").unwrap_or_else(|| "/bin/zsh".into());
    let mut child = std::process::Command::new(shell)
        .arg("-ilc")
        .arg(format!("/usr/bin/printf '\\n{PATH_MARKER}%s\\n' \"$PATH\""))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    // A startup file may hang or leave a child holding the pipe, so stop at the marker line.
    std::thread::spawn(move || {
        let found = BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
            .find_map(|line| marked_path(&line));
        let _ = tx.send(found);
    });
    let path = rx.recv_timeout(SHELL_PATH_TIMEOUT).ok().flatten();
    let _ = child.kill();
    let _ = child.wait();
    path.map(OsString::from)
}

fn marked_path(line: &str) -> Option<String> {
    line.strip_prefix(PATH_MARKER)
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonCommand {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// The vault whose daemon this one takes over from, if that one predates the Mac app.
    pub replaces_in: Option<PathBuf>,
}

impl DaemonCommand {
    pub fn socket(program: PathBuf, vault: &Path, socket: &Path) -> Self {
        Self {
            replaces_in: bundled_daemon(&program).map(|_| vault.to_owned()),
            program,
            args: vec![
                "daemon".into(),
                "--vault".into(),
                vault.as_os_str().to_owned(),
                "--socket".into(),
                socket.as_os_str().to_owned(),
            ],
        }
    }

    pub fn stdio(program: PathBuf, vault: &Path) -> Self {
        Self {
            replaces_in: None,
            program,
            args: vec![
                "daemon".into(),
                "--stdio".into(),
                "--vault".into(),
                vault.as_os_str().to_owned(),
            ],
        }
    }

    pub fn display(&self) -> String {
        let args = self
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ");
        format!("{} {args}", self.program.display())
    }
}

/// Capped exponential backoff: 250 ms, 500 ms, 1 s, 2 s, 4 s, then 5 s forever.
pub fn backoff_delay(attempt: u32) -> Duration {
    let factor = 1u32 << attempt.min(16);
    RECONNECT_BASE.saturating_mul(factor).min(RECONNECT_MAX)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpawnWait {
    pub attempts: u32,
    pub interval: Duration,
}

impl Default for SpawnWait {
    fn default() -> Self {
        Self {
            attempts: 500,
            interval: Duration::from_millis(10),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnOutcome {
    AlreadyRunning,
    Spawned,
}

/// The process-level operations auto-spawn needs. Tests inject a fake so they never launch a
/// real binary or sleep.
pub trait DaemonSystem {
    fn socket_answers(&self, path: &Path) -> bool;
    fn spawn(&self, command: &DaemonCommand) -> Result<(), String>;
    fn sleep(&self, duration: Duration);
}

pub struct ProcessDaemonSystem;

/// How long an outdated daemon gets to finish what it is doing.
const REPLACE_WAIT: Duration = Duration::from_secs(12);

/// Stop a daemon that was already running when `program` was installed, so the next one runs the
/// new code. It holds `vault`'s lock file, which names its pid and socket. Does nothing if no
/// such daemon serves `socket`.
pub fn stop_outdated_daemon(program: &Path, vault: &Path, socket: &Path) {
    let Some(pid) = std::fs::read_to_string(vault.join(DAEMON_LOCK))
        .ok()
        .and_then(|lock| lock_holder(&lock, socket))
    else {
        return;
    };
    let Some(program_age) = std::fs::metadata(program)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|installed| installed.elapsed().ok())
    else {
        return;
    };
    let process = || {
        let output = std::process::Command::new("/bin/ps")
            .args(["-o", "etime=,command=", "-p", &pid.to_string()])
            .output()
            .ok()?;
        let line = String::from_utf8(output.stdout).ok()?;
        daemon_age(line.trim())
    };
    if process().is_none_or(|age| age <= program_age) {
        return;
    }
    // Asked politely first: the daemon finishes its writes on an interrupt.
    for signal in ["-INT", "-TERM"] {
        let _ = std::process::Command::new("/bin/kill")
            .args([signal, &pid.to_string()])
            .status();
        let asked = std::time::Instant::now();
        while asked.elapsed() < REPLACE_WAIT {
            if process().is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

const DAEMON_LOCK: &str = ".intersect-daemon.lock";

/// The pid in a vault's lock file, if its daemon serves `socket`.
fn lock_holder(lock: &str, socket: &Path) -> Option<u32> {
    let mut lines = lock.lines().map(str::trim);
    let pid = lines.next()?.parse().ok()?;
    (Path::new(lines.next()?) == socket).then_some(pid)
}

/// How long the process in a `ps -o etime=,command=` line has run, if it is an Intersect daemon.
/// A pid from a stale lock file may belong to anything by now.
fn daemon_age(line: &str) -> Option<Duration> {
    let (etime, command) = line.split_once(char::is_whitespace)?;
    let (program, args) = command.trim().split_once(" daemon")?;
    let ours = Path::new(program).file_name()? == DEFAULT_DAEMON_PROGRAM;
    if !ours || !(args.is_empty() || args.starts_with(' ')) {
        return None;
    }
    let (days, clock) = match etime.split_once('-') {
        Some((days, clock)) => (days.parse().ok()?, clock),
        None => (0u64, etime),
    };
    let mut secs = 0u64;
    for part in clock.split(':') {
        secs = secs * 60 + part.parse::<u64>().ok()?;
    }
    Some(Duration::from_secs(days * 86_400 + secs))
}

impl DaemonSystem for ProcessDaemonSystem {
    fn socket_answers(&self, path: &Path) -> bool {
        std::os::unix::net::UnixStream::connect(path).is_ok()
    }

    fn spawn(&self, command: &DaemonCommand) -> Result<(), String> {
        let mut process = std::process::Command::new(&command.program);
        if bundled_daemon(&command.program).is_some()
            && let Some(path) = login_shell_path()
        {
            process.env("PATH", path);
        }
        let mut child = process
            .args(&command.args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|error| error.to_string())?;
        // Reap the daemon when it exits without blocking the UI process.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// If nothing answers on `path`, spawn `command` once and wait for the socket to open.
pub fn ensure_daemon(
    path: &Path,
    command: &DaemonCommand,
    system: &dyn DaemonSystem,
    wait: SpawnWait,
) -> Result<SpawnOutcome, String> {
    if system.socket_answers(path) {
        return Ok(SpawnOutcome::AlreadyRunning);
    }
    system
        .spawn(command)
        .map_err(|error| format!("could not start `{}`: {error}", command.display()))?;
    for _ in 0..wait.attempts {
        system.sleep(wait.interval);
        if system.socket_answers(path) {
            return Ok(SpawnOutcome::Spawned);
        }
    }
    Err(format!(
        "the daemon did not open {} within {}ms",
        path.display(),
        u128::from(wait.attempts) * wait.interval.as_millis()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn offline_tooling_flags_imply_a_fixture() {
        assert_eq!(
            offline_scene(&args(&["--list-scenes"])).as_deref(),
            Some("launcher")
        );
        assert_eq!(
            offline_scene(&args(&[
                "--size", "1280x800", "--scene", "debrief", "--settle"
            ]))
            .as_deref(),
            Some("debrief")
        );
        assert_eq!(
            offline_scene(&args(&["--scene=paused"])).as_deref(),
            Some("paused")
        );
        assert_eq!(offline_scene(&args(&["--size", "1280x800"])), None);
    }

    fn env(home: Option<&str>, xdg: Option<&str>) -> LaunchEnv {
        LaunchEnv {
            home: home.map(PathBuf::from),
            xdg_runtime_dir: xdg.map(PathBuf::from),
            ..LaunchEnv::default()
        }
    }

    #[test]
    fn bare_launch_resolves_the_default_socket_not_a_fixture() {
        let launch_env = env(Some("/home/learner"), None);
        let endpoint = resolve_endpoint(&LaunchFlags::default(), &launch_env);
        let ResolvedEndpoint::Socket { path, vault } = endpoint else {
            panic!("bare launch must resolve to a socket, got {endpoint:?}");
        };
        assert_eq!(vault, Path::new("/home/learner/.intersect/vault"));
        assert_eq!(
            path,
            socket_path(
                &vault,
                &SocketEnv {
                    xdg_runtime_dir: None,
                    home: Some(PathBuf::from("/home/learner")),
                }
            )
        );
        assert_eq!(
            path.parent(),
            Some(Path::new("/home/learner/.intersect/run"))
        );
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some(format!("{}.sock", intersect_protocol::socket::vault_hash(&vault)).as_str())
        );
    }

    #[test]
    fn endpoint_precedence_is_flag_then_env_then_default() {
        let launch_env = LaunchEnv {
            socket: Some(PathBuf::from("/env/daemon.sock")),
            home: Some(PathBuf::from("/home/learner")),
            ..LaunchEnv::default()
        };
        let flag = LaunchFlags {
            daemon_socket: Some(PathBuf::from("/flag/daemon.sock")),
            ..LaunchFlags::default()
        };
        assert_eq!(
            resolve_endpoint(&flag, &launch_env),
            ResolvedEndpoint::Socket {
                path: PathBuf::from("/flag/daemon.sock"),
                vault: PathBuf::from("/home/learner/.intersect/vault"),
            }
        );

        assert_eq!(
            resolve_endpoint(&LaunchFlags::default(), &launch_env),
            ResolvedEndpoint::Socket {
                path: PathBuf::from("/env/daemon.sock"),
                vault: PathBuf::from("/home/learner/.intersect/vault"),
            }
        );

        let default = resolve_endpoint(&LaunchFlags::default(), &env(Some("/home/learner"), None));
        let ResolvedEndpoint::Socket { path, .. } = &default else {
            panic!("default must be a socket, got {default:?}");
        };
        assert!(
            path.starts_with("/home/learner/.intersect/run"),
            "default must come from the vault socket path, got {default:?}"
        );
    }

    #[test]
    fn vault_precedence_is_flag_then_env_then_default() {
        let launch_env = LaunchEnv {
            vault: Some(PathBuf::from("/env/vault")),
            home: Some(PathBuf::from("/home/learner")),
            ..LaunchEnv::default()
        };
        let flag = LaunchFlags {
            vault: Some(PathBuf::from("/flag/vault")),
            ..LaunchFlags::default()
        };
        assert_eq!(
            resolve_vault(&flag, &launch_env),
            PathBuf::from("/flag/vault")
        );
        assert_eq!(
            resolve_vault(&LaunchFlags::default(), &launch_env),
            PathBuf::from("/env/vault")
        );
        assert_eq!(
            resolve_vault(&LaunchFlags::default(), &env(Some("/home/learner"), None)),
            PathBuf::from("/home/learner/.intersect/vault")
        );
    }

    #[test]
    fn only_the_fixture_flag_selects_the_fixture_transport() {
        let fixture = LaunchFlags {
            fixture: Some("teach_back".to_owned()),
            ..LaunchFlags::default()
        };
        assert_eq!(
            resolve_endpoint(&fixture, &LaunchEnv::default()),
            ResolvedEndpoint::Fixture {
                scene: "teach_back".to_owned()
            }
        );
        let socket = LaunchFlags {
            daemon_socket: Some(PathBuf::from("/tmp/x.sock")),
            ..LaunchFlags::default()
        };
        assert!(matches!(
            resolve_endpoint(&socket, &LaunchEnv::default()),
            ResolvedEndpoint::Socket { .. }
        ));
        assert!(matches!(
            resolve_endpoint(
                &LaunchFlags {
                    stdio: true,
                    ..LaunchFlags::default()
                },
                &LaunchEnv::default()
            ),
            ResolvedEndpoint::Stdio { .. }
        ));
    }

    #[test]
    fn backoff_doubles_from_250ms_and_caps_at_5s() {
        assert_eq!(backoff_delay(0), Duration::from_millis(250));
        assert_eq!(backoff_delay(1), Duration::from_millis(500));
        assert_eq!(backoff_delay(2), Duration::from_secs(1));
        assert_eq!(backoff_delay(3), Duration::from_secs(2));
        assert_eq!(backoff_delay(4), Duration::from_secs(4));
        assert_eq!(backoff_delay(5), Duration::from_secs(5));
        assert_eq!(backoff_delay(16), Duration::from_secs(5));
        assert_eq!(backoff_delay(u32::MAX), Duration::from_secs(5));
    }

    #[test]
    fn socket_command_passes_the_vault_and_socket() {
        let socket = DaemonCommand::socket(
            PathBuf::from("intersect"),
            Path::new("/vault"),
            Path::new("/run/daemon.sock"),
        );
        let args = socket
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(
            args,
            [
                "daemon",
                "--vault",
                "/vault",
                "--socket",
                "/run/daemon.sock"
            ]
        );

        let stdio = DaemonCommand::stdio(PathBuf::from("intersect"), Path::new("/vault"));
        let args = stdio
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(args, ["daemon", "--stdio", "--vault", "/vault"]);
    }

    struct FakeSystem {
        answers: Mutex<bool>,
        spawns: AtomicU32,
        sleeps: AtomicU32,
        spawn_result: Mutex<Result<(), String>>,
        answer_after_spawn: bool,
    }

    impl FakeSystem {
        fn new(answer_after_spawn: bool, spawn_result: Result<(), String>) -> Self {
            Self {
                answers: Mutex::new(false),
                spawns: AtomicU32::new(0),
                sleeps: AtomicU32::new(0),
                spawn_result: Mutex::new(spawn_result),
                answer_after_spawn,
            }
        }
    }

    impl DaemonSystem for FakeSystem {
        fn socket_answers(&self, _path: &Path) -> bool {
            *self.answers.lock().expect("answers lock")
        }

        fn spawn(&self, _command: &DaemonCommand) -> Result<(), String> {
            self.spawns.fetch_add(1, Ordering::Relaxed);
            let result = self.spawn_result.lock().expect("spawn result lock").clone();
            if result.is_ok() && self.answer_after_spawn {
                *self.answers.lock().expect("answers lock") = true;
            }
            result
        }

        fn sleep(&self, _duration: Duration) {
            self.sleeps.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn a_mac_app_runs_its_own_daemon_unless_told_otherwise() {
        let bundled = bundled_daemon(Path::new(
            "/Applications/Intersect.app/Contents/MacOS/intersect-ui",
        ));
        assert_eq!(
            bundled.as_deref(),
            Some(Path::new(
                "/Applications/Intersect.app/Contents/MacOS/intersect"
            ))
        );
        assert_eq!(
            bundled_daemon(Path::new("/Users/me/.local/bin/intersect-ui")),
            None
        );
        let mut env = LaunchEnv {
            bundled_bin: bundled.clone(),
            ..LaunchEnv::default()
        };
        assert_eq!(Some(daemon_binary(&env)), bundled);
        env.intersect_bin = Some("/tmp/other".into());
        assert_eq!(daemon_binary(&env), PathBuf::from("/tmp/other"));
    }

    #[test]
    fn the_shell_path_is_read_past_startup_noise() {
        assert_eq!(marked_path("Welcome back!"), None);
        assert_eq!(marked_path("__INTERSECT_PATH__"), None);
        assert_eq!(
            marked_path("__INTERSECT_PATH__/opt/bin:/bin").as_deref(),
            Some("/opt/bin:/bin")
        );
    }

    #[test]
    fn only_an_intersect_daemon_on_this_socket_is_replaced() {
        let socket = Path::new("/run/a.sock");
        assert_eq!(lock_holder("123\n/run/a.sock\n", socket), Some(123));
        assert_eq!(lock_holder("123\n/run/b.sock\n", socket), None);
        assert_eq!(lock_holder("", socket), None);

        assert_eq!(
            daemon_age("02-03:04:05 /Users/me/.local/bin/intersect daemon --vault /v"),
            Some(Duration::from_secs(2 * 86_400 + 3 * 3_600 + 4 * 60 + 5))
        );
        assert_eq!(
            daemon_age("00:07 intersect daemon"),
            Some(Duration::from_secs(7))
        );
        assert_eq!(daemon_age("00:07 /usr/bin/vim notes"), None);
        assert_eq!(daemon_age("00:07 /usr/bin/other daemon"), None);
        assert_eq!(daemon_age(""), None);
    }

    fn command() -> DaemonCommand {
        DaemonCommand::socket(
            PathBuf::from("intersect"),
            Path::new("/tmp/vault"),
            Path::new("/tmp/daemon.sock"),
        )
    }

    #[test]
    fn auto_spawn_runs_once_when_nothing_answers() {
        let system = FakeSystem::new(true, Ok(()));
        let outcome = ensure_daemon(
            Path::new("/tmp/daemon.sock"),
            &command(),
            &system,
            SpawnWait {
                attempts: 2,
                interval: Duration::ZERO,
            },
        );
        assert_eq!(outcome, Ok(SpawnOutcome::Spawned));
        assert_eq!(system.spawns.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn auto_spawn_is_skipped_when_the_socket_already_answers() {
        let system = FakeSystem::new(false, Ok(()));
        *system.answers.lock().expect("answers lock") = true;
        let outcome = ensure_daemon(
            Path::new("/tmp/daemon.sock"),
            &command(),
            &system,
            SpawnWait {
                attempts: 2,
                interval: Duration::ZERO,
            },
        );
        assert_eq!(outcome, Ok(SpawnOutcome::AlreadyRunning));
        assert_eq!(system.spawns.load(Ordering::Relaxed), 0);
        assert_eq!(system.sleeps.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn auto_spawn_reports_a_clear_error_when_the_binary_cannot_start() {
        let system = FakeSystem::new(false, Err("No such file or directory".to_owned()));
        let error = ensure_daemon(
            Path::new("/tmp/daemon.sock"),
            &command(),
            &system,
            SpawnWait {
                attempts: 2,
                interval: Duration::ZERO,
            },
        )
        .expect_err("spawn failure must surface");
        assert!(error.contains("could not start `intersect daemon"));
        assert!(error.contains("No such file or directory"));
        assert_eq!(system.spawns.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn auto_spawn_reports_a_clear_error_when_the_socket_never_opens() {
        let system = FakeSystem::new(false, Ok(()));
        let error = ensure_daemon(
            Path::new("/tmp/daemon.sock"),
            &command(),
            &system,
            SpawnWait {
                attempts: 3,
                interval: Duration::from_millis(100),
            },
        )
        .expect_err("timeout must surface");
        assert!(error.contains("/tmp/daemon.sock"));
        assert!(error.contains("300ms"));
        assert_eq!(system.spawns.load(Ordering::Relaxed), 1);
        assert_eq!(system.sleeps.load(Ordering::Relaxed), 3);
    }
}
