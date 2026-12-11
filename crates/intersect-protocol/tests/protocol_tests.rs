//! Golden NDJSON fixtures and wire-shape invariants for the frozen protocol.
//!
//! Set `UPDATE_FIXTURES=1` to rewrite the fixtures from these constructors, then run the
//! suite again without the variable to verify the committed files.

use std::fmt::Debug;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{TimeZone, Utc};
use intersect_domain::{
    ActiveWorkspaceView, BeliefId, BeliefRecord, BeliefStatus, CaptureId, CaptureItem,
    CaptureStatus, Command, ConfidencePct, DifficultyBias, MasteryLevel, SandboxExerciseArtifact,
    SandboxLanguage, SemanticSurface, SessionId, SessionStage, SourceId, SourceKind, SourceRef,
    SubskillId, TestSpec, TopicId, TrackPhase, TurnMode, UserSubmission, WorkspaceHeader,
};
use intersect_protocol::methods;
use intersect_protocol::{
    AttachSessionParams, CreateCaptureParams, CreateCaptureResult, DetachSessionParams,
    DetachSessionResult, DispatchCommandEnvelope, DispatchCommandParams, DispatchCommandResult,
    FrontierSubskillSummary, GetKnowledgeFrontierParams, GetKnowledgeFrontierResult, HelloParams,
    HelloResult, IngestSourceParams, IngestSourceResult, InspectWorkspaceParams,
    InspectWorkspaceResult, JsonRpcError, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse,
    ListCapturesResult, ListParams, ListSessionsResult, ListSourcesResult, ListTopicsResult,
    LogMisconceptionParams, LogMisconceptionResult, OpenSurfaceParams, OpenSurfaceResult,
    PROTOCOL_VERSION, ResumeSessionParams, RpcError, SessionAccepted, SessionKind,
    SessionStatusParams, SessionSummary, SourceSummary, StartReviewParams, StartTrackParams,
    TopicFrontierSummary, TopicSummary, ViewUpdatedNotification, ViewUpdatedParams, methods as m,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn check<T>(name: &str, value: &T)
where
    T: Serialize + DeserializeOwned + PartialEq + Debug,
{
    let path = fixture_dir().join(name);
    let rendered = serde_json::to_string(value).unwrap();
    if std::env::var_os("UPDATE_FIXTURES").is_some() {
        fs::write(&path, format!("{rendered}\n")).unwrap();
        return;
    }
    let fixture =
        fs::read_to_string(&path).unwrap_or_else(|e| panic!("missing fixture {name}: {e}"));
    assert_eq!(
        fixture.trim_end(),
        rendered,
        "golden fixture {name} is stale; run UPDATE_FIXTURES=1"
    );
    let parsed: T = serde_json::from_str(fixture.trim_end()).unwrap();
    assert_eq!(&parsed, value, "fixture {name} did not round-trip");
}

fn topic() -> TopicId {
    TopicId::new("raft-consensus").unwrap()
}

fn sub() -> SubskillId {
    SubskillId::new("raft-consensus-mechanics").unwrap()
}

fn session() -> SessionId {
    SessionId::new("sess-00000001").unwrap()
}

fn review_session() -> SessionId {
    SessionId::new("rev-00000002").unwrap()
}

fn capture() -> CaptureId {
    CaptureId::new("cap-00000001").unwrap()
}

fn at() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 8, 12, 0, 0).unwrap()
}

fn source_id() -> SourceId {
    SourceId::new("src-raft").unwrap()
}

fn source_summary() -> SourceSummary {
    SourceSummary {
        source_id: source_id(),
        title: "Raft paper notes".into(),
        kind: SourceKind::Markdown,
        origin_path: "/notes/raft.md".into(),
        chunk_count: 12,
        ingested_at: at(),
        topics: vec![topic()],
    }
}

fn view() -> ActiveWorkspaceView {
    ActiveWorkspaceView {
        header: WorkspaceHeader {
            topic_id: Some(topic()),
            phase: TrackPhase::DeepStudySession,
            stage: SessionStage::FrontierClimb,
            visible_focus: Some(sub()),
            turn_mode: TurnMode::Normal,
            difficulty: DifficultyBias::Standard,
            paused: false,
        },
        surface: SemanticSurface::PromptAndReasonSurface {
            prompt_markdown: "Why does a leader need a majority before committing?".into(),
            scaffold_card: None,
            explanation_card: None,
            timer_seconds: None,
            hint_locked: false,
        },
        last_feedback: None,
    }
}

