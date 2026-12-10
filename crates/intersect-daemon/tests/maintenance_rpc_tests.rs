//! `rebuild_vault` and `backfill_embeddings`, and the `auto` embedder, over JSON-RPC.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use intersect_agents::MockLlmProvider;
use intersect_daemon::{Daemon, DaemonHandle, DaemonOptions, spawn_duplex_connection};
use intersect_protocol::methods;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf};
use tokio::time::timeout;

const FRAME_TIMEOUT: Duration = Duration::from_secs(20);

fn options(tmp: &TempDir, mock: bool) -> DaemonOptions {
    let mut options = DaemonOptions::new(tmp.path(), Arc::new(MockLlmProvider::new()));
    options.socket_path = tmp.path().join("intersect.sock");
    options.start_watcher = false;
    options.mock = mock;
    options
}

async fn start(tmp: &TempDir, mock: bool) -> (Daemon, RpcClient) {
    let daemon = Daemon::start(options(tmp, mock)).await.unwrap();
    let client = connect(&daemon.handle()).await;
    (daemon, client)
}

struct RpcClient {
    reader: BufReader<ReadHalf<DuplexStream>>,
    writer: WriteHalf<DuplexStream>,
    next_id: u64,
}

impl RpcClient {
    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let frame = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let mut line = serde_json::to_string(&frame).unwrap();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await.unwrap();
        self.writer.flush().await.unwrap();
        loop {
            let mut response = String::new();
            let read = timeout(FRAME_TIMEOUT, self.reader.read_line(&mut response))
                .await
                .expect("timed out waiting for a daemon frame")
                .unwrap();
            assert!(read > 0, "the daemon closed the connection");
            let value: Value = serde_json::from_str(response.trim()).unwrap();
            if value.get("id") == Some(&json!(id)) {
                return value;
            }
        }
    }

    async fn call_ok(&mut self, method: &str, params: Value) -> Value {
        let frame = self.call(method, params).await;
        if let Some(error) = frame.get("error") {
            panic!("request `{method}` failed: {error}");
        }
        frame["result"].clone()
    }

    async fn call_error(&mut self, method: &str, params: Value) -> Value {
        let frame = self.call(method, params).await;
        frame
            .get("error")
            .cloned()
            .unwrap_or_else(|| panic!("request `{method}` unexpectedly succeeded: {frame}"))
    }
}

async fn connect(handle: &DaemonHandle) -> RpcClient {
    let (client, server) = tokio::io::duplex(64 * 1024);
    spawn_duplex_connection(handle, server);
    let (reader, writer) = tokio::io::split(client);
    RpcClient {
        reader: BufReader::new(reader),
        writer,
        next_id: 1,
    }
}

fn write_book(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("systems.md");
    std::fs::write(
        &path,
        "# Introduction\n\nConsensus begins with a shared problem statement.\n\n\
         # Methods\n\nLeaders replicate a log to a quorum.\n",
    )
    .unwrap();
    path
}

async fn ingest(client: &mut RpcClient, path: &Path, embedder: Option<&str>) -> Value {
    let mut params = json!({ "path": path.to_string_lossy(), "title": "Systems" });
    if let Some(embedder) = embedder {
        params["embedder"] = json!(embedder);
    }
    client.call_ok(methods::INGEST_SOURCE, params).await
}

#[tokio::test]
async fn rebuild_then_backfill_restores_every_chunk_vector() {
    let dir = TempDir::new().unwrap();
    let (daemon, mut client) = start(&dir, true).await;
    let book = write_book(dir.path());
    let ingested = ingest(&mut client, &book, None).await;
    let chunks = ingested["chunk_count"].as_u64().unwrap();
    assert!(chunks > 0);

    let rebuilt = client.call_ok(methods::REBUILD_VAULT, json!({})).await;
    assert_eq!(rebuilt["sources"], json!(1));
    assert!(rebuilt["topics"].is_u64() && rebuilt["subskills"].is_u64());

    let backfilled = client
        .call_ok(methods::BACKFILL_EMBEDDINGS, json!({}))
        .await;
    let restored = backfilled["vectors"].as_u64().unwrap();
    assert_eq!(
        backfilled["backfilled"].as_u64().unwrap() + rebuilt["vectors"].as_u64().unwrap(),
        restored,
        "a rebuild plus a backfill must leave one vector per chunk"
    );
    assert_eq!(restored, chunks);

    let again = client
        .call_ok(methods::BACKFILL_EMBEDDINGS, json!({}))
        .await;
    assert_eq!(again["backfilled"], json!(0));
    assert_eq!(again["vectors"].as_u64().unwrap(), chunks);
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn rebuild_is_refused_while_a_session_is_attached() {
    let dir = TempDir::new().unwrap();
    let (daemon, mut client) = start(&dir, true).await;
    client
        .call_ok(methods::START_TRACK, json!({ "topic": "Raft consensus" }))
        .await;

    let error = client.call_error(methods::REBUILD_VAULT, json!({})).await;
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("session is open"), "{error}");

    // Backfill only adds vectors, so an open session does not block it.
    client
        .call_ok(methods::BACKFILL_EMBEDDINGS, json!({}))
        .await;

    client.call_ok(methods::DETACH_SESSION, json!({})).await;
    // The actor may still be finishing its first turn; rebuild once it has gone idle.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let frame = client.call(methods::REBUILD_VAULT, json!({})).await;
        if frame.get("error").is_none() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "rebuild never succeeded after detach: {frame}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn auto_embedder_falls_back_to_hash_when_the_vault_configures_none() {
    let dir = TempDir::new().unwrap();
    // mock = false: the vault has no [embeddings], so a bare ingest fails fast.
    let (daemon, mut client) = start(&dir, false).await;
    let book = write_book(dir.path());

    let error = client
        .call_error(
            methods::INGEST_SOURCE,
            json!({ "path": book.to_string_lossy() }),
        )
        .await;
    assert_eq!(error["data"]["kind"], json!("invalid_params"), "{error}");

    let ingested = ingest(&mut client, &book, Some("auto")).await;
    assert!(ingested["chunk_count"].as_u64().unwrap() > 0);

    let backfilled = client
        .call_ok(methods::BACKFILL_EMBEDDINGS, json!({ "embedder": "auto" }))
        .await;
    assert_eq!(backfilled["backfilled"], json!(0));
    assert!(daemon.shutdown().await);
}
