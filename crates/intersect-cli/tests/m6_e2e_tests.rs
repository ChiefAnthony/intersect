//! Milestone 6 end-to-end verification against the real `intersect` binary.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command as Process, Output, Stdio};

use intersect_domain::{
    ActiveWorkspaceView, Command, ConfidencePct, HASH_EMBEDDING_DIMS, SemanticSurface, SourceId,
    TrackPhase, UserSubmission, hash_embed,
};
use intersect_memory::{SqliteIndex, VaultStore};
use pdf_extract::content::{Content, Operation};
use pdf_extract::{Document, Object, Stream, dictionary};
use serde_json::Value;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_intersect");

fn run_cli(vault: &Path, args: &[&str]) -> Output {
    Process::new(BIN)
        .arg("--vault")
        .arg(vault)
        .args(args)
        .output()
        .unwrap()
}

fn run_cli_ok(vault: &Path, args: &[&str]) -> Value {
    let output = run_cli(vault, args);
    assert!(
        output.status.success(),
        "`intersect {}` failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "`intersect {}` did not print one JSON value: {err}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn page_stream(text: &str) -> Stream {
    let content = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), 12.into()]),
            Operation::new("Td", vec![72.into(), 720.into()]),
            Operation::new("Tj", vec![Object::string_literal(text.as_bytes().to_vec())]),
            Operation::new("ET", vec![]),
        ],
    };
    Stream::new(dictionary! {}, content.encode().unwrap())
}

fn build_pdf(pages: &[&str]) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });
    let mut kids = Vec::new();
    for text in pages {
        let content_id = doc.add_object(page_stream(text));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => resources_id,
            "Contents" => content_id,
        });
        kids.push(page_id.into());
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => pages.len() as i64,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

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

fn delete_index(vault: &VaultStore) {
    for suffix in ["", "-wal", "-shm"] {
        let mut path = vault.index_path().into_os_string();
        path.push(suffix);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => panic!("failed to delete index file: {err}"),
        }
    }
}

fn idk_answer() -> Command {
    Command::SubmitAnswer {
        submission: UserSubmission::PromptAndReason {
            reasoning_scratchpad: "not sure".into(),
            final_answer: "idk".into(),
            confidence_pct: ConfidencePct::new(20).unwrap(),
        },
    }
}

fn good_answer() -> Command {
    Command::SubmitAnswer {
        submission: UserSubmission::PromptAndReason {
            reasoning_scratchpad: "quorum intersection and term monotonicity".into(),
            final_answer: "a majority agrees on the committed entry".into(),
            confidence_pct: ConfidencePct::new(90).unwrap(),
        },
    }
}

fn flaw_answer() -> Command {
    Command::SubmitAnswer {
        submission: UserSubmission::FlawSpotter {
            selected_spans: vec![intersect_domain::CodeSpan {
                start_line: 3,
                end_line: 3,
            }],
            explanation: "the inclusive range reads one element past the end".into(),
            confidence_pct: ConfidencePct::new(85).unwrap(),
        },
    }
}

struct JsonSession {
    child: Child,
    stdin: Option<ChildStdin>,
    reader: BufReader<ChildStdout>,
    frame: Value,
}

impl JsonSession {
    fn spawn(vault: &Path, args: &[&str]) -> Self {
        let mut child = Process::new(BIN)
            .arg("--vault")
            .arg(vault)
            .args(["--embedded", "--mock", "--json"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        let n = reader.read_line(&mut line).unwrap();
        assert!(
            n > 0,
            "intersect start closed stdout before its first frame"
        );
        let frame = parse_frame(&line);
        Self {
            child,
            stdin,
            reader,
            frame,
        }
    }

    fn view(&self) -> ActiveWorkspaceView {
        serde_json::from_value(self.frame["view"].clone()).unwrap()
    }

    fn send(&mut self, command: &Command) -> ActiveWorkspaceView {
        let stdin = self.stdin.as_mut().expect("session already closed");
        writeln!(stdin, "{}", serde_json::to_string(command).unwrap()).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        let n = self.reader.read_line(&mut line).unwrap();
        assert!(n > 0, "intersect exited before answering {command:?}");
        self.frame = parse_frame(&line);
        self.view()
    }

    fn finish(mut self) {
        drop(self.stdin.take());
        let status = self.child.wait().unwrap();
        assert!(status.success(), "intersect exited with {status}");
    }
}

fn parse_frame(line: &str) -> Value {
    assert!(
        !line.contains("grounding_rubric"),
        "rubric leaked into the JSON stream: {line}"
    );
    let frame: Value = serde_json::from_str(line.trim())
        .unwrap_or_else(|err| panic!("frame is not JSON ({err}): {line:?}"));
    assert!(frame.get("error").is_none(), "engine error frame: {frame}");
    frame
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

    let mut excerpt = None;
    for _ in 0..40 {
        let view = session.view();
        if let Some(fields) = excerpt_fields(&view) {
            excerpt = Some(fields);
            break;
        }
        let command = match &view.surface {
            SemanticSurface::SkillMapSurface {
                placement_review: true,
                ..
            } => Command::ConfirmPlacement {
                override_focus: None,
            },
            SemanticSurface::SessionDebriefSurface {
                track_completed: false,
                ..
            } => Command::StartNextBlock,
            SemanticSurface::FlawSpotterSurface { .. } => flaw_answer(),
            _ if view.header.phase == TrackPhase::Diagnostic => idk_answer(),
            SemanticSurface::SessionDebriefSurface {
                track_completed: true,
                ..
            } => panic!("track completed before an excerpt interrogation was presented"),
            _ => good_answer(),
        };
        session.send(&command);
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
    let focus = session.view().header.visible_focus.clone().unwrap();
    let before = vault.load_subskill(&focus).unwrap();
    let after_view = session.send(&Command::SubmitAnswer {
        submission: UserSubmission::ExcerptInterrogation {
            reasoning_scratchpad: "A majority guarantees overlapping quorums.".into(),
            final_answer: "Without a majority two leaders could both commit an entry.".into(),
            confidence_pct: ConfidencePct::new(90).unwrap(),
        },
    });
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
