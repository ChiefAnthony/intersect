use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use chrono::{Duration, Utc};
use intersect_agents::provider::BoxFuture;
use intersect_agents::{
    AgentError, CompletionRequest, CompletionResponse, LlmProvider, MockLlmProvider,
};
use intersect_daemon::{ReviewRuntime, RuntimeError, SessionRuntime};
use intersect_domain::{
    Command, ConfidencePct, FsrsState, MasteryLevel, SemanticSurface, SourceChunk, SourceChunkRef,
    SourceId, SourceKind, SourceRecord, SourceScope, Subskill, SubskillId, Topic, TopicId,
    TrackPhase, UserSubmission,
};
use intersect_memory::{
    ChunkedSource, PdfExtractorMode, VaultConfig, VaultStore, chunk_source_path_with_mode,
    source_id_for,
};
use pdf_extract::content::{Content, Operation};
use pdf_extract::{Document, Object, Stream, dictionary};
use tempfile::TempDir;

struct SpyProvider {
    inner: MockLlmProvider,
    calls: AtomicUsize,
    requests: Mutex<Vec<CompletionRequest>>,
}

impl SpyProvider {
    fn new() -> Self {
        Self {
            inner: MockLlmProvider::new(),
            calls: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<CompletionRequest> {
        self.requests.lock().unwrap().clone()
    }

    fn prompts_for_role(&self, role: &str) -> Vec<String> {
        let marker = format!("ROLE={role}");
        self.requests()
            .into_iter()
            .filter(|request| {
                request
                    .dynamic_prompt
                    .lines()
                    .next()
                    .is_some_and(|line| line.trim() == marker)
            })
            .map(|request| request.dynamic_prompt)
            .collect()
    }
}

impl LlmProvider for SpyProvider {
    fn complete<'a>(
        &'a self,
        req: &'a CompletionRequest,
    ) -> BoxFuture<'a, Result<CompletionResponse, AgentError>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.requests.lock().unwrap().push(req.clone());
            self.inner.complete(req).await
        })
    }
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

fn hash_config() -> VaultConfig {
    let mut config = VaultConfig::default();
    config.embeddings.provider = "hash".into();
    config.embeddings.model = "hash".into();
    config.embeddings.dimensions = intersect_domain::HASH_EMBEDDING_DIMS;
    config
}

fn seed_source(
    vault: &VaultStore,
    dir: &Path,
    name: &str,
    pages: &[&str],
) -> (SourceId, ChunkedSource, PathBuf) {
    let path = dir.join(name);
    fs::write(&path, build_pdf(pages)).unwrap();
    let canonical = fs::canonicalize(&path).unwrap();
    let source_id = source_id_for(&canonical).unwrap();
    let chunked =
        chunk_source_path_with_mode(&source_id, &canonical, PdfExtractorMode::Auto).unwrap();
    let record = SourceRecord {
        id: source_id.clone(),
        title: chunked.title.clone(),
        kind: SourceKind::Pdf,
        origin_path: canonical.to_string_lossy().into_owned(),
        content_hash: chunked.content_hash.clone(),
        ingested_at: Utc::now(),
        chunk_count: chunked.chunks.len(),
        topics: Vec::new(),
        summary_markdown: chunked.outline_markdown.clone(),
        detected_language: Default::default(),
    };
    vault.save_source(&record).unwrap();
    (source_id, chunked, path)
}

fn scope(
    source_id: &SourceId,
    content_hash: &str,
    page_start: Option<u32>,
    page_end: Option<u32>,
) -> SourceScope {
    SourceScope {
        source_id: source_id.clone(),
        source_content_hash: content_hash.into(),
        section_indices: Vec::new(),
        page_start,
        page_end,
    }
}