fn submit_answer() -> Command {
    Command::SubmitAnswer {
        submission: UserSubmission::PromptAndReason {
            reasoning_scratchpad: "quorum intersection".into(),
            final_answer: "a majority agrees".into(),
            confidence_pct: ConfidencePct::new(80).unwrap(),
        },
    }
}

fn errors() -> Vec<RpcError> {
    vec![
        RpcError::Busy,
        RpcError::StaleView { current_seq: 41 },
        RpcError::NotAttached,
        RpcError::SessionHeld {
            socket_path: "/run/user/501/intersect/0123456789ab.sock".into(),
        },
        RpcError::ProtocolMismatch {
            client_version: 0,
            server_version: PROTOCOL_VERSION,
        },
        RpcError::NothingDue,
        RpcError::NotFound {
            what: "session sess-00000009".into(),
        },
        RpcError::InvalidParams {
            message: "missing field `command`".into(),
        },
        RpcError::Engine {
            message: "session is paused".into(),
        },
        RpcError::Internal {
            message: "index connection closed".into(),
        },
    ]
}

#[test]
fn golden_fixtures_round_trip() {
    check(
        "hello.request.ndjson",
        &JsonRpcRequest::new(
            1,
            m::HELLO,
            HelloParams {
                protocol_version: PROTOCOL_VERSION,
                client_name: "rune-desktop".into(),
            },
        ),
    );
    check(
        "hello.response.ndjson",
        &JsonRpcResponse::success(
            1,
            HelloResult {
                protocol_version: PROTOCOL_VERSION,
                daemon_version: "0.1.0".into(),
                vault: "/Users/learner/.intersect/vault".into(),
            },
        ),
    );

    let bare = JsonRpcRequest::new(
        2,
        m::DISPATCH_COMMAND,
        DispatchCommandParams::Bare(submit_answer()),
    );
    let envelope = JsonRpcRequest::new(
        3,
        m::DISPATCH_COMMAND,
        DispatchCommandParams::Envelope(DispatchCommandEnvelope {
            command: submit_answer(),
            expected_seq: Some(41),
        }),
    );
    check("dispatch_command.bare.request.ndjson", &bare);
    check("dispatch_command.expected_seq.request.ndjson", &envelope);
    check(
        "dispatch_command.response.ndjson",
        &JsonRpcResponse::success(
            2,
            DispatchCommandResult {
                accepted: true,
                view_seq: 42,
            },
        ),
    );

    check(
        "list_topics.request.ndjson",
        &JsonRpcRequest::new(4, m::LIST_TOPICS, ListParams {}),
    );
    check(
        "list_topics.response.ndjson",
        &JsonRpcResponse::success(
            4,
            ListTopicsResult {
                topics: vec![TopicSummary {
                    topic_id: topic(),
                    title: "Raft Consensus".into(),
                    target_level: MasteryLevel::INDEPENDENT,
                    subskill_count: 4,
                    parent_topic: None,
                    sources: Vec::new(),
                    is_book_container: false,
                }],
            },
        ),
    );

    check(
        "list_sessions.request.ndjson",
        &JsonRpcRequest::new(5, m::LIST_SESSIONS, ListParams {}),
    );
    check(
        "list_sessions.response.ndjson",
        &JsonRpcResponse::success(
            5,
            ListSessionsResult {
                sessions: vec![SessionSummary {
                    session_id: session(),
                    kind: SessionKind::Study,
                    topic: Some(topic()),
                    phase: TrackPhase::DeepStudySession,
                    stage: SessionStage::FrontierClimb,
                    paused: false,
                    last_activity_at: at(),
                    visible_focus: Some(sub()),
                    attached_clients: 1,
                }],
            },
        ),
    );

    check(
        "list_captures.request.ndjson",
        &JsonRpcRequest::new(6, m::LIST_CAPTURES, ListParams {}),
    );
    check(
        "list_captures.response.ndjson",
        &JsonRpcResponse::success(
            6,
            ListCapturesResult {
                captures: vec![CaptureItem {
                    id: capture(),
                    concept: "log compaction".into(),
                    source: Some(SourceRef {
                        path: "notes/raft.md".into(),
                        line: Some(12),
                    }),
                    captured_at: at(),
                    status: CaptureStatus::Pending,
                }],
            },
        ),
    );

    check(
        "start_track.request.ndjson",
        &JsonRpcRequest::new(
            7,
            m::START_TRACK,
            StartTrackParams {
                topic: Some("Raft Consensus".into()),
                capture_id: Some(capture()),
                target_level: Some(MasteryLevel::INDEPENDENT),
                ambiguous: false,
                source_ids: Vec::new(),
                topic_id: None,
                source_scopes: Vec::new(),
                parent_topic: None,
            },
        ),
    );
    let accepted = SessionAccepted {
        session_id: session(),
        view_seq: 12,
    };
    check(
        "start_track.response.ndjson",
        &JsonRpcResponse::success(7, accepted.clone()),
    );

    check(
        "resume_session.request.ndjson",
        &JsonRpcRequest::new(
            8,
            m::RESUME_SESSION,
            ResumeSessionParams {
                session_id: Some(review_session()),
            },
        ),
    );
    check(
        "resume_session.response.ndjson",
        &JsonRpcResponse::success(
            8,
            SessionAccepted {
                session_id: review_session(),
                view_seq: 7,
            },
        ),
    );

    check(
        "start_review.request.ndjson",
        &JsonRpcRequest::new(9, m::START_REVIEW, StartReviewParams { quick: true }),
    );
    check(
        "start_review.response.ndjson",
        &JsonRpcResponse::success(
            9,
            SessionAccepted {
                session_id: review_session(),
                view_seq: 1,
            },
        ),
    );

    check(
        "attach_session.request.ndjson",
        &JsonRpcRequest::new(
            10,
            m::ATTACH_SESSION,
            AttachSessionParams {
                session_id: session(),
            },
        ),
    );
    check(
        "attach_session.response.ndjson",
        &JsonRpcResponse::success(10, accepted),
    );

    check(
        "detach_session.request.ndjson",
        &JsonRpcRequest::new(11, m::DETACH_SESSION, DetachSessionParams {}),
    );
    check(
        "detach_session.response.ndjson",
        &JsonRpcResponse::success(
            11,
            DetachSessionResult {
                session_id: session(),
            },
        ),
    );

    check(
        "inspect_workspace.request.ndjson",
        &JsonRpcRequest::new(
            12,
            m::INSPECT_WORKSPACE,
            InspectWorkspaceParams {
                session_id: Some(session()),
            },
        ),
    );
    check(
        "inspect_workspace.response.ndjson",
        &JsonRpcResponse::success(
            12,
            InspectWorkspaceResult {
                session_id: session(),
                kind: SessionKind::Study,
                topic: Some(topic()),
                phase: TrackPhase::DeepStudySession,
                stage: SessionStage::FrontierClimb,
                view_seq: 12,
                paused: false,
                attached_clients: 1,
                busy: false,
                view: view(),
            },
        ),
    );

    check(
        "view_updated.notification.ndjson",
        &JsonRpcNotification::new(
            m::VIEW_UPDATED,
            ViewUpdatedParams {
                session_id: session(),
                view_seq: 12,
                view: view(),
                header_only: true,
            },
        ),
    );
    check(
        "session_status.notification.ndjson",
        &JsonRpcNotification::new(
            m::SESSION_STATUS,
            SessionStatusParams {
                session_id: session(),
                busy: true,
                view_seq: 12,
                error: None,
            },
        ),
    );

    check(
        "get_knowledge_frontier.request.ndjson",
        &JsonRpcRequest::new(
            13,
            m::GET_KNOWLEDGE_FRONTIER,
            GetKnowledgeFrontierParams {
                topic_id: Some(topic()),
            },
        ),
    );
    check(
        "get_knowledge_frontier.response.ndjson",
        &JsonRpcResponse::success(
            13,
            GetKnowledgeFrontierResult {
                topics: vec![TopicFrontierSummary {
                    topic_id: topic(),
                    title: "Raft Consensus".into(),
                    target_level: MasteryLevel::INDEPENDENT,
                    due_count: 1,
                    frontier: vec![sub()],
                    subskills: vec![FrontierSubskillSummary {
                        id: sub(),
                        title: "Raft Consensus Mechanics".into(),
                        mastery_level: MasteryLevel::GUIDED,
                        target_level: MasteryLevel::INDEPENDENT,
                        retrievability: 0.85,
                        on_frontier: true,
                        is_due: true,
                        active_misconceptions: vec![
                            "A leader can commit entries from prior terms directly".into(),
                        ],
                    }],
                }],
            },
        ),
    );

    check(
        "log_misconception.request.ndjson",
        &JsonRpcRequest::new(
            14,
            m::LOG_MISCONCEPTION,
            LogMisconceptionParams {
                subskill_id: sub(),
                proposition: "A leader can commit entries from prior terms directly".into(),
                reasoning_pattern:
                    "Assumed replication to a majority is sufficient regardless of term".into(),
            },
        ),
    );
    check(
        "log_misconception.response.ndjson",
        &JsonRpcResponse::success(
            14,
            LogMisconceptionResult {
                belief: BeliefRecord {
                    id: BeliefId::new("bel-raft-0001").unwrap(),
                    subskills: vec![sub()],
                    proposition: "A leader can commit entries from prior terms directly".into(),
                    reasoning_pattern:
                        "Assumed replication to a majority is sufficient regardless of term".into(),
                    status: BeliefStatus::ActiveMisconception,
                    updated_at: at(),
                },
            },
        ),
    );

    check(
        "create_capture.request.ndjson",
        &JsonRpcRequest::new(
            15,
            m::CREATE_CAPTURE,
            CreateCaptureParams {
                concept: "log compaction".into(),
                source: Some(SourceRef {
                    path: "notes/raft.md".into(),
                    line: Some(12),
                }),
            },
        ),
    );
    check(
        "create_capture.response.ndjson",
        &JsonRpcResponse::success(
            15,
            CreateCaptureResult {
                capture: CaptureItem {
                    id: capture(),
                    concept: "log compaction".into(),
                    source: Some(SourceRef {
                        path: "notes/raft.md".into(),
                        line: Some(12),
                    }),
                    captured_at: at(),
                    status: CaptureStatus::Pending,
                },
            },
        ),
    );

    let sandbox_surface = SemanticSurface::SandboxExerciseSurface {
        starter_artifact: "SELECT 0;".into(),
        language: "sql".into(),
        exercise_prompt: "Return the quorum count.".into(),
        test_specs: vec![TestSpec {
            name: "quorum_count".into(),
            description: "Returns the single majority row.".into(),
        }],
        last_runner_output: None,
    };
    let sandbox_view = ActiveWorkspaceView {
        header: view().header,
        surface: sandbox_surface.clone(),
        last_feedback: None,
    };
    check(
        "open_surface.request.ndjson",
        &JsonRpcRequest::new(
            16,
            m::OPEN_SURFACE,
            OpenSurfaceParams {
                session_id: Some(session()),
                surface: sandbox_surface,
                sandbox_artifact: Some(SandboxExerciseArtifact {
                    language: SandboxLanguage::Sql,
                    starter_artifact: "SELECT 0;".into(),
                    exercise_prompt: "Return the quorum count.".into(),
                    test_specs: vec![TestSpec {
                        name: "quorum_count".into(),
                        description: "Returns the single majority row.".into(),
                    }],
                    test_code: "{\"setup\":\"CREATE TABLE q(n INT);\",\"expected\":[[3]]}".into(),
                    reference_solution: "SELECT 3;".into(),
                }),
                flaw_artifact: None,
            },
        ),
    );
    let open_res = OpenSurfaceResult {
        session_id: session(),
        view_seq: 13,
        view: sandbox_view,
    };
    let open_res_json = serde_json::to_string(&open_res).unwrap();
    assert!(!open_res_json.contains("test_code"));
    assert!(!open_res_json.contains("reference_solution"));
    check(
        "open_surface.response.ndjson",
        &JsonRpcResponse::success(16, open_res),
    );
}

