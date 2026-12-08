use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use intersect_agents::provider::BoxFuture;
use intersect_agents::{
    AgentError, CompletionRequest, CompletionResponse, LlmProvider, MockLlmProvider,
};
use intersect_cli::{RuntimeError, SessionRuntime};
use intersect_domain::{Command, ConfidencePct, MasteryLevel, TrackPhase, UserSubmission};
use intersect_engine::EngineError;
use intersect_memory::VaultStore;
use tempfile::TempDir;

const HEALTHY: u8 = 0;
const PROSE: u8 = 1;
const OUTAGE: u8 = 2;

/// Delegates to the mock provider, except that tutor calls fail while `mode` is not HEALTHY.
struct SwitchableTutor {
    inner: MockLlmProvider,
    mode: Arc<AtomicU8>,
}

impl LlmProvider for SwitchableTutor {
    fn complete<'a>(
        &'a self,
        req: &'a CompletionRequest,
    ) -> BoxFuture<'a, Result<CompletionResponse, AgentError>> {
        if req.dynamic_prompt.contains("ROLE=tutor") {
            match self.mode.load(Ordering::SeqCst) {
                PROSE => {
                    return Box::pin(async {
                        Ok(CompletionResponse {
                            content: "I'm sorry, I can only reply in prose.".into(),
                        })
                    });
                }
                OUTAGE => {
                    return Box::pin(async {
                        Err(AgentError::ProviderHttp {
                            status: 503,
                            body: "overloaded".into(),
                        })
                    });
                }
                _ => {}
            }
        }
        self.inner.complete(req)
    }
}

fn submit_answer() -> Command {
    Command::SubmitAnswer {
        submission: UserSubmission::PromptAndReason {
            reasoning_scratchpad: "quorum invariant and term monotonicity".into(),
            final_answer: "consistent quorum commit rule".into(),
            confidence_pct: ConfidencePct::new(85).unwrap(),
        },
    }
}

async fn started(mode: &Arc<AtomicU8>) -> (SessionRuntime, TempDir) {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let provider = SwitchableTutor {
        inner: MockLlmProvider::new(),
        mode: Arc::clone(mode),
    };
    let rt = SessionRuntime::start_track(
        vault,
        Box::new(provider),
        "Raft Consensus".into(),
        Some(MasteryLevel::INDEPENDENT),
        false,
    )
    .await
    .unwrap();
    assert_eq!(rt.state().phase, TrackPhase::Diagnostic);
    (rt, tmp)
}

#[tokio::test]
async fn retry_pending_recovers_after_tutor_retries_exhausted() {
    let mode = Arc::new(AtomicU8::new(HEALTHY));
    let (mut rt, _tmp) = started(&mode).await;

    mode.store(PROSE, Ordering::SeqCst);
    let err = rt.dispatch(submit_answer()).await.unwrap_err();
    assert!(
        matches!(
            err,
            RuntimeError::Engine(EngineError::ValidationRetriesExhausted { .. })
        ),
        "unexpected error: {err:?}"
    );
    assert!(rt.state().pending_submission.is_some());

    // The learner is blocked until the owed tutor turn is produced.
    let blocked = rt.dispatch(submit_answer()).await.unwrap_err();
    assert!(
        matches!(
            blocked,
            RuntimeError::Engine(EngineError::TutorTurnPending { .. })
        ),
        "unexpected error: {blocked:?}"
    );

    mode.store(HEALTHY, Ordering::SeqCst);
    rt.retry_pending().await.unwrap();
    assert!(rt.state().pending_submission.is_none());
    assert!(!rt.state().awaiting_tutor_turn);
    assert_eq!(rt.state().diagnostic_completed_turns, 1);

    rt.dispatch(submit_answer()).await.unwrap();
    assert_eq!(rt.state().diagnostic_completed_turns, 2);
}

#[tokio::test]
async fn retry_pending_recovers_after_provider_outage() {
    let mode = Arc::new(AtomicU8::new(HEALTHY));
    let (mut rt, _tmp) = started(&mode).await;

    mode.store(OUTAGE, Ordering::SeqCst);
    let err = rt.dispatch(submit_answer()).await.unwrap_err();
    assert!(
        matches!(err, RuntimeError::Agent(_)),
        "unexpected error: {err:?}"
    );

    // Still failing: retry reports the error and leaves the owed turn in place.
    assert!(rt.retry_pending().await.is_err());
    assert!(rt.state().pending_submission.is_some());

    mode.store(HEALTHY, Ordering::SeqCst);
    rt.retry_pending().await.unwrap();
    assert!(rt.state().pending_submission.is_none());
    rt.dispatch(submit_answer()).await.unwrap();
    assert_eq!(rt.state().diagnostic_completed_turns, 2);
}

#[tokio::test]
async fn retry_pending_is_a_noop_when_nothing_is_owed() {
    let mode = Arc::new(AtomicU8::new(HEALTHY));
    let (mut rt, _tmp) = started(&mode).await;
    let sid = rt.session_id().clone();
    let events_before = rt.vault().load_session_events(&sid).unwrap().len();
    let turns_before = rt.state().diagnostic_completed_turns;

    // A failing provider proves no call is made.
    mode.store(OUTAGE, Ordering::SeqCst);
    rt.retry_pending().await.unwrap();

    assert_eq!(rt.state().diagnostic_completed_turns, turns_before);
    assert_eq!(
        rt.vault().load_session_events(&sid).unwrap().len(),
        events_before
    );
}