fn save_topic(
    vault: &VaultStore,
    topic_id: &TopicId,
    title: &str,
    sources: Vec<SourceId>,
    scopes: Vec<SourceScope>,
    subskills: Vec<SubskillId>,
) {
    vault
        .save_topic(&Topic {
            id: topic_id.clone(),
            title: title.into(),
            target_level: MasteryLevel::INDEPENDENT,
            subskills,
            parent_topic: None,
            sources,
            overview_markdown: format!("# {title}\n"),
            source_scopes: scopes,
            placement_completed: false,
            study_language: Default::default(),
        })
        .unwrap();
}

#[allow(clippy::too_many_arguments)]
fn save_subskill(
    vault: &VaultStore,
    id: &SubskillId,
    title: &str,
    topics: Vec<TopicId>,
    mastery: MasteryLevel,
    target: MasteryLevel,
    anchors: Vec<SourceChunkRef>,
    fsrs: FsrsState,
) {
    vault
        .save_subskill(&Subskill {
            id: id.clone(),
            title: title.into(),
            topics,
            mastery_level: mastery,
            target_level: target,
            prerequisites: Vec::new(),
            prerequisite_weights: BTreeMap::new(),
            fsrs,
            evidence_at_current_level: Vec::new(),
            last_applied_events: BTreeMap::new(),
            notes_markdown: format!("Notes for {title}.\n"),
            source_anchors: anchors,
        })
        .unwrap();
}

fn anchor_for(chunk: &SourceChunk) -> SourceChunkRef {
    SourceChunkRef {
        source_id: chunk.source_id.clone(),
        chunk_index: chunk.chunk_index,
        citation: chunk.citation.clone(),
        content_hash: chunk.content_hash.clone(),
    }
}

fn due_fsrs() -> FsrsState {
    let last = Utc::now() - Duration::days(2);
    FsrsState {
        stability: 1.0,
        difficulty: 5.0,
        last_reviewed: Some(last),
        due: Some(last + Duration::days(1)),
    }
}

async fn submit(rt: &mut SessionRuntime, submission: UserSubmission) {
    rt.dispatch(Command::SubmitAnswer { submission })
        .await
        .unwrap();
}

async fn complete_diagnostic(rt: &mut SessionRuntime) {
    while rt.state().phase == TrackPhase::Diagnostic {
        submit(
            rt,
            UserSubmission::PromptAndReason {
                reasoning_scratchpad: "not sure".into(),
                final_answer: "idk".into(),
                confidence_pct: ConfidencePct::new(20).unwrap(),
            },
        )
        .await;
    }
    rt.dispatch(Command::ConfirmPlacement {
        override_focus: None,
    })
    .await
    .unwrap();
}

fn grounded_tutor_prompts(provider: &SpyProvider) -> Vec<String> {
    provider
        .prompts_for_role("tutor")
        .into_iter()
        .filter(|prompt| prompt.contains("GROUNDING_PASSAGES:"))
        .collect()
}

fn citation_pages(prompt: &str, filename: &str) -> Vec<u32> {
    let prefix = format!("{filename} p.");
    prompt
        .lines()
        .filter_map(|line| line.split_once("citation=").map(|(_, rest)| rest))
        .filter_map(|citation| citation.trim().strip_prefix(&prefix))
        .filter_map(|page| {
            page.split_whitespace()
                .next()
                .and_then(|page| page.parse::<u32>().ok())
        })
        .collect()
}

