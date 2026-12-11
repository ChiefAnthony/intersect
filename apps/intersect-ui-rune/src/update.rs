//! Updating the Mac app from inside it. A worker thread compares the build this process started
//! from with the published `master`, builds a newer one in its own clone, and installs it over
//! this app; the app then starts again. Only an installed app (one with a build record beside
//! its resources) updates itself; a `cargo run` never does.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use rune::{Tx, Waker};

use crate::app::UiAppState;
use crate::launcher::login_shell_path;

/// How often the worker looks for a build installed over the running one.
const DISK_CHECK: Duration = Duration::from_secs(30);
/// How often it asks the published repository.
const REMOTE_CHECK: Duration = Duration::from_secs(30 * 60);
const BUILD_RECORD: &str = "Contents/Resources/build.txt";
const LOG_FILE: &str = "update.log";

/// The commit an app was built from and the repository that commit came from.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Build {
    commit: String,
    origin: String,
}

impl Build {
    fn parse(record: &str) -> Option<Self> {
        let mut lines = record.lines().map(str::trim);
        let commit = lines.next().filter(|line| !line.is_empty())?;
        let origin = lines.next().filter(|line| !line.is_empty())?;
        Some(Self {
            commit: commit.to_owned(),
            origin: origin.to_owned(),
        })
    }

    fn of(app: &Path) -> Option<Self> {
        Self::parse(&std::fs::read_to_string(app.join(BUILD_RECORD)).ok()?)
    }
}

/// The `.app` folder `exe` runs from.
fn app_of(exe: &Path) -> Option<PathBuf> {
    let contents = exe.parent()?.parent()?;
    let app = contents.parent()?;
    (exe.parent()?.ends_with("Contents/MacOS") && app.extension()? == "app").then(|| app.to_owned())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum UpdatePhase {
    #[default]
    Idle,
    Checking,
    UpToDate,
    /// What changed since this build, newest first. Empty when this build's commit was never
    /// published, so nothing can be listed.
    Available(Vec<String>),
    Installing,
    /// A newer build sits where this one was started from.
    Ready,
    Failed(String),
}

enum Order {
    Check,
    Install,
}

#[derive(Default)]
pub struct UpdateState {
    /// Whether this app can update itself.
    pub supported: bool,
    pub phase: UpdatePhase,
    /// The learner pressed Update here, so finishing it may restart without asking again.
    restart_when_ready: bool,
    orders: Option<mpsc::Sender<Order>>,
    reports: Option<mpsc::Receiver<UpdatePhase>>,
}

impl UpdateState {
    /// Start the worker, if this process runs from an installed app.
    pub fn start(&mut self, waker: Waker) {
        let Some((app, build)) = std::env::current_exe()
            .ok()
            .and_then(|exe| app_of(&exe))
            .and_then(|app| Build::of(&app).map(|build| (app, build)))
        else {
            return;
        };
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
            return;
        };
        let (orders, inbox) = mpsc::channel();
        let (outbox, reports) = mpsc::channel();
        let worker = Worker {
            app,
            build,
            folder: home.join(".intersect/updates"),
            path: None,
        };
        std::thread::spawn(move || {
            worker.run(&inbox, &mut |phase| {
                let _ = outbox.send(phase);
                waker();
            });
        });
        self.supported = true;
        self.orders = Some(orders);
        self.reports = Some(reports);
    }

    fn order(&mut self, order: Order, phase: UpdatePhase) {
        if let Some(orders) = &self.orders
            && orders.send(order).is_ok()
        {
            self.phase = phase;
        }
    }

    pub fn busy(&self) -> bool {
        matches!(self.phase, UpdatePhase::Checking | UpdatePhase::Installing)
    }

    pub fn check(&mut self) {
        if !self.busy() {
            self.order(Order::Check, UpdatePhase::Checking);
        }
    }

    pub fn install(&mut self) {
        if !self.busy() {
            self.restart_when_ready = true;
            self.order(Order::Install, UpdatePhase::Installing);
        }
    }
}

