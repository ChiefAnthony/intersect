//! `rebuild_vault` and `backfill_embeddings`, and the `auto` embedder, over JSON-RPC.

mod common;

use std::path::Path;
use std::time::Duration;

use common::{RpcClient, start_rpc as start};
use intersect_protocol::methods;
use serde_json::{Value, json};
use tempfile::TempDir;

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