#[tokio::test]
async fn missing_origin_fails_closed_with_zero_provider_calls_and_no_mastery_change() {
    let dir = TempDir::new().unwrap();
    let vault = VaultStore::open(dir.path()).unwrap();
    vault.save_config(&hash_config()).unwrap();
    let source_id = SourceId::new("gone-source").unwrap();
    let record = SourceRecord {
        id: source_id.clone(),
        title: "Gone".into(),
        kind: SourceKind::Pdf,
        origin_path: dir
            .path()
            .join("missing.pdf")
            .to_string_lossy()
            .into_owned(),
        content_hash: "deadbeefdeadbeef".into(),
        ingested_at: Utc::now(),
        chunk_count: 3,
        topics: Vec::new(),
        summary_markdown: String::new(),
        detected_language: Default::default(),
    };
    vault.save_source(&record).unwrap();
    let topic_id = TopicId::new("gone-book").unwrap();
    let subskill_id = SubskillId::new("gone-book-foundations").unwrap();
    save_subskill(
        &vault,
        &subskill_id,
        "Gone Foundations",
        vec![topic_id.clone()],
        MasteryLevel::GUIDED,
        MasteryLevel::INDEPENDENT,
        Vec::new(),
        FsrsState::default(),
    );
    save_topic(
        &vault,
        &topic_id,
        "Gone Book",
        vec![source_id.clone()],
        vec![scope(&source_id, "deadbeefdeadbeef", None, None)],
        vec![subskill_id.clone()],
    );
    let before = vault.load_subskill(&subskill_id).unwrap();

    let provider = Arc::new(SpyProvider::new());
    let error = match SessionRuntime::start_track_with_model(
        vault.clone(),
        Arc::clone(&provider),
        "Gone Book".into(),
        Some(MasteryLevel::INDEPENDENT),
        false,
        None,
    )
    .await
    {
        Ok(_) => panic!("missing origin must fail closed"),
        Err(error) => error,
    };

    assert!(
        matches!(error, RuntimeError::GroundingUnavailable(_)),
        "unexpected error: {error}"
    );
    assert_eq!(provider.calls(), 0, "the provider must not be called");
    assert_eq!(
        vault.load_subskill(&subskill_id).unwrap(),
        before,
        "a failed grounding attempt must not mutate mastery or FSRS"
    );
}

#[tokio::test]
async fn revision_drift_fails_closed_with_zero_provider_calls() {
    let dir = TempDir::new().unwrap();
    let vault = VaultStore::open(dir.path()).unwrap();
    vault.save_config(&hash_config()).unwrap();
    let (source_id, chunked, path) =
        seed_source(&vault, dir.path(), "book.pdf", &["original text"]);
    let topic_id = TopicId::new("drift-book").unwrap();
    save_topic(
        &vault,
        &topic_id,
        "Drift Book",
        vec![source_id.clone()],
        vec![scope(&source_id, &chunked.content_hash, None, None)],
        Vec::new(),
    );

    // Re-ingest by editing the origin and publishing the new revision, while the topic keeps
    // the old pinned hash.
    fs::write(&path, build_pdf(&["edited text"])).unwrap();
    let canonical = fs::canonicalize(&path).unwrap();
    let reingested =
        chunk_source_path_with_mode(&source_id, &canonical, PdfExtractorMode::Auto).unwrap();
    vault
        .save_source(&SourceRecord {
            id: source_id.clone(),
            title: reingested.title.clone(),
            kind: SourceKind::Pdf,
            origin_path: canonical.to_string_lossy().into_owned(),
            content_hash: reingested.content_hash.clone(),
            ingested_at: Utc::now(),
            chunk_count: reingested.chunks.len(),
            topics: Vec::new(),
            summary_markdown: reingested.outline_markdown.clone(),
            detected_language: Default::default(),
        })
        .unwrap();

    let provider = Arc::new(SpyProvider::new());
    let error = match SessionRuntime::start_track_with_model(
        vault,
        Arc::clone(&provider),
        "Drift Book".into(),
        Some(MasteryLevel::INDEPENDENT),
        false,
        None,
    )
    .await
    {
        Ok(_) => panic!("revision drift must fail closed"),
        Err(error) => error,
    };

    assert!(
        matches!(error, RuntimeError::GroundingUnavailable(_)),
        "unexpected error: {error}"
    );
    assert_eq!(provider.calls(), 0, "drift must stop before any LLM call");
}

