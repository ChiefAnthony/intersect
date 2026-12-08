//! Transport backends and server loops.
//!
//! The connection loop is transport-agnostic. Unix Domain Sockets are the production backend;
//! `--stdio` and an in-memory duplex pair cover scripting, embedding, and tests. A Windows
//! Named Pipe backend can implement [`Transport`] later without touching the loop.

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, DuplexStream};
#[cfg(unix)]
use tokio::net::UnixListener;
use tokio::sync::watch;

use crate::rpc::serve_connection;
use crate::session::{Daemon, DaemonHandle};

/// A bidirectional byte stream split into a read and a write half.
pub trait Transport: Send + 'static {
    type Reader: AsyncRead + Unpin + Send + 'static;
    type Writer: AsyncWrite + Unpin + Send + 'static;

    fn split(self) -> (Self::Reader, Self::Writer);
}

/// One half of an in-memory duplex pair. Tests and `--embedded` use this.
pub struct DuplexTransport(pub DuplexStream);

impl Transport for DuplexTransport {
    type Reader = tokio::io::ReadHalf<DuplexStream>;
    type Writer = tokio::io::WriteHalf<DuplexStream>;

    fn split(self) -> (Self::Reader, Self::Writer) {
        tokio::io::split(self.0)
    }
}

/// Process stdin/stdout. The daemon serves exactly one connection here.
pub struct StdioTransport;

impl Transport for StdioTransport {
    type Reader = tokio::io::Stdin;
    type Writer = tokio::io::Stdout;

    fn split(self) -> (Self::Reader, Self::Writer) {
        (tokio::io::stdin(), tokio::io::stdout())
    }
}

#[cfg(unix)]
pub struct UnixSocketTransport(pub tokio::net::UnixStream);

#[cfg(unix)]
impl Transport for UnixSocketTransport {
    type Reader = tokio::net::unix::OwnedReadHalf;
    type Writer = tokio::net::unix::OwnedWriteHalf;

    fn split(self) -> (Self::Reader, Self::Writer) {
        self.0.into_split()
    }
}

/// Binds a Unix listener, removing a stale socket file and setting mode `0600`.
///
/// The caller must already hold the vault-level daemon lock, so any existing file is stale.
#[cfg(unix)]
pub fn bind_unix_listener(path: &std::path::Path) -> std::io::Result<UnixListener> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let listener = UnixListener::bind(path)?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Serves connections on a Unix socket until `shutdown` flips or the daemon is idle.
///
/// Acquiring the vault lock (done by [`Daemon::start`]) guarantees a stale socket file is safe
/// to remove. The socket file is removed on clean exit and the daemon is shut down.
#[cfg(unix)]
pub async fn serve_unix(
    daemon: Daemon,
    idle_grace: Option<Duration>,
    mut shutdown: watch::Receiver<bool>,
) -> std::io::Result<()> {
    let socket_path = daemon.socket_path().to_path_buf();
    let listener = bind_unix_listener(&socket_path)?;
    let handle = daemon.handle();
    let active = Arc::new(AtomicUsize::new(0));
    let result = accept_loop(&handle, &listener, &active, idle_grace, &mut shutdown).await;
    drop(handle);
    match std::fs::remove_file(&socket_path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => eprintln!("intersect daemon: could not remove socket: {err}"),
    }
    daemon.shutdown().await;
    result
}

#[cfg(unix)]
async fn accept_loop(
    handle: &DaemonHandle,
    listener: &UnixListener,
    active: &Arc<AtomicUsize>,
    idle_grace: Option<Duration>,
    shutdown: &mut watch::Receiver<bool>,
) -> std::io::Result<()> {
    let mut tick = tokio::time::interval(grace_tick(idle_grace));
    let mut idle_since = tokio::time::Instant::now();
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        let connection = handle.connect();
                        let active = Arc::clone(active);
                        tokio::spawn(async move {
                            if let Err(err) =
                                serve_connection(connection, UnixSocketTransport(stream), active).await
                            {
                                eprintln!("intersect daemon: connection ended: {err}");
                            }
                        });
                        idle_since = tokio::time::Instant::now();
                    }
                    Err(err) => eprintln!("intersect daemon: accept failed: {err}"),
                }
            }
            _ = tick.tick() => {
                if let Some(grace) = idle_grace {
                    if active.load(std::sync::atomic::Ordering::SeqCst) == 0
                        && !handle.has_in_flight_work()
                    {
                        if idle_since.elapsed() >= grace {
                            break;
                        }
                    } else {
                        idle_since = tokio::time::Instant::now();
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
fn grace_tick(grace: Option<Duration>) -> Duration {
    match grace {
        Some(grace) => (grace / 4).max(Duration::from_millis(10)),
        None => Duration::from_secs(1),
    }
}

/// Serves one NDJSON connection over stdin/stdout until EOF.
pub async fn serve_stdio(daemon: Daemon) -> std::io::Result<()> {
    let handle = daemon.handle();
    let connection = handle.connect();
    let result = serve_connection(connection, StdioTransport, Arc::new(AtomicUsize::new(0))).await;
    drop(handle);
    daemon.shutdown().await;
    result
}

/// Spawns the server side of an in-memory duplex pair. Tests and `--embedded` use this.
pub fn spawn_duplex_connection(
    daemon: &DaemonHandle,
    server: DuplexStream,
) -> tokio::task::JoinHandle<std::io::Result<()>> {
    let connection = daemon.connect();
    tokio::spawn(serve_connection(
        connection,
        DuplexTransport(server),
        Arc::new(AtomicUsize::new(0)),
    ))
}