impl UiAppState {
    /// Take in what the worker found. Restarts into an update the learner asked for, unless
    /// they are in the middle of something the restart would lose.
    pub(crate) fn poll_update(&mut self, tx: &mut Tx) -> bool {
        let mut changed = false;
        while let Some(phase) = self
            .update
            .reports
            .as_ref()
            .and_then(|reports| reports.try_recv().ok())
        {
            // A check that ran in the background must not hide an install underway.
            let stale = self.update.phase == UpdatePhase::Installing
                && !matches!(phase, UpdatePhase::Ready | UpdatePhase::Failed(_));
            if !stale {
                self.update.phase = phase;
                changed = true;
                if self.update.phase == UpdatePhase::Ready
                    && std::mem::take(&mut self.update.restart_when_ready)
                    && !self.restart_would_lose_work()
                {
                    tx.relaunch();
                }
            }
        }
        changed
    }

    pub fn restart_would_lose_work(&self) -> bool {
        self.session_busy
            || self.pending_request.is_some()
            || self.unsent_answer.is_some()
            || self.has_draft()
    }
}

struct Worker {
    app: PathBuf,
    /// The build this process started from, whatever is on disk by now.
    build: Build,
    /// Holds the clone and the log.
    folder: PathBuf,
    /// The login shell's `PATH`, once asked for: `cargo` is rarely on an app's own.
    path: Option<OsString>,
}

