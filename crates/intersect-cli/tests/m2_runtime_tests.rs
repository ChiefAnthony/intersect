//! In-process M2 runtime tests: the belief worker lifecycle, FlawSpotter authoring, stage-aware
//! tutor prompts, and resume recovery at every kind of tutor turn the pacer produces.

mod common;

use std::collections::{BTreeSet, VecDeque};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::*;
use intersect_agents::provider::BoxFuture;
use intersect_agents::{
    AgentError, CompletionRequest, CompletionResponse, LlmProvider, MockLlmProvider,
};
use intersect_cli::{IntoSharedProvider, ReviewRuntime, SessionRuntime};
use intersect_domain::{
    ActiveWorkspaceView, BeliefStatus, Command, DomainEvent, MasteryLevel, SemanticSurface,
    SessionStage, TrackPhase,
};
use intersect_engine::MAX_VALIDATION_RETRIES;
use intersect_memory::{VaultStore, belief_id_for};
use tempfile::TempDir;

#[derive(Clone)]
enum Behavior {
    Default,
    Garbage,
    /// Replies with each scripted string in turn, then falls back to the mock.
    Script(Arc<Mutex<VecDeque<String>>>),
    /// Never answers.
    Hang,
}

/// A mock that records tutor prompts, can fail one chosen tutor call, and can misbehave in the
/// extractor and author roles.
struct Probe {
    inner: MockLlmProvider,
    requests: Mutex<Vec<CompletionRequest>>,
    tutor_calls: AtomicUsize,
    fail_tutor_at: Mutex<Option<usize>>,
    /// Signatures of tutor calls that were answered, in order.
    answered: Mutex<Vec<String>>,
    /// `(call index, signature)` of the call that was failed on purpose.
    failed: Mutex<Option<(usize, String)>>,
    author: Mutex<Behavior>,
    author_calls: AtomicUsize,
    extractor: Mutex<Behavior>,
}

impl Probe {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: MockLlmProvider::new(),
            requests: Mutex::new(Vec::new()),
            tutor_calls: AtomicUsize::new(0),
            fail_tutor_at: Mutex::new(None),
            answered: Mutex::new(Vec::new()),
            failed: Mutex::new(None),
            author: Mutex::new(Behavior::Default),
            author_calls: AtomicUsize::new(0),
            extractor: Mutex::new(Behavior::Default),
        })
    }

    fn with_extractor(self: Arc<Self>, behavior: Behavior) -> Arc<Self> {
        *self.extractor.lock().unwrap() = behavior;
        self
    }

    fn with_author(self: Arc<Self>, behavior: Behavior) -> Arc<Self> {
        *self.author.lock().unwrap() = behavior;
        self
    }

    fn tutor_prompts(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.dynamic_prompt.contains("ROLE=tutor"))
            .map(|r| r.dynamic_prompt.clone())
            .collect()
    }
}