#[tokio::test]
async fn page_subrange_flows_into_curriculum_and_tutor_prompts_only() {
    let dir = TempDir::new().unwrap();
    let vault = VaultStore::open(dir.path()).unwrap();
    vault.save_config(&hash_config()).unwrap();
    let pages: Vec<String> = (1..=13)
        .map(|page| format!("unique body for page {page}"))
        .collect();
    let refs: Vec<&str> = pages.iter().map(String::as_str).collect();
    let (source_id, chunked, _) = seed_source(&vault, dir.path(), "paged.pdf", &refs);
    let topic_id = TopicId::new("paged-book").unwrap();
    save_topic(
        &vault,
        &topic_id,
        "Paged Book",
        vec![source_id.clone()],
        vec![scope(&source_id, &chunked.content_hash, Some(5), Some(6))],
        Vec::new(),
    );

    let provider = Arc::new(SpyProvider::new());
    let mut rt = SessionRuntime::start_track_with_model(
        vault,
        Arc::clone(&provider),
        "Paged Book".into(),
        Some(MasteryLevel::INDEPENDENT),
        false,
        None,
    )
    .await
    .unwrap();

    let architect = provider
        .prompts_for_role("architect")
        .pop()
        .expect("architect prompt");
    let pages_seen = citation_pages(&architect, "paged.pdf");
    assert!(!pages_seen.is_empty());
    assert!(
        pages_seen.iter().all(|page| (5..=6).contains(page)),
        "architect saw pages {pages_seen:?}"
    );

    complete_diagnostic(&mut rt).await;
    let tutor = grounded_tutor_prompts(&provider)
        .pop()
        .expect("a grounded tutor prompt");
    let tutor_pages = citation_pages(&tutor, "paged.pdf");
    assert!(!tutor_pages.is_empty());
    assert!(
        tutor_pages.iter().all(|page| (5..=6).contains(page)),
        "tutor saw pages {tutor_pages:?}"
    );
}

#[tokio::test]
async fn shared_subskill_filters_chapter_a_anchors_out_of_chapter_b() {
    let dir = TempDir::new().unwrap();
    let vault = VaultStore::open(dir.path()).unwrap();
    vault.save_config(&hash_config()).unwrap();
    let (source_a, chunked_a, _) = seed_source(
        &vault,
        dir.path(),
        "a.pdf",
        &["Alpha private chapter text."],
    );
    let (source_b, chunked_b, _) =
        seed_source(&vault, dir.path(), "b.pdf", &["Beta private chapter text."]);

    let topic_a = TopicId::new("chapter-a").unwrap();
    let topic_b = TopicId::new("chapter-b").unwrap();
    let shared = SubskillId::new("chapter-b-foundations").unwrap();
    let mechanics = SubskillId::new("chapter-b-mechanics").unwrap();
    let edge = SubskillId::new("chapter-b-edge-cases").unwrap();
    let synthesis = SubskillId::new("chapter-b-synthesis").unwrap();

    save_subskill(
        &vault,
        &shared,
        "Shared Foundations",
        vec![topic_a.clone(), topic_b.clone()],
        MasteryLevel::GUIDED,
        MasteryLevel::INDEPENDENT,
        vec![anchor_for(&chunked_a.chunks[0])],
        FsrsState::default(),
    );
    for id in [&mechanics, &edge, &synthesis] {
        save_subskill(
            &vault,
            id,
            id.as_str(),
            vec![topic_b.clone()],
            MasteryLevel::INDEPENDENT,
            MasteryLevel::INDEPENDENT,
            Vec::new(),
            FsrsState::default(),
        );
    }
    save_topic(
        &vault,
        &topic_a,
        "Chapter A",
        vec![source_a.clone()],
        vec![scope(&source_a, &chunked_a.content_hash, None, None)],
        vec![shared.clone()],
    );
    save_topic(
        &vault,
        &topic_b,
        "Chapter B",
        vec![source_b.clone()],
        vec![scope(&source_b, &chunked_b.content_hash, None, None)],
        vec![
            shared.clone(),
            mechanics.clone(),
            edge.clone(),
            synthesis.clone(),
        ],
    );

    let provider = Arc::new(SpyProvider::new());
    let _rt = SessionRuntime::start_track_with_model(
        vault,
        Arc::clone(&provider),
        "Chapter B".into(),
        Some(MasteryLevel::INDEPENDENT),
        false,
        None,
    )
    .await
    .unwrap();

    // The seeded topic is placed, so deep study opens directly and still grounds its tutor turn.
    let prompts = grounded_tutor_prompts(&provider);
    assert!(!prompts.is_empty(), "expected grounded tutor prompts");
    for prompt in prompts {
        assert!(
            prompt.contains("Beta private chapter text."),
            "Chapter B passages missing: {prompt}"
        );
        assert!(
            !prompt.contains("Alpha private chapter text."),
            "Chapter A anchors leaked into Chapter B: {prompt}"
        );
    }
}

