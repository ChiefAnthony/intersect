//! A session runs each job on that job's own model and effort: the strong tutor, the course
//! planner, the exercise writer and the note-taker are four different requests to the provider.

use std::sync::{Arc, Mutex};

use intersect_agents::{CompletionRequest, MockLlmProvider};
use intersect_daemon::SessionRuntime;
use intersect_domain::{
    Command, ConfidencePct, MasteryLevel, SemanticSurface, TrackPhase, UserSubmission,
};
use intersect_memory::{RoleEfforts, RoleModels, VaultConfig, VaultStore};
use tempfile::TempDir;

type Recorded = Arc<Mutex<Vec<CompletionRequest>>>;

fn role_of(request: &CompletionRequest) -> String {
    request
        .dynamic_prompt
        .lines()
        .next()
        .and_then(|line| line.trim().strip_prefix("ROLE="))
        .unwrap_or("")
        .to_owned()
}

/// Every (model, effort) pair the provider saw for one prompt role.
fn seen(recorded: &Recorded, role: &str) -> Vec<(String, Option<String>)> {
    recorded
        .lock()
        .unwrap()
        .iter()
        .filter(|request| role_of(request) == role)
        .map(|request| (request.model.clone(), request.effort.clone()))
        .collect()
}

fn assert_all(recorded: &Recorded, role: &str, model: &str, effort: &str) {
    let pairs = seen(recorded, role);
    assert!(!pairs.is_empty(), "no `{role}` request was made");
    for (got_model, got_effort) in pairs {
        assert_eq!(got_model, model, "{role} model");
        assert_eq!(got_effort.as_deref(), Some(effort), "{role} effort");
    }
}

async fn submit(rt: &mut SessionRuntime, submission: UserSubmission) {
    rt.dispatch(Command::SubmitAnswer { submission })
        .await
        .unwrap();
}

fn answer(confidence: u8) -> UserSubmission {
    let (scratchpad, answer) = if confidence < 50 {
        ("not sure", "idk")
    } else {
        (
            "quorum requires strict majority",
            "any two majorities overlap in at least one voter",
        )
    };
    UserSubmission::PromptAndReason {
        reasoning_scratchpad: scratchpad.into(),
        final_answer: answer.into(),
        confidence_pct: ConfidencePct::new(confidence).unwrap(),
    }
}

#[tokio::test]
async fn each_job_is_sent_to_the_provider_with_its_own_model_and_effort() {
    let dir = TempDir::new().unwrap();
    let vault = VaultStore::open(dir.path()).unwrap();
    let config = VaultConfig {
        models: RoleModels {
            tutor: "tutor-strong".into(),
            architect: "planner-strong".into(),
            author: "writer-mid".into(),
            extractor: "notes-cheap".into(),
            ingestion: "unused".into(),
        },
        efforts: RoleEfforts {
            tutor: "high".into(),
            architect: "xhigh".into(),
            author: "medium".into(),
            extractor: "low".into(),
        },
        ..VaultConfig::default()
    };
    vault.save_config(&config).unwrap();

    let recorded: Recorded = Arc::new(Mutex::new(Vec::new()));
    let provider = Arc::new(MockLlmProvider::with_recorder(Arc::clone(&recorded)));
    let mut rt = SessionRuntime::start_track(
        vault,
        provider,
        "SQL Quorums".into(),
        Some(MasteryLevel::INDEPENDENT),
        false,
    )
    .await
    .unwrap();

    while rt.state().phase == TrackPhase::Diagnostic {
        submit(&mut rt, answer(20)).await;
    }
    rt.dispatch(Command::ConfirmPlacement {
        override_focus: None,
    })
    .await
    .unwrap();
    // Climb until an exercise has been authored (a flaw spotter or a SQL exercise).
    for _ in 0..12 {
        match rt.active_view().surface.clone() {
            SemanticSurface::SandboxExerciseSurface { .. } => break,
            SemanticSurface::FlawSpotterSurface { .. } => {
                submit(
                    &mut rt,
                    UserSubmission::FlawSpotter {
                        selected_spans: vec![intersect_domain::CodeSpan {
                            start_line: 3,
                            end_line: 3,
                        }],
                        explanation: "off by one".into(),
                        confidence_pct: ConfidencePct::new(85).unwrap(),
                    },
                )
                .await;
            }
            SemanticSurface::PromptAndReasonSurface { .. } => {
                submit(&mut rt, answer(85)).await;
            }
            _ => break,
        }
    }
    rt.flush_beliefs().await;

    assert_all(&recorded, "tutor", "tutor-strong", "high");
    assert_all(&recorded, "architect", "planner-strong", "xhigh");
    assert_all(&recorded, "extractor", "notes-cheap", "low");
    let authored = ["author", "sandbox_author"]
        .iter()
        .flat_map(|role| seen(&recorded, role))
        .collect::<Vec<_>>();
    assert!(
        !authored.is_empty(),
        "no exercise was authored; roles: {:?} surface {:?}",
        recorded
            .lock()
            .unwrap()
            .iter()
            .map(|r| (role_of(r), r.model.clone()))
            .collect::<Vec<_>>(),
        rt.active_view().surface
    );
    for (model, effort) in authored {
        assert_eq!(model, "writer-mid");
        assert_eq!(effort.as_deref(), Some("medium"));
    }
}

#[tokio::test]
async fn a_config_without_efforts_sends_no_effort_on_any_request() {
    let dir = TempDir::new().unwrap();
    let vault = VaultStore::open(dir.path()).unwrap();
    let recorded: Recorded = Arc::new(Mutex::new(Vec::new()));
    let provider = Arc::new(MockLlmProvider::with_recorder(Arc::clone(&recorded)));
    let mut rt = SessionRuntime::start_track(
        vault,
        provider,
        "Raft Consensus".into(),
        Some(MasteryLevel::INDEPENDENT),
        false,
    )
    .await
    .unwrap();
    submit(&mut rt, answer(80)).await;
    rt.flush_beliefs().await;
    let requests = recorded.lock().unwrap().clone();
    assert!(requests.len() >= 3, "{}", requests.len());
    assert!(requests.iter().all(|request| request.effort.is_none()));
}