/// The lines of a tutor prompt that say what the turn is about.
fn signature(prompt: &str) -> String {
    prompt
        .lines()
        .filter(|l| {
            [
                "PHASE=",
                "STAGE=",
                "MODE=",
                "SUBSKILL=",
                "SYNTHESIS_TARGETS=",
                "HAS_SUBMISSION=",
            ]
            .iter()
            .any(|p| l.starts_with(p))
                || l.starts_with("FLAW_KEY=")
        })
        .map(|l| {
            if l.starts_with("FLAW_KEY=") {
                "FLAW_KEY=<key>"
            } else {
                l
            }
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

fn reply<'a>(content: String) -> BoxFuture<'a, Result<CompletionResponse, AgentError>> {
    Box::pin(async move { Ok(CompletionResponse { content }) })
}

fn behave<'a>(
    behavior: &Behavior,
    inner: &'a MockLlmProvider,
    req: &'a CompletionRequest,
) -> BoxFuture<'a, Result<CompletionResponse, AgentError>> {
    match behavior {
        Behavior::Default => inner.complete(req),
        Behavior::Garbage => reply("sorry, no JSON today".into()),
        Behavior::Hang => Box::pin(std::future::pending()),
        Behavior::Script(queue) => match queue.lock().unwrap().pop_front() {
            Some(next) => reply(next),
            None => inner.complete(req),
        },
    }
}

impl LlmProvider for Probe {
    fn complete<'a>(
        &'a self,
        req: &'a CompletionRequest,
    ) -> BoxFuture<'a, Result<CompletionResponse, AgentError>> {
        self.requests.lock().unwrap().push(req.clone());
        let prompt = &req.dynamic_prompt;
        if prompt.contains("ROLE=tutor") {
            let idx = self.tutor_calls.fetch_add(1, Ordering::SeqCst);
            let sig = signature(prompt);
            if *self.fail_tutor_at.lock().unwrap() == Some(idx) {
                *self.failed.lock().unwrap() = Some((idx, sig));
                return Box::pin(async {
                    Err(AgentError::ProviderHttp {
                        status: 503,
                        body: "injected outage".into(),
                    })
                });
            }
            self.answered.lock().unwrap().push(sig);
            return self.inner.complete(req);
        }
        if prompt.starts_with("ROLE=author") {
            self.author_calls.fetch_add(1, Ordering::SeqCst);
            let behavior = self.author.lock().unwrap().clone();
            return behave(&behavior, &self.inner, req);
        }
        if prompt.starts_with("ROLE=extractor") {
            let behavior = self.extractor.lock().unwrap().clone();
            return behave(&behavior, &self.inner, req);
        }
        self.inner.complete(req)
    }
}

fn provider(probe: &Arc<Probe>) -> Arc<dyn LlmProvider> {
    Arc::clone(probe) as Arc<dyn LlmProvider>
}

async fn start(tmp: &TempDir, probe: &Arc<Probe>) -> SessionRuntime {
    let vault = VaultStore::open(tmp.path()).unwrap();
    SessionRuntime::start_track(
        vault,
        provider(probe),
        "Raft Consensus".into(),
        Some(MasteryLevel::INDEPENDENT),
        false,
    )
    .await
    .unwrap()
}

/// The structure of a view, ignoring question text.
fn view_sig(view: &ActiveWorkspaceView) -> String {
    format!(
        "{:?}/{:?}/{}/{:?}/{}",
        view.header.phase,
        view.header.stage,
        view.header
            .visible_focus
            .as_ref()
            .map_or("-", |f| f.as_str()),
        view.header.turn_mode,
        surface_kind(view)
    )
}

/// Answers until the next block debrief; returns the view signatures it passed through.
async fn run_block(rt: &mut SessionRuntime) -> Vec<String> {
    let mut sigs = Vec::new();
    for _ in 0..120 {
        let view = rt.active_view().clone();
        sigs.push(view_sig(&view));
        if is_block_debrief(&view) || view.header.phase == TrackPhase::Completed {
            return sigs;
        }
        rt.dispatch(next_command(&view)).await.unwrap();
    }
    panic!("no debrief within 120 steps");
}

// ---- belief worker ---------------------------------------------------------------------------

#[tokio::test]
async fn flush_beliefs_waits_for_the_worker_and_beliefs_reload() {
    let tmp = TempDir::new().unwrap();
    let probe = Probe::new();
    let mut rt = start(&tmp, &probe).await;
    rt.dispatch(good_answer()).await.unwrap();
    rt.flush_beliefs().await;

    let beliefs = rt.vault().load_beliefs().unwrap();
    assert_eq!(beliefs.len(), 1, "one assessed turn, one mock belief");
    let sub = beliefs[0].subskills[0].clone();
    assert_eq!(beliefs[0].id, belief_id_for(&sub, &beliefs[0].proposition));
    assert_eq!(beliefs[0].status, BeliefStatus::VerifiedMentalModel);

    // Re-answering the same skill converges on the same file.
    rt.dispatch(good_answer()).await.unwrap();
    rt.flush_beliefs().await;
    let files = std::fs::read_dir(rt.vault().beliefs_dir()).unwrap().count();
    assert_eq!(
        files, 2,
        "a second skill adds a file; the same proposition does not"
    );
}