#[tokio::test]
async fn standalone_review_unions_grounding_across_all_topic_memberships() {
    let dir = TempDir::new().unwrap();
    let vault = VaultStore::open(dir.path()).unwrap();
    vault.save_config(&hash_config()).unwrap();
    let (source_id, chunked, _) = seed_source(
        &vault,
        dir.path(),
        "review.pdf",
        &["Reviewed sourced passage."],
    );
    let unsourced_topic = TopicId::new("unsourced-topic").unwrap();
    let sourced_topic = TopicId::new("sourced-topic").unwrap();
    let subskill_id = SubskillId::new("shared-review-skill").unwrap();
    save_topic(
        &vault,
        &unsourced_topic,
        "Unsourced Topic",
        Vec::new(),
        Vec::new(),
        vec![subskill_id.clone()],
    );
    save_topic(
        &vault,
        &sourced_topic,
        "Sourced Topic",
        vec![source_id.clone()],
        vec![scope(&source_id, &chunked.content_hash, None, None)],
        vec![subskill_id.clone()],
    );
    save_subskill(
        &vault,
        &subskill_id,
        "Shared Review Skill",
        vec![unsourced_topic, sourced_topic],
        MasteryLevel::DEVELOPING,
        MasteryLevel::INDEPENDENT,
        vec![anchor_for(&chunked.chunks[0])],
        due_fsrs(),
    );

    let provider = Arc::new(SpyProvider::new());
    let _review = ReviewRuntime::start(vault, Arc::clone(&provider), false, None)
        .await
        .unwrap();

    let prompts = grounded_tutor_prompts(&provider);
    assert!(
        !prompts.is_empty(),
        "review must run under ClosedSource; requests: {:?}",
        provider.requests().len()
    );
    assert!(
        prompts
            .iter()
            .any(|prompt| prompt.contains("Reviewed sourced passage.")),
        "review did not inject the sourced topic's passages"
    );
}

