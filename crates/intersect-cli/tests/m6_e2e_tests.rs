//! Milestone 6 end-to-end verification against the real `intersect` binary.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::{JsonSession, build_pdf, delete_index, next_command, run_cli, run_cli_ok};
use intersect_domain::{
    ActiveWorkspaceView, Command, ConfidencePct, HASH_EMBEDDING_DIMS, SemanticSurface, SourceId,
    UserSubmission, hash_embed,
};
use intersect_memory::{SqliteIndex, VaultStore};
use tempfile::TempDir;

fn repo_fixture(dir: &Path) -> PathBuf {
    let repo = dir.join("mini-repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(
        repo.join("src/raft.md"),
        "# Leader Election\n\nRaft uses randomized election timeouts to break ties.\n\n# Replication\n\nA leader replicates entries to a majority quorum.\n",
    )
    .unwrap();
    fs::write(
        repo.join("src/lib.rs"),
        "pub fn quorum(n: usize) -> usize {\n    n / 2 + 1\n}\n",
    )
    .unwrap();
    repo
}

fn pdf_fixture(dir: &Path) -> PathBuf {
    let path = dir.join("raft.pdf");
    fs::write(
        &path,
        build_pdf(&[
            "Raft leader election uses randomized timeouts.",
            "Log replication requires majority quorum agreement.",
        ]),
    )
    .unwrap();
    path
}

fn normalize_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn excerpt_fields(
    view: &ActiveWorkspaceView,
) -> Option<(SourceId, String, String, String, String)> {
    match &view.surface {
        SemanticSurface::ExcerptInterrogationSurface {
            source_id,
            citation,
            excerpt_markdown,
            highlighted_anchor,
            question,
        } => Some((
            source_id.clone(),
            citation.clone(),
            excerpt_markdown.clone(),
            highlighted_anchor.clone(),
            question.clone(),
        )),
        _ => None,
    }
}

#[test]
fn embedded_ingest_fails_fast_without_an_embedder() {
    let tmp = TempDir::new().unwrap();
    let repo = repo_fixture(tmp.path());
    let output = run_cli(
        tmp.path(),
        &["--embedded", "ingest", repo.to_str().unwrap()],
    );
    assert!(!output.status.success(), "ingest should have failed fast");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("embeddings") || stderr.contains("--embedder hash"),
        "missing actionable embedder error: {stderr}"
    );
    assert!(
        VaultStore::open_without_reconcile(tmp.path())
            .unwrap()
            .list_sources()
            .unwrap()
            .is_empty(),
        "a failed ingest must not publish a source note"
    );
}