#[tokio::test]
async fn shutdown_drains_queued_extractions() {
    let tmp = TempDir::new().unwrap();
    let probe = Probe::new();
    let mut rt = start(&tmp, &probe).await;
    rt.dispatch(good_answer()).await.unwrap();
    assert!(
        rt.shutdown().await,
        "a healthy queue drains inside the timeout"
    );
    assert_eq!(rt.vault().load_beliefs().unwrap().len(), 1);
}

#[tokio::test]
async fn shutdown_gives_up_on_a_hung_extractor_after_the_timeout() {
    let tmp = TempDir::new().unwrap();
    let probe = Probe::new().with_extractor(Behavior::Hang);
    let mut rt = start(&tmp, &probe).await;
    rt.dispatch(good_answer()).await.unwrap();
    let started = Instant::now();
    assert!(!rt.shutdown_with_timeout(Duration::from_millis(300)).await);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(rt.vault().load_beliefs().unwrap().is_empty());
}

#[tokio::test]
async fn extractor_failures_are_logged_and_never_fatal() {
    let tmp = TempDir::new().unwrap();
    let probe = Probe::new().with_extractor(Behavior::Garbage);
    let mut rt = start(&tmp, &probe).await;
    for _ in 0..3 {
        rt.dispatch(good_answer()).await.unwrap();
    }
    rt.flush_beliefs().await;
    assert!(rt.vault().load_beliefs().unwrap().is_empty());
    assert_eq!(rt.state().diagnostic_completed_turns, 3);
}

#[tokio::test]
async fn extractor_resolves_close_an_earlier_misconception() {
    let tmp = TempDir::new().unwrap();
    let proposition = "Believes terms can repeat";
    let script = Arc::new(Mutex::new(VecDeque::new()));
    let probe = Probe::new().with_extractor(Behavior::Script(Arc::clone(&script)));
    let mut rt = start(&tmp, &probe).await;

    script.lock().unwrap().push_back(
        serde_json::json!({
            "beliefs": [{"proposition": proposition, "reasoning_pattern": "guess", "status": "active_misconception"}],
            "resolves": []
        })
        .to_string(),
    );
    rt.dispatch(good_answer()).await.unwrap();
    rt.flush_beliefs().await;
    let created = rt.vault().load_beliefs().unwrap();
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].status, BeliefStatus::ActiveMisconception);
    let id = created[0].id.clone();

    // A review of the same skill shows the extractor the open misconception, and the scripted
    // reply resolves it. Make the skill due so the review picks it up.
    let sub = created[0].subskills[0].clone();
    script
        .lock()
        .unwrap()
        .push_back(serde_json::json!({ "beliefs": [], "resolves": [id.as_str()] }).to_string());
    let vault = VaultStore::open_without_reconcile(tmp.path()).unwrap();
    let mut due = vault.load_subskill(&sub).unwrap();
    due.fsrs.stability = 3.0;
    due.fsrs.last_reviewed = Some(chrono::Utc::now() - chrono::Duration::days(30));
    due.fsrs.due = Some(chrono::Utc::now() - chrono::Duration::days(27));
    vault.save_subskill(&due).unwrap();
    rt.shutdown().await;
    drop(rt);

    let mut review = ReviewRuntime::start(
        VaultStore::open(tmp.path()).unwrap(),
        provider(&probe),
        true,
        None,
    )
    .await
    .unwrap();
    review.dispatch(good_answer()).await.unwrap();
    review.flush_beliefs().await;
    let after = review.vault().load_beliefs().unwrap();
    let resolved = after.iter().find(|b| b.id == id).unwrap();
    assert_eq!(resolved.status, BeliefStatus::Resolved);
}

// ---- FlawSpotter authoring -------------------------------------------------------------------