#[tokio::test]
async fn flaw_spotter_and_sandbox_authoring_receive_grounding() {
    let dir = TempDir::new().unwrap();
    let vault = VaultStore::open(dir.path()).unwrap();
    vault.save_config(&hash_config()).unwrap();
    let (source_id, chunked, _) = seed_source(
        &vault,
        dir.path(),
        "authoring.pdf",
        &[
            "Grounded authoring passage one.",
            "Grounded authoring passage two.",
        ],
    );
    let mut record = vault.load_source(&source_id).unwrap();
    record.kind = SourceKind::Codebase;
    vault.save_source(&record).unwrap();
    let topic_id = TopicId::new("authoring-book").unwrap();
    save_topic(
        &vault,
        &topic_id,
        "Authoring Book",
        vec![source_id.clone()],
        vec![scope(&source_id, &chunked.content_hash, None, None)],
        Vec::new(),
    );

    let provider = Arc::new(SpyProvider::new());
    let mut rt = SessionRuntime::start_track_with_model(
        vault,
        Arc::clone(&provider),
        "Authoring Book".into(),
        Some(MasteryLevel::INDEPENDENT),
        false,
        None,
    )
    .await
    .unwrap();
    complete_diagnostic(&mut rt).await;

    let mut saw_flaw = false;
    let mut saw_sandbox = false;
    for _ in 0..20 {
        if saw_flaw && saw_sandbox {
            break;
        }
        match rt.active_view().surface.clone() {
            SemanticSurface::FlawSpotterSurface { .. } => {
                saw_flaw = true;
                submit(
                    &mut rt,
                    UserSubmission::FlawSpotter {
                        selected_spans: vec![intersect_domain::CodeSpan {
                            start_line: 3,
                            end_line: 3,
                        }],
                        explanation: "inclusive upper bound".into(),
                        confidence_pct: ConfidencePct::new(85).unwrap(),
                    },
                )
                .await;
            }
            SemanticSurface::SandboxExerciseSurface { .. } => {
                saw_sandbox = true;
                submit(
                    &mut rt,
                    UserSubmission::SandboxExercise {
                        submitted_artifact: "SELECT COUNT(*) FROM votes WHERE granted = 1;".into(),
                        submit_final: true,
                        confidence_pct: ConfidencePct::new(85).unwrap(),
                    },
                )
                .await;
            }
            SemanticSurface::PromptAndReasonSurface { .. } => {
                submit(
                    &mut rt,
                    UserSubmission::PromptAndReason {
                        reasoning_scratchpad: "grounded reasoning".into(),
                        final_answer: "a majority agrees".into(),
                        confidence_pct: ConfidencePct::new(90).unwrap(),
                    },
                )
                .await;
            }
            _ => break,
        }
    }

    assert!(saw_flaw, "no FlawSpotter surface was presented");
    assert!(saw_sandbox, "no SandboxExercise surface was presented");
    let author_prompts = provider.prompts_for_role("author");
    assert!(
        author_prompts
            .iter()
            .any(|prompt| prompt.contains("GROUNDING_PASSAGES:")
                && prompt.contains("CLOSED_SOURCE_RULE:")),
        "FlawSpotter authoring was not grounded"
    );
    let sandbox_prompts = provider.prompts_for_role("sandbox_author");
    assert!(
        sandbox_prompts
            .iter()
            .any(|prompt| prompt.contains("GROUNDING_PASSAGES:")
                && prompt.contains("CLOSED_SOURCE_RULE:")),
        "Sandbox authoring was not grounded"
    );
}

fn seed_notes_folder(
    vault: &VaultStore,
    dir: &Path,
    files: &[(&str, String)],
) -> (SourceId, ChunkedSource, PathBuf) {
    let root = dir.join("notes");
    fs::create_dir_all(&root).unwrap();
    for (name, body) in files {
        fs::write(root.join(name), body).unwrap();
    }
    let canonical = fs::canonicalize(&root).unwrap();
    let source_id = source_id_for(&canonical).unwrap();
    let chunked =
        chunk_source_path_with_mode(&source_id, &canonical, PdfExtractorMode::Auto).unwrap();
    let record = SourceRecord {
        id: source_id.clone(),
        title: chunked.title.clone(),
        kind: chunked.kind,
        origin_path: canonical.to_string_lossy().into_owned(),
        content_hash: chunked.content_hash.clone(),
        ingested_at: Utc::now(),
        chunk_count: chunked.chunks.len(),
        topics: Vec::new(),
        summary_markdown: chunked.outline_markdown.clone(),
        detected_language: Default::default(),
    };
    vault.save_source(&record).unwrap();
    (source_id, chunked, canonical)
}

const NON_RAFT_TOPICS: &[&str] = &[
    "sourdough starter",
    "container gardening",
    "bicycle maintenance",
    "jazz piano voicings",
    "watercolor washes",
    "hand knitting",
    "coffee brewing",
    "woodworking joints",
    "film photography",
    "chess openings",
    "bread scoring",
    "indoor houseplants",
    "running form",
    "guitar chords",
    "monthly budgeting",
    "sleep hygiene",
    "vegetable fermentation",
    "paper origami",
    "wheel pottery",
    "birdwatching",
    "mushroom foraging",
    "brush calligraphy",
    "tea tasting",
    "tide tables",
    "yoga breathing",
    "chess endgames",
    "compost turning",
];