#[test]
fn full_m6_source_ingest_rebuild_and_excerpt_flow() {
    let tmp = TempDir::new().unwrap();
    let repo = repo_fixture(tmp.path());
    let pdf = pdf_fixture(tmp.path());

    // 1. Ingest both sources through the real binary, then prove idempotency.
    let repo_result = run_cli_ok(
        tmp.path(),
        &[
            "--embedded",
            "--json",
            "ingest",
            repo.to_str().unwrap(),
            "--embedder",
            "hash",
        ],
    );
    assert_eq!(repo_result["reused_existing"], false);
    let repo_id = SourceId::new(repo_result["source"]["source_id"].as_str().unwrap()).unwrap();
    let repo_chunks = repo_result["chunk_count"].as_u64().unwrap() as usize;
    assert!(repo_chunks > 0);

    let pdf_result = run_cli_ok(
        tmp.path(),
        &[
            "--embedded",
            "--json",
            "ingest",
            pdf.to_str().unwrap(),
            "--embedder",
            "hash",
        ],
    );
    let pdf_id = SourceId::new(pdf_result["source"]["source_id"].as_str().unwrap()).unwrap();
    let pdf_chunks = pdf_result["chunk_count"].as_u64().unwrap() as usize;
    assert!(pdf_chunks > 0);

    let again = run_cli_ok(
        tmp.path(),
        &[
            "--embedded",
            "--json",
            "ingest",
            repo.to_str().unwrap(),
            "--embedder",
            "hash",
        ],
    );
    assert_eq!(again["reused_existing"], true);
    assert_eq!(again["source"]["source_id"], repo_id.as_str());

    // 2. Canonical source notes and a populated index with vectors.
    let vault = VaultStore::open(tmp.path()).unwrap();
    assert!(vault.source_path(&repo_id).exists());
    assert!(vault.source_path(&pdf_id).exists());
    let total_chunks = repo_chunks + pdf_chunks;
    {
        let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
        assert_eq!(index.source_count().unwrap(), 2);
        assert_eq!(index.source_vector_count().unwrap(), total_chunks);
        assert_eq!(
            index.list_source_chunks(&repo_id, 100).unwrap().len(),
            repo_chunks
        );
        assert_eq!(
            index.list_source_chunks(&pdf_id, 100).unwrap().len(),
            pdf_chunks
        );
    }

    // 3. Delete the index. Rebuild without an embedder must fail fast; with hash it restores
    //    chunks and vectors.
    delete_index(&vault);
    let failed = run_cli(tmp.path(), &["--json", "vault", "rebuild"]);
    assert!(
        !failed.status.success(),
        "rebuild without an embedder should fail when vectors are missing"
    );
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(
        stderr.contains("embeddings") || stderr.contains("--embedder hash"),
        "missing actionable rebuild error: {stderr}"
    );

    let rebuilt = run_cli_ok(
        tmp.path(),
        &["--json", "vault", "rebuild", "--embedder", "hash"],
    );
    assert_eq!(rebuilt["sources"], 2);
    assert_eq!(rebuilt["vectors"], total_chunks as u64);
    assert_eq!(rebuilt["backfilled"], total_chunks as u64);

    let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    assert_eq!(index.source_count().unwrap(), 2);
    assert_eq!(index.source_vector_count().unwrap(), total_chunks);
    assert_eq!(
        index.list_source_chunks(&repo_id, 100).unwrap().len(),
        repo_chunks
    );
    assert_eq!(
        index.list_source_chunks(&pdf_id, 100).unwrap().len(),
        pdf_chunks
    );
    let query = hash_embed("randomized election timeouts", HASH_EMBEDDING_DIMS);
    let hits = index.search_source_chunks_vec(&query, &[], 5).unwrap();
    assert!(!hits.is_empty(), "vector search returned no source chunks");
    drop(index);

    // 4. Start a sourced track through the binary. The embedded daemon must forward --mock so
    //    the start-time re-ingest resolves the offline hash embedder.
    let mut session = JsonSession::spawn(
        tmp.path(),
        &[
            "start",
            "Raft consensus",
            "--source",
            repo.to_str().unwrap(),
            "--source",
            pdf.to_str().unwrap(),
        ],
    );

    let mut current = session.first.view.clone();
    let mut excerpt = None;
    for _ in 0..40 {
        if let Some(fields) = excerpt_fields(&current) {
            excerpt = Some(fields);
            break;
        }
        assert!(
            !matches!(
                current.surface,
                SemanticSurface::SessionDebriefSurface {
                    track_completed: true,
                    ..
                }
            ),
            "track completed before an excerpt interrogation was presented"
        );
        let command = next_command(&current);
        current = session.send(&command).view;
    }
    let (source_id, citation, excerpt_markdown, anchor, question) =
        excerpt.expect("no ExcerptInterrogationSurface within 40 turns");
    let ingested = [repo_id.clone(), pdf_id.clone()];
    assert!(
        ingested.contains(&source_id),
        "excerpt source {source_id} was not one of the ingested sources"
    );
    assert!(!question.trim().is_empty());
    assert!(
        normalize_whitespace(&excerpt_markdown).contains(&normalize_whitespace(&anchor)),
        "anchor `{anchor}` does not occur verbatim in the excerpt"
    );

    // Citation and anchor must match an authoritative stored chunk.
    let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    let stored = index.list_source_chunks(&source_id, usize::MAX).unwrap();
    let chunk = stored
        .iter()
        .find(|chunk| chunk.citation == citation)
        .unwrap_or_else(|| panic!("citation `{citation}` is not a stored source chunk"));
    assert!(
        normalize_whitespace(&chunk.content).contains(&normalize_whitespace(&anchor)),
        "anchor `{anchor}` is not in chunk `{}`",
        chunk.citation
    );
    drop(index);

    // 5. Grade the excerpt over JSON stdin. The turn must commit and advance mastery/FSRS.
    let focus = current.header.visible_focus.clone().unwrap();
    let before = vault.load_subskill(&focus).unwrap();
    let after_view = session
        .send(&Command::SubmitAnswer {
            submission: UserSubmission::ExcerptInterrogation {
                reasoning_scratchpad: "A majority guarantees overlapping quorums.".into(),
                final_answer: "Without a majority two leaders could both commit an entry.".into(),
                confidence_pct: ConfidencePct::new(90).unwrap(),
            },
        })
        .view;
    assert!(
        !matches!(
            after_view.surface,
            SemanticSurface::ExcerptInterrogationSurface { .. }
        ),
        "grading did not advance past the excerpt surface"
    );
    let after = vault.load_subskill(&focus).unwrap();
    assert!(after.mastery_level >= before.mastery_level);
    assert!(after.fsrs.last_reviewed.is_some());
    assert!(after.fsrs.stability >= before.fsrs.stability);

    // 6. Grounded topic and bidirectional source links.
    let topic_id = intersect_domain::TopicId::from_title("Raft consensus").unwrap();
    let topic = vault.load_topic(&topic_id).unwrap();
    for id in &ingested {
        assert!(
            topic.sources.contains(id),
            "topic is missing ingested source {id}"
        );
        let record = vault.load_source(id).unwrap();
        assert!(
            record.topics.contains(&topic_id),
            "source {id} does not link back to the topic"
        );
    }
    assert!(!vault.load_dag().unwrap().subskills.is_empty());
    assert!(
        vault.subskills_dir().read_dir().unwrap().any(|entry| entry
            .unwrap()
            .path()
            .extension()
            .is_some_and(|e| e == "md"))
    );

    session.finish();
}