fn flaw_presented(rt: &SessionRuntime) -> usize {
    rt.vault()
        .load_session_events(rt.session_id())
        .unwrap()
        .iter()
        .filter(|e| matches!(e.event, DomainEvent::FlawSpotterPresented { .. }))
        .count()
}

/// The markdown prompt a `PromptAndReasonSurface` view shows, if any.
fn prompt_text(view: &ActiveWorkspaceView) -> Option<&str> {
    match &view.surface {
        SemanticSurface::PromptAndReasonSurface {
            prompt_markdown, ..
        } => Some(prompt_markdown.as_str()),
        _ => None,
    }
}

fn is_authored_surface(view: &ActiveWorkspaceView) -> bool {
    matches!(
        view.surface,
        SemanticSurface::FlawSpotterSurface { .. }
            | SemanticSurface::SandboxExerciseSurface { .. }
            | SemanticSurface::ExcerptInterrogationSurface { .. }
    )
}

async fn study_one_block(probe: &Arc<Probe>, tmp: &TempDir) -> (SessionRuntime, Vec<String>) {
    let mut rt = start(tmp, probe).await;
    let sigs = run_block(&mut rt).await;
    (rt, sigs)
}

#[tokio::test]
async fn author_failures_retry_a_bounded_number_of_times_and_fall_back_to_a_fresh_question() {
    let tmp = TempDir::new().unwrap();
    let probe = Probe::new().with_author(Behavior::Garbage);
    let (rt, sigs) = study_one_block(&probe, &tmp).await;

    // Every time the engine asked for an artifact it got exactly 1 + MAX_VALIDATION_RETRIES tries.
    let calls = probe.author_calls.load(Ordering::SeqCst);
    assert!(
        calls >= 3 && calls.is_multiple_of(1 + MAX_VALIDATION_RETRIES as usize),
        "{calls}"
    );
    assert_eq!(flaw_presented(&rt), 0);
    assert!(sigs.iter().all(|s| !s.ends_with("flaw_spotter")));
    assert!(
        is_block_debrief(rt.active_view()),
        "the block still finishes"
    );

    // Each authored attempt committed only the "Preparing an exercise..." transition, and the
    // runtime then fell back to a fresh tutor opener instead of leaving the learner stuck.
    let events = rt.vault().load_session_events(rt.session_id()).unwrap();
    let transitions: Vec<usize> = events
        .iter()
        .enumerate()
        .filter_map(|(index, envelope)| match &envelope.event {
            DomainEvent::TutorTurnCommitted { view, .. }
                if prompt_text(view) == Some("Preparing an exercise...") =>
            {
                Some(index)
            }
            _ => None,
        })
        .collect();
    assert!(
        !transitions.is_empty(),
        "an authored attempt should commit a transition, not a throwaway tutor question"
    );
    for index in transitions {
        let fallback = events[index + 1..].iter().find_map(|envelope| {
            if let DomainEvent::TutorTurnCommitted { view, .. } = &envelope.event {
                Some(view)
            } else {
                None
            }
        });
        let view = fallback.expect("a failed authoring attempt must ask the tutor again");
        let prompt = prompt_text(view).expect("the fallback opener is a question surface");
        assert_ne!(
            prompt, "Preparing an exercise...",
            "the learner must not stay stuck on the transition"
        );
        assert!(
            !prompt.trim().is_empty(),
            "the fallback opener needs a question"
        );
    }
}