fn raft_note(index: u32) -> String {
    let mut body = format!("# Raft note {index}\n");
    for aspect in [
        "leader election",
        "log replication",
        "terms and voting",
        "commit index",
        "membership changes",
        "snapshotting",
    ] {
        body.push_str(&format!(
            "\n## Raft {aspect}\n\nRaft keeps {aspect} deterministic. A Raft leader appends entries \
             to its log, replicates them to a majority, and commits only after a quorum acknowledges \
             the term. Followers reject stale Raft terms, and elections use randomized timeouts so a \
             Raft cluster converges without splitting the log.\n"
        ));
    }
    body
}

/// Headers of the chunks rendered into a `SOURCE_EXCERPTS:` block, in prompt order.
fn source_excerpt_headers(prompt: &str) -> Vec<String> {
    let mut headers = Vec::new();
    let mut in_block = false;
    for line in prompt.lines() {
        let trimmed = line.trim();
        if trimmed == "SOURCE_EXCERPTS:" {
            in_block = true;
            continue;
        }
        if !in_block {
            continue;
        }
        if trimmed.starts_with("CLOSED_SOURCE_RULE:") || trimmed.starts_with("Ground the 4-10") {
            break;
        }
        if let Some(rest) = trimmed.strip_prefix("[chunk_index=") {
            headers.push(rest.to_owned());
        }
    }
    headers
}

#[tokio::test]
async fn whole_source_curriculum_ranks_excerpts_by_topic_not_filename_order() {
    let dir = TempDir::new().unwrap();
    let vault = VaultStore::open(dir.path()).unwrap();
    vault.save_config(&hash_config()).unwrap();

    let mut files: Vec<(String, String)> = Vec::new();
    for (index, topic) in NON_RAFT_TOPICS.iter().enumerate() {
        files.push((
            format!("note-{index:02}.md"),
            format!(
                "# {topic}\n\nThis note covers {topic}. Practice it slowly and record what changes.\n"
            ),
        ));
    }
    for index in 1..=3 {
        files.push((format!("z-raft-{index}.md"), raft_note(index)));
    }
    let file_refs: Vec<(&str, String)> = files
        .iter()
        .map(|(name, body)| (name.as_str(), body.clone()))
        .collect();
    let (source_id, chunked, _) = seed_notes_folder(&vault, dir.path(), &file_refs);

    let raft_chunks = chunked
        .chunks
        .iter()
        .filter(|chunk| {
            chunk
                .file_path
                .as_deref()
                .is_some_and(|file| file.starts_with("z-raft"))
        })
        .count();
    assert!(
        raft_chunks >= 18,
        "raft notes should produce enough chunks to fill the excerpt budget, got {raft_chunks}"
    );
    assert!(
        chunked.chunks.len() > 16,
        "the folder must exceed the architect excerpt budget"
    );

    let topic_id = TopicId::new("raft").unwrap();
    save_topic(
        &vault,
        &topic_id,
        "Raft",
        vec![source_id.clone()],
        vec![scope(&source_id, &chunked.content_hash, None, None)],
        Vec::new(),
    );

    let provider = Arc::new(SpyProvider::new());
    let _rt = SessionRuntime::start_track_with_model(
        vault,
        Arc::clone(&provider),
        "Raft".into(),
        Some(MasteryLevel::INDEPENDENT),
        false,
        None,
    )
    .await
    .unwrap();

    let architect = provider
        .prompts_for_role("architect")
        .pop()
        .expect("architect prompt");
    let headers = source_excerpt_headers(&architect);
    assert_eq!(headers.len(), 16, "architect should render 16 excerpts");
    let raft_excerpts = headers
        .iter()
        .filter(|header| header.contains("z-raft"))
        .count();
    assert!(
        raft_excerpts >= 12,
        "expected most curriculum excerpts to be about Raft, got {raft_excerpts}/{}: {headers:?}",
        headers.len()
    );
}