impl Worker {
    fn run(mut self, orders: &mpsc::Receiver<Order>, report: &mut dyn FnMut(UpdatePhase)) {
        let mut last_remote: Option<Instant> = None;
        let mut wait = Duration::ZERO;
        loop {
            match orders.recv_timeout(wait) {
                Ok(Order::Check) => {
                    last_remote = Some(Instant::now());
                    report(self.check().unwrap_or_else(UpdatePhase::Failed));
                }
                Ok(Order::Install) => {
                    report(
                        self.install()
                            .map_or_else(UpdatePhase::Failed, |()| UpdatePhase::Ready),
                    );
                }
                Err(RecvTimeoutError::Timeout) => {
                    if self.replaced() {
                        report(UpdatePhase::Ready);
                    } else if last_remote.is_none_or(|at| at.elapsed() >= REMOTE_CHECK) {
                        last_remote = Some(Instant::now());
                        // Nobody asked, so being offline is not worth a word.
                        if let Ok(phase) = self.check() {
                            report(phase);
                        }
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
            wait = DISK_CHECK;
        }
    }

    /// A different build now sits where this one was started from.
    fn replaced(&self) -> bool {
        Build::of(&self.app).is_some_and(|on_disk| on_disk.commit != self.build.commit)
    }

    fn source(&self) -> PathBuf {
        self.folder.join("source")
    }

    fn check(&mut self) -> Result<UpdatePhase, String> {
        if self.replaced() {
            return Ok(UpdatePhase::Ready);
        }
        self.fetch()?;
        if self.git(&["rev-parse", "origin/master"])? == self.build.commit {
            return Ok(UpdatePhase::UpToDate);
        }
        let range = format!("{}..origin/master", self.build.commit);
        Ok(match self.git(&["log", "--format=%s", &range]) {
            Ok(log) if log.is_empty() => UpdatePhase::UpToDate,
            Ok(log) => UpdatePhase::Available(log.lines().map(plain_change).collect()),
            Err(_) => UpdatePhase::Available(Vec::new()),
        })
    }

    fn install(&mut self) -> Result<(), String> {
        if self.replaced() {
            return Ok(());
        }
        self.fetch()?;
        self.git(&[
            "checkout",
            "--quiet",
            "--force",
            "--detach",
            "origin/master",
        ])?;
        let into = self.app.parent().ok_or("the app has no folder")?.to_owned();
        let log_path = self.folder.join(LOG_FILE);
        let log = std::fs::File::create(&log_path).map_err(|error| error.to_string())?;
        let log_too = log.try_clone().map_err(|error| error.to_string())?;
        let status = self
            .command("/bin/bash")
            .arg(self.source().join("scripts/install-app.sh"))
            .arg(into)
            .stdout(log)
            .stderr(log_too)
            .status()
            .map_err(|error| error.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err(format!(
                "The new version did not build. Details are in {}.",
                log_path.display()
            ))
        }
    }

    /// Bring the clone's `origin/master` up to date, making the clone the first time.
    fn fetch(&mut self) -> Result<(), String> {
        let source = self.source();
        if !source.join(".git").exists() {
            std::fs::create_dir_all(&source).map_err(|error| error.to_string())?;
            self.git(&["init", "--quiet"])?;
            self.git(&["remote", "add", "origin", &self.build.origin.clone()])?;
        }
        self.git(&["remote", "set-url", "origin", &self.build.origin.clone()])?;
        self.git(&[
            "fetch",
            "--quiet",
            "origin",
            "+refs/heads/master:refs/remotes/origin/master",
        ])
        .map_err(|_| "Could not reach the place updates come from.".to_owned())?;
        Ok(())
    }

    fn git(&mut self, args: &[&str]) -> Result<String, String> {
        let output = self
            .command("git")
            .args(args)
            .output()
            .map_err(|error| format!("Could not run git: {error}"))?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
        }
    }

    /// A command in the clone that can never stop to ask for a password.
    fn command(&mut self, program: &str) -> Command {
        if self.path.is_none() {
            self.path = login_shell_path();
        }
        let mut command = Command::new(program);
        command
            .current_dir(self.source())
            .stdin(Stdio::null())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
        if let Some(path) = &self.path {
            command.env("PATH", path);
        }
        command
    }
}

/// A commit subject as a learner reads it: no `feat(ui):` in front, a capital to start.
fn plain_change(subject: &str) -> String {
    let words = match subject.split_once(": ") {
        Some((kind, rest)) if !kind.contains(' ') => rest,
        _ => subject,
    };
    let mut chars = words.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_app_with_a_build_record_can_update() {
        assert_eq!(
            app_of(Path::new(
                "/Applications/Intersect.app/Contents/MacOS/intersect-ui"
            )),
            Some(PathBuf::from("/Applications/Intersect.app"))
        );
        assert_eq!(app_of(Path::new("/Users/me/.local/bin/intersect-ui")), None);
        assert_eq!(Build::parse(""), None);
        assert_eq!(Build::parse("abc\n"), None);
        assert_eq!(
            Build::parse("abc\nhttps://example.com/x.git\n"),
            Some(Build {
                commit: "abc".to_owned(),
                origin: "https://example.com/x.git".to_owned()
            })
        );
    }

    #[test]
    fn changes_read_as_plain_sentences() {
        assert_eq!(plain_change("feat(ui): show math"), "Show math");
        assert_eq!(plain_change("fix: a: b"), "A: b");
        assert_eq!(plain_change("Merge this: that"), "Merge this: that");
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    #[test]
    fn a_check_lists_what_was_published_since_this_build() {
        let temp = tempfile::tempdir().unwrap();
        let origin = temp.path().join("origin");
        std::fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "master"]);
        git(&origin, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let mut worker = Worker {
            app: temp.path().join("Intersect.app"),
            build: Build {
                commit: git(&origin, &["rev-parse", "HEAD"]),
                origin: origin.display().to_string(),
            },
            folder: temp.path().join("updates"),
            path: std::env::var_os("PATH"),
        };
        assert_eq!(worker.check(), Ok(UpdatePhase::UpToDate));

        git(
            &origin,
            &["commit", "-q", "--allow-empty", "-m", "feat: an owl"],
        );
        assert_eq!(
            worker.check(),
            Ok(UpdatePhase::Available(vec!["An owl".to_owned()]))
        );

        worker.build.commit = "0123456789012345678901234567890123456789".to_owned();
        assert_eq!(worker.check(), Ok(UpdatePhase::Available(Vec::new())));

        worker.build.origin = temp.path().join("gone").display().to_string();
        assert!(worker.check().is_err());
    }
}