#[tokio::test]
async fn authored_turns_show_only_a_transition_before_the_card() {
    let tmp = TempDir::new().unwrap();
    let probe = Probe::new();
    let mut rt = start(&tmp, &probe).await;

    // Drive to the first authored card. `next_command` answers prompts and diagnostics.
    let mut presented = None;
    for _ in 0..40 {
        let view = rt.active_view().clone();
        if is_authored_surface(&view) {
            presented = Some(view);
            break;
        }
        rt.dispatch(next_command(&view)).await.unwrap();
    }
    assert!(
        presented.is_some(),
        "the mock block should present an authored card"
    );

    // The event immediately before the presented card is the transition carrying last_feedback.
    let events = rt.vault().load_session_events(rt.session_id()).unwrap();
    let presented_index = events
        .iter()
        .position(|envelope| {
            matches!(
                envelope.event,
                DomainEvent::FlawSpotterPresented { .. }
                    | DomainEvent::SandboxExercisePresented { .. }
                    | DomainEvent::ExcerptInterrogationPresented { .. }
            )
        })
        .expect("authored presentation event");
    match &events[presented_index - 1].event {
        DomainEvent::TutorTurnCommitted {
            view,
            awaiting_opener,
            ..
        } => {
            assert!(
                *awaiting_opener,
                "the transition commits with an opener owed, so no tutor question is shown"
            );
            assert_eq!(prompt_text(view), Some("Preparing an exercise..."));
        }
        other => panic!("expected the authored turn's commit before the card, got {other:?}"),
    }
}

#[tokio::test]
async fn structurally_invalid_artifacts_are_retried_then_a_valid_one_is_presented() {
    let tmp = TempDir::new().unwrap();
    // Span 9 is outside a 2-line artifact; the next reply is the mock's valid artifact.
    let bad = serde_json::json!({
        "numbered_artifact": "1: a\n2: b",
        "language_or_domain": "rust",
        "prompt_question": "What is wrong?",
        "flaw_spans": [{"start_line": 9, "end_line": 9}],
        "answer_explanation": "nothing"
    })
    .to_string();
    let script = Arc::new(Mutex::new(VecDeque::from([bad])));
    let probe = Probe::new().with_author(Behavior::Script(script));
    let (rt, sigs) = study_one_block(&probe, &tmp).await;
    assert!(sigs.iter().any(|s| s.ends_with("flaw_spotter")));
    assert_eq!(flaw_presented(&rt), 1);
    assert!(probe.author_calls.load(Ordering::SeqCst) >= 2);
    let author_prompts: Vec<String> = probe
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.dynamic_prompt.starts_with("ROLE=author\n"))
        .map(|r| r.dynamic_prompt.clone())
        .collect();
    assert!(
        author_prompts
            .iter()
            .any(|p| p.contains("VALIDATION_FEEDBACK=")),
        "expected retry prompt to carry VALIDATION_FEEDBACK: {author_prompts:#?}"
    );
}

#[tokio::test]
async fn resume_from_a_preparing_transition_asks_a_fresh_question() {
    let tmp = TempDir::new().unwrap();
    let probe = Probe::new();
    let mut rt = start(&tmp, &probe).await;
    let mut found = false;
    for _ in 0..40 {
        let view = rt.active_view().clone();
        if is_authored_surface(&view) {
            found = true;
            break;
        }
        rt.dispatch(next_command(&view)).await.unwrap();
    }
    assert!(found, "the block should reach an authored card");

    let sid = rt.session_id().clone();
    let events = rt.vault().load_session_events(&sid).unwrap();
    let presented = events
        .iter()
        .position(|envelope| {
            matches!(
                envelope.event,
                DomainEvent::FlawSpotterPresented { .. }
                    | DomainEvent::SandboxExercisePresented { .. }
                    | DomainEvent::ExcerptInterrogationPresented { .. }
            )
        })
        .expect("presentation event");
    let prefix = &events[..presented];
    assert!(matches!(
        &prefix.last().unwrap().event,
        DomainEvent::TutorTurnCommitted { view, .. }
            if prompt_text(view) == Some("Preparing an exercise...")
    ));

    rt.shutdown().await;
    drop(rt);

    // Simulate a crash after the transition commit but before the card was presented.
    let mut body = String::new();
    for envelope in prefix {
        body.push_str(&serde_json::to_string(envelope).unwrap());
        body.push('\n');
    }
    let vault = VaultStore::open(tmp.path()).unwrap();
    std::fs::write(vault.session_events_path(&sid), body).unwrap();

    // Recovery sees `awaiting_tutor_turn`, so it asks a fresh question instead of stalling.
    let mut resumed = SessionRuntime::resume_session(
        VaultStore::open(tmp.path()).unwrap(),
        provider(&probe),
        sid,
    )
    .await
    .unwrap();
    let view = resumed.active_view();
    assert!(
        matches!(view.surface, SemanticSurface::PromptAndReasonSurface { .. }),
        "recovery should land on a question surface, got {:?}",
        view.surface
    );
    let prompt = prompt_text(view).expect("question prompt");
    assert!(!prompt.trim().is_empty());
    assert_ne!(prompt, "Preparing an exercise...");
    assert!(!resumed.state().awaiting_tutor_turn);
    resumed.shutdown().await;
}