#[test]
fn golden_error_fixture_round_trips() {
    let path = fixture_dir().join("errors.ndjson");
    let rendered: Vec<JsonRpcResponse<()>> = errors()
        .iter()
        .enumerate()
        .map(|(i, error)| JsonRpcResponse::failure(i as u64 + 100, error))
        .collect();
    let text = rendered
        .iter()
        .map(|response| serde_json::to_string(response).unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    if std::env::var_os("UPDATE_FIXTURES").is_some() {
        fs::write(&path, format!("{text}\n")).unwrap();
        return;
    }
    let fixture = fs::read_to_string(&path).expect("missing errors.ndjson");
    assert_eq!(
        fixture.trim_end(),
        text,
        "golden error fixture is stale; run UPDATE_FIXTURES=1"
    );
    let parsed: Vec<JsonRpcResponse<()>> = fixture
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(parsed, rendered);
    for (response, variant) in parsed.iter().zip(errors()) {
        let error: &JsonRpcError = response.error.as_ref().expect("error response");
        assert_eq!(error.code, variant.code());
        assert_eq!(error.data.as_ref(), Some(&variant));
        assert!(!error.message.is_empty(), "every error has a human message");
        assert!(response.result.is_none());
    }
}

#[test]
fn dispatch_command_accepts_bare_and_guarded_params() {
    // The v1 Rune client serializes a bare Command into `params`.
    let bare_params = serde_json::to_value(submit_answer()).unwrap();
    let parsed: DispatchCommandParams = serde_json::from_value(bare_params).unwrap();
    assert!(matches!(parsed, DispatchCommandParams::Bare(_)));
    assert_eq!(parsed.command(), &submit_answer());
    assert_eq!(parsed.expected_seq(), None);

    let guarded = serde_json::json!({
        "command": submit_answer(),
        "expected_seq": 41,
    });
    let parsed: DispatchCommandParams = serde_json::from_value(guarded).unwrap();
    assert!(matches!(parsed, DispatchCommandParams::Envelope(_)));
    assert_eq!(parsed.command(), &submit_answer());
    assert_eq!(parsed.expected_seq(), Some(41));

    // The two shapes stay distinct through a serialize/deserialize cycle.
    let bare = DispatchCommandParams::Bare(submit_answer());
    let guarded = DispatchCommandParams::Envelope(DispatchCommandEnvelope {
        command: submit_answer(),
        expected_seq: None,
    });
    assert_ne!(
        serde_json::to_value(&bare).unwrap(),
        serde_json::to_value(&guarded).unwrap()
    );
    assert!(matches!(
        serde_json::from_value::<DispatchCommandParams>(serde_json::to_value(&guarded).unwrap())
            .unwrap(),
        DispatchCommandParams::Envelope(_)
    ));
}

/// The shapes the unmodified v1 Rune client deserializes. This mirrors
/// `apps/intersect-ui-rune/src/transport/daemon_rpc.rs` and proves the view notification stays
/// compatible: `view` and `header_only` are read from `params` and unknown fields are ignored.
#[test]
fn view_notification_stays_v1_rune_compatible() {
    use serde::Deserialize;

    #[derive(Debug, Deserialize)]
    struct V1NotificationParams {
        view: ActiveWorkspaceView,
        #[serde(default)]
        header_only: bool,
    }

    #[derive(Debug, Deserialize)]
    struct V1Notification {
        method: String,
        params: V1NotificationParams,
    }

    let notification: ViewUpdatedNotification = JsonRpcNotification::new(
        methods::VIEW_UPDATED,
        ViewUpdatedParams {
            session_id: session(),
            view_seq: 12,
            view: view(),
            header_only: true,
        },
    );
    let line = serde_json::to_string(&notification).unwrap();
    let parsed: V1Notification = serde_json::from_str(&line).unwrap();
    assert_eq!(parsed.method, "view_updated");
    assert!(parsed.params.header_only);
    assert_eq!(parsed.params.view, view());

    // The v1 client also deserializes `params` straight into its `Command` type.
    let bare_request = JsonRpcRequest::new(
        2,
        m::DISPATCH_COMMAND,
        DispatchCommandParams::Bare(submit_answer()),
    );
    let value = serde_json::to_value(&bare_request).unwrap();
    let command: Command = serde_json::from_value(value["params"].clone()).unwrap();
    assert_eq!(command, submit_answer());
}

#[test]
fn framing_and_projection_invariants() {
    assert_eq!(PROTOCOL_VERSION, 1);
    assert_eq!(methods::VIEW_UPDATED, "view_updated");
    assert_eq!(methods::SESSION_STATUS, "session_status");

    let request = JsonRpcRequest::new(7, m::LIST_TOPICS, ListParams {});
    let value = serde_json::to_value(&request).unwrap();
    assert_eq!(value["jsonrpc"], "2.0");
    assert_eq!(value["id"], 7);
    assert_eq!(value["method"], "list_topics");

    let response: JsonRpcResponse<SessionAccepted> = JsonRpcResponse::success(
        7,
        SessionAccepted {
            session_id: session(),
            view_seq: 1,
        },
    );
    let value = serde_json::to_value(&response).unwrap();
    assert!(value.get("error").is_none());
    assert_eq!(value["id"], 7);

    let failure = JsonRpcResponse::<()>::failure(8, &RpcError::NotAttached);
    let value = serde_json::to_value(&failure).unwrap();
    assert!(value.get("result").is_none());
    assert_eq!(
        value["error"]["message"],
        "no session is attached to this connection"
    );
    assert_eq!(value["error"]["data"]["kind"], "not_attached");

    // A session summary never exposes the engine's active subskill (the hidden surprise target).
    let summary = SessionSummary {
        session_id: session(),
        kind: SessionKind::Study,
        topic: Some(topic()),
        phase: TrackPhase::DeepStudySession,
        stage: SessionStage::FrontierClimb,
        paused: false,
        last_activity_at: at(),
        visible_focus: Some(sub()),
        attached_clients: 1,
    };
    let value = serde_json::to_value(&summary).unwrap();
    assert!(value.get("active_subskill").is_none());
    assert!(value.get("visible_focus").is_some());

    // A view notification never carries engine state or the flaw-spotter answer key.
    let notification = JsonRpcNotification::new(
        m::VIEW_UPDATED,
        ViewUpdatedParams {
            session_id: session(),
            view_seq: 12,
            view: view(),
            header_only: false,
        },
    );
    let text = serde_json::to_string(&notification).unwrap();
    assert!(!text.contains("active_subskill"));
    assert!(!text.contains("flaw_spans"));
    assert!(!text.contains("answer_explanation"));
    assert!(!text.contains("\"events\""));
}

#[test]
fn error_codes_are_stable() {
    assert_eq!(RpcError::Busy.code(), intersect_protocol::BUSY);
    assert_eq!(
        RpcError::NotAttached.code(),
        intersect_protocol::NOT_ATTACHED
    );
    assert_eq!(RpcError::NothingDue.code(), intersect_protocol::NOTHING_DUE);
    assert_eq!(
        RpcError::StaleView { current_seq: 1 }.code(),
        intersect_protocol::STALE_VIEW
    );
    assert_eq!(
        RpcError::ProtocolMismatch {
            client_version: 0,
            server_version: 1
        }
        .code(),
        intersect_protocol::PROTOCOL_MISMATCH
    );
}

#[test]
fn m6_source_ingestion_fixtures_round_trip() {
    check(
        "ingest_source.request.ndjson",
        &JsonRpcRequest::new(
            20,
            m::INGEST_SOURCE,
            IngestSourceParams {
                path: "/notes/raft.md".into(),
                source_id: Some(source_id()),
                title: Some("Raft paper notes".into()),
                embedder: Some("hash".into()),
            },
        ),
    );
    check(
        "ingest_source.response.ndjson",
        &JsonRpcResponse::success(
            20,
            IngestSourceResult {
                source: source_summary(),
                chunk_count: 12,
                reused_existing: true,
                skipped: Vec::new(),
            },
        ),
    );
    check(
        "list_sources.request.ndjson",
        &JsonRpcRequest::new(21, m::LIST_SOURCES, ListParams {}),
    );
    check(
        "list_sources.response.ndjson",
        &JsonRpcResponse::success(
            21,
            ListSourcesResult {
                sources: vec![source_summary()],
            },
        ),
    );
    check(
        "start_track.sources.request.ndjson",
        &JsonRpcRequest::new(
            22,
            m::START_TRACK,
            StartTrackParams {
                topic: Some("Raft Consensus".into()),
                capture_id: Some(capture()),
                target_level: Some(MasteryLevel::INDEPENDENT),
                ambiguous: false,
                source_ids: vec![source_id()],
                topic_id: None,
                source_scopes: Vec::new(),
                parent_topic: None,
            },
        ),
    );
}

#[test]
fn start_track_accepts_bare_and_extended_params() {
    let bare_fixture =
        fs::read_to_string(fixture_dir().join("start_track.request.ndjson")).unwrap();
    let bare: JsonRpcRequest<StartTrackParams> =
        serde_json::from_str(bare_fixture.trim_end()).unwrap();
    let bare = bare.params.unwrap();
    assert!(bare.source_ids.is_empty());
    assert_eq!(bare.topic.as_deref(), Some("Raft Consensus"));
    assert_eq!(bare.capture_id, Some(capture()));
    assert_eq!(bare.target_level, Some(MasteryLevel::INDEPENDENT));
    assert!(!bare.ambiguous);

    let extended = r#"{"jsonrpc":"2.0","id":23,"method":"start_track","params":{"topic":"Raft Consensus","capture_id":"cap-00000001","target_level":4,"ambiguous":false,"source_ids":["src-raft"]}}"#;
    let extended: JsonRpcRequest<StartTrackParams> = serde_json::from_str(extended).unwrap();
    let extended = extended.params.unwrap();
    assert_eq!(extended.source_ids, vec![source_id()]);
    assert_eq!(extended.target_level, Some(MasteryLevel::INDEPENDENT));

    let value = serde_json::to_value(&extended).unwrap();
    assert_eq!(value["source_ids"][0], "src-raft");

    let without_sources = serde_json::to_value(&bare).unwrap();
    assert!(
        without_sources.get("source_ids").is_none(),
        "an empty source list must not appear on the wire"
    );
}

#[test]
fn m6_methods_are_frozen_strings() {
    assert_eq!(methods::INGEST_SOURCE, "ingest_source");
    assert_eq!(methods::LIST_SOURCES, "list_sources");
}

#[test]
fn set_api_key_params_debug_redacts_secret() {
    let secret = "sk-live-secret-token-987654321";
    let params = intersect_protocol::SetApiKeyParams {
        provider: "anthropic".into(),
        key: secret.into(),
    };
    let rendered = format!("{params:?}");
    assert!(
        !rendered.contains(secret),
        "SetApiKeyParams Debug leaked secret: {rendered}"
    );
}

#[test]
fn wire_types_never_leak_internal_engine_or_answer_key_fields() {
    let surfaces = vec![
        SemanticSurface::FlawSpotterSurface {
            numbered_artifact: "1 | fn f() {}".into(),
            language_or_domain: "rust".into(),
            prompt_question: "Find the bug.".into(),
        },
        SemanticSurface::SandboxExerciseSurface {
            starter_artifact: "SELECT 1;".into(),
            language: "sql".into(),
            exercise_prompt: "Count rows.".into(),
            test_specs: Vec::new(),
            last_runner_output: Some("PASS: ok".into()),
        },
        SemanticSurface::ExcerptInterrogationSurface {
            source_id: source_id(),
            citation: "Raft (p. 2)".into(),
            excerpt_markdown: "Leaders append entries.".into(),
            highlighted_anchor: "append entries".into(),
            question: "Explain the claim.".into(),
        },
    ];

    let forbidden = [
        "active_subskill",
        "flaw_spans",
        "answer_explanation",
        "test_code",
        "reference_solution",
        "grounding_rubric",
        "chunk_text",
        "\"vector\"",
        "\"events\"",
    ];

    let mut payloads = vec![
        serde_json::to_string(&InspectWorkspaceResult {
            session_id: session(),
            kind: SessionKind::Study,
            topic: Some(topic()),
            phase: TrackPhase::DeepStudySession,
            stage: SessionStage::FrontierClimb,
            view_seq: 3,
            paused: false,
            attached_clients: 1,
            busy: false,
            view: view(),
        })
        .unwrap(),
        serde_json::to_string(&source_summary()).unwrap(),
        serde_json::to_string(&SessionStatusParams {
            session_id: session(),
            busy: false,
            view_seq: 3,
            error: None,
        })
        .unwrap(),
    ];

    for surface in surfaces {
        let mut v = view();
        v.surface = surface;
        payloads.push(
            serde_json::to_string(&ViewUpdatedParams {
                session_id: session(),
                view_seq: 4,
                view: v,
                header_only: false,
            })
            .unwrap(),
        );
    }

    for payload in payloads {
        for field in forbidden {
            assert!(
                !payload.contains(field),
                "wire payload leaked forbidden field `{field}`: {payload}"
            );
        }
    }
}

#[test]
fn serde_json_preserves_bit_exact_f64_roundtrip() {
    let samples = [
        1.0_f64 / 3.0,
        std::f64::consts::PI,
        std::f64::consts::E,
        0.1_f64 + 0.2_f64,
        19.0_f64.powf(-0.5),
    ];
    for x in samples {
        let json = serde_json::to_string(&x).unwrap();
        let back: f64 = serde_json::from_str(&json).unwrap();
        assert_eq!(
            back.to_bits(),
            x.to_bits(),
            "serde_json float_roundtrip lost bits for {x} ({json})"
        );
    }
}