// ---- stage-aware tutor prompts ---------------------------------------------------------------

#[tokio::test]
async fn tutor_prompts_carry_stage_synthesis_targets_and_the_flaw_key_only_when_grading() {
    let tmp = TempDir::new().unwrap();
    let probe = Probe::new();
    let mut rt = start(&tmp, &probe).await;
    run_block(&mut rt).await;
    // Let the first block's skills decay so block 2 opens on cold recall.
    backdate_fsrs(rt.vault(), 60);
    rt.dispatch(Command::StartNextBlock).await.unwrap();
    assert_eq!(rt.active_view().header.stage, SessionStage::ColdRecall);
    run_block(&mut rt).await;

    let prompts = probe.tutor_prompts();
    assert!(prompts.iter().all(|p| p.contains("\nSTAGE=")));
    let with = |needle: &str| prompts.iter().filter(|p| p.contains(needle)).count();
    assert!(with("STAGE=cold_recall\n") >= 1);
    assert!(with("STAGE=frontier_climb\n") >= 1);
    assert!(with("STAGE=compressed_synthesis\n") >= 1);
    assert!(with("SYNTHESIS_TARGETS=") >= 1);
    // Synthesis targets only ever appear in the synthesis stage.
    for p in prompts.iter().filter(|p| p.contains("SYNTHESIS_TARGETS=")) {
        assert!(p.contains("STAGE=compressed_synthesis\n"));
    }
    // The answer key appears only on turns that grade a FlawSpotter submission.
    let keyed: Vec<_> = prompts.iter().filter(|p| p.contains("FLAW_KEY=")).collect();
    assert!(!keyed.is_empty(), "a FlawSpotter submission was graded");
    for p in &keyed {
        assert!(p.contains("HAS_SUBMISSION=true") && p.contains("spans:"));
        assert!(p.contains("FLAW_KEY=spans 3; explanation:"));
    }
    // Per-turn data stays out of the cacheable static prefix.
    for r in probe
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.dynamic_prompt.contains("ROLE=tutor"))
    {
        assert!(!r.static_system_prefix.contains("FLAW_KEY="));
        assert!(!r.static_system_prefix.contains("SYNTHESIS_TARGETS="));
        assert!(!r.static_system_prefix.contains("STAGE=cold_recall"));
    }
}

#[tokio::test]
async fn surprise_reviews_never_leak_into_the_banner_but_reach_the_tutor() {
    let tmp = TempDir::new().unwrap();
    let probe = Probe::new();
    let mut rt = start(&tmp, &probe).await;
    let mut sigs = run_block(&mut rt).await;
    for _ in 0..2 {
        backdate_fsrs(rt.vault(), 30);
        rt.dispatch(Command::StartNextBlock).await.unwrap();
        sigs.extend(run_block(&mut rt).await);
    }
    assert!(sigs.iter().all(|s| !s.contains("SurpriseReview")));
    let prompts = probe.tutor_prompts();
    let surprise: Vec<_> = prompts
        .iter()
        .filter(|p| p.contains("MODE=surprise_review"))
        .collect();
    assert!(
        !surprise.is_empty(),
        "three blocks should schedule a surprise review"
    );
    for p in surprise {
        assert!(p.contains("STAGE_RULE: Ask naturally about SUBSKILL"));
    }
    rt.flush_beliefs().await;
    // After a passing surprise review restores the paused banner view, belief extraction
    // for the resumed skill must receive the resumed question, not the discarded surprise one.
    {
        let requests = probe.requests.lock().unwrap();
        let first_surprise = requests
            .iter()
            .position(|r| r.dynamic_prompt.contains("MODE=surprise_review"))
            .expect("surprise review request must exist");
        let post_surprise_extractors: Vec<&str> = requests[first_surprise..]
            .iter()
            .filter(|r| {
                r.dynamic_prompt.starts_with("ROLE=extractor\n")
                    && !r.dynamic_prompt.contains("QUESTION=Diagnostic probe")
            })
            .map(|r| r.dynamic_prompt.as_str())
            .collect();
        assert!(!post_surprise_extractors.is_empty());
        for p in post_surprise_extractors {
            let sub = p.lines().find_map(|l| l.strip_prefix("SUBSKILL=")).unwrap();
            let q = p.lines().find_map(|l| l.strip_prefix("QUESTION=")).unwrap();
            assert!(
                q.contains(sub) || q.contains("What is wrong") || q.contains("flaw"),
                "extractor question did not match subskill `{sub}`: {q}"
            );
        }
    }
    rt.shutdown().await;
}

// ---- resume recovery -------------------------------------------------------------------------

/// Per-step view signatures plus the tutor call signatures of one full run to completion,
/// optionally with one tutor call failed (a crash mid-turn) and the session resumed from its log.
struct Flow {
    views: Vec<String>,
    answered: Vec<String>,
    failed: Option<(usize, String)>,
}

async fn run_flow(fail_at: Option<usize>) -> Flow {
    let tmp = TempDir::new().unwrap();
    let probe = Probe::new();
    *probe.fail_tutor_at.lock().unwrap() = fail_at;
    let vault = || VaultStore::open(tmp.path()).unwrap();

    let mut rt = match SessionRuntime::start_track(
        vault(),
        provider(&probe),
        "Raft Consensus".into(),
        Some(MasteryLevel::INDEPENDENT),
        false,
    )
    .await
    {
        Ok(rt) => rt,
        Err(_) => {
            let sid = SessionRuntime::find_latest_session(&vault(), None).unwrap();
            SessionRuntime::resume_session(vault(), provider(&probe), sid)
                .await
                .unwrap()
        }
    };

    let mut views = Vec::new();
    for _ in 0..200 {
        let view = rt.active_view().clone();
        views.push(view_sig(&view));
        if view.header.phase == TrackPhase::Completed {
            let failed = probe.failed.lock().unwrap().clone();
            return Flow {
                views,
                answered: probe.answered.lock().unwrap().clone(),
                failed,
            };
        }
        let cmd = next_command(&view);
        if matches!(cmd, Command::StartNextBlock) {
            // Let reviewed skills decay between blocks so later blocks open on cold recall.
            backdate_fsrs(rt.vault(), 30);
        }
        if rt.dispatch(cmd).await.is_err() {
            // The injected outage: drop the runtime like a crash and resume from the log.
            let sid = rt.session_id().clone();
            drop(rt);
            rt = SessionRuntime::resume_session(vault(), provider(&probe), sid)
                .await
                .expect("resume must finish the owed turn");
            assert!(!rt.state().awaiting_tutor_turn && rt.state().pending_submission.is_none());
        }
    }
    panic!("flow did not complete");
}

#[tokio::test]
async fn resume_recovers_the_exact_tutor_turn_owed_at_every_kind_of_stage() {
    let reference = run_flow(None).await;
    assert!(reference.failed.is_none());
    assert!(reference.views.iter().any(|v| v.contains("ColdRecall")));
    assert!(
        reference
            .views
            .iter()
            .any(|v| v.contains("CompressedSynthesis"))
    );

    // One representative call per distinct kind of turn (stage, mode, synthesis, flaw key).
    let mut seen = BTreeSet::new();
    let mut picks = Vec::new();
    for (i, sig) in reference.answered.iter().enumerate() {
        let kind = sig
            .split(" | ")
            .filter(|l| {
                [
                    "STAGE=",
                    "MODE=",
                    "SYNTHESIS_TARGETS=",
                    "FLAW_KEY=",
                    "PHASE=",
                ]
                .iter()
                .any(|p| l.starts_with(p))
            })
            .map(|l| {
                if l.starts_with("SYNTHESIS_TARGETS=") {
                    "SYNTHESIS"
                } else {
                    l
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        if seen.insert(kind) {
            picks.push(i);
        }
    }
    let kinds: Vec<_> = picks
        .iter()
        .map(|&i| reference.answered[i].clone())
        .collect();
    let has = |needle: &str| kinds.iter().any(|k| k.contains(needle));
    assert!(
        has("STAGE=cold_recall") && has("STAGE=compressed_synthesis") && has("FLAW_KEY="),
        "{kinds:#?}"
    );
    assert!(has("MODE=surprise_review"), "{kinds:#?}");

    for n in picks {
        let run = run_flow(Some(n)).await;
        let (failed_at, failed_sig) = run.failed.clone().expect("the injected failure fired");
        assert_eq!(failed_at, n);
        // The resumed run asks the same questions in the same order, so it looks identical.
        assert_eq!(
            run.answered, reference.answered,
            "tutor calls diverged after failing call {n}"
        );
        assert_eq!(
            failed_sig, reference.answered[n],
            "the owed turn changed after a crash at {n}"
        );
        assert_eq!(
            run.views, reference.views,
            "views diverged after failing call {n}"
        );
    }
}

// ---- review runtime --------------------------------------------------------------------------

#[tokio::test]
async fn review_runtime_runs_the_due_queue_and_extracts_beliefs() {
    let tmp = TempDir::new().unwrap();
    let probe = Probe::new();
    let mut rt = start(&tmp, &probe).await;
    run_block(&mut rt).await;
    rt.shutdown().await;
    drop(rt);
    let vault = VaultStore::open(tmp.path()).unwrap();
    backdate_fsrs(&vault, 45);
    let beliefs_before = vault.load_beliefs().unwrap().len();

    let mut review = ReviewRuntime::start(vault, provider(&probe), true, None)
        .await
        .unwrap();
    assert!(review.session_id().as_str().starts_with("rev-"));
    let mut steps = 0;
    while !review.is_complete() {
        review.dispatch(good_answer()).await.unwrap();
        steps += 1;
        assert!(steps < 30);
    }
    review.flush_beliefs().await;
    assert!(review.state().results.iter().all(|r| r.passed));
    assert!(!review.state().results.is_empty());
    assert!(review.vault().load_beliefs().unwrap().len() >= beliefs_before);

    // Tutor prompts in a review use the cold-recall rules and never name a stage the learner sees.
    let review_prompts: Vec<_> = probe
        .tutor_prompts()
        .into_iter()
        .filter(|p| p.contains("PHASE=review"))
        .collect();
    assert!(!review_prompts.is_empty());
    assert!(
        review_prompts
            .iter()
            .all(|p| p.contains("STAGE=cold_recall\n"))
    );
    review.shutdown().await;
}

#[test]
fn box_and_arc_providers_both_convert() {
    fn takes(p: impl IntoSharedProvider) -> Arc<dyn LlmProvider> {
        p.into_shared()
    }
    let _ = takes(Box::new(MockLlmProvider::new()));
    let boxed: Box<dyn LlmProvider> = Box::new(MockLlmProvider::new());
    let _ = takes(boxed);
    let _ = takes(Arc::new(MockLlmProvider::new()));
    let shared: Arc<dyn LlmProvider> = Arc::new(MockLlmProvider::new());
    let _ = takes(shared);
}
