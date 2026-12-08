use std::collections::VecDeque;
use std::sync::Mutex;

use intersect_domain::{
    ActiveWorkspaceView, Command, DebriefSummary, DifficultyBias, DifficultyDirection,
    MasteryLevel, SemanticSurface, SessionStage, SkillMapEdge, SkillMapNode, SourceId, SubskillId,
    TestSpec, TopicId, TrackPhase, TurnMode, UserSubmission, WorkspaceHeader,
};

use super::{ConnectionStatus, TransportError, TransportEvent, WorkspaceTransport};

/// Deterministic in-process fixture driver covering all 7 `SemanticSurface` variants,
/// Placement Review, Paused state, and live command transitions.
pub struct FixtureTransport {
    state: Mutex<FixtureInner>,
}

struct FixtureInner {
    current: ActiveWorkspaceView,
    saved_study_view: Option<ActiveWorkspaceView>,
    queue: VecDeque<TransportEvent>,
    waker: Option<rune::Waker>,
}

impl FixtureTransport {
    pub fn new(initial_scene: &str) -> Self {
        let initial = fixture_for_scene(initial_scene);
        let mut queue = VecDeque::new();
        queue.push_back(TransportEvent::ViewUpdated {
            view: initial.clone(),
            is_header_only: false,
        });
        Self {
            state: Mutex::new(FixtureInner {
                current: initial,
                saved_study_view: None,
                queue,
                waker: None,
            }),
        }
    }

    /// Replace the active fixture scene immediately (used by Rune `--scene` hooks).
    pub fn load_scene(&self, name: &str) -> ActiveWorkspaceView {
        let view = fixture_for_scene(name);
        if let Ok(mut inner) = self.state.lock() {
            inner.current = view.clone();
            inner.saved_study_view = None;
            inner.queue.clear();
        }
        view
    }
}

impl WorkspaceTransport for FixtureTransport {
    fn dispatch(&self, cmd: Command) -> Result<(), TransportError> {
        let waker = {
            let mut inner = self
                .state
                .lock()
                .map_err(|_| TransportError::Disconnected("fixture lock poisoned".into()))?;
            let event = apply_fixture_command(&mut inner, cmd);
            inner.queue.push_back(event);
            inner.waker.clone()
        };
        if let Some(wake) = waker {
            wake();
        }
        Ok(())
    }

    fn try_recv(&self) -> Option<TransportEvent> {
        self.state.lock().ok()?.queue.pop_front()
    }

    fn set_waker(&self, waker: rune::Waker) {
        if let Ok(mut inner) = self.state.lock() {
            inner.waker = Some(waker);
        }
    }

    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Fixture
    }
}

fn apply_fixture_command(inner: &mut FixtureInner, cmd: Command) -> TransportEvent {
    match cmd {
        Command::SetDifficulty { direction } => {
            inner.current.header.difficulty = match direction {
                DifficultyDirection::Harder => inner.current.header.difficulty.harder(),
                DifficultyDirection::Easier => inner.current.header.difficulty.easier(),
            };
            TransportEvent::ViewUpdated {
                view: inner.current.clone(),
                is_header_only: true,
            }
        }
        Command::PauseSession => {
            inner.current.header.paused = true;
            TransportEvent::ViewUpdated {
                view: inner.current.clone(),
                is_header_only: true,
            }
        }
        Command::ResumeSession => {
            inner.current.header.paused = false;
            TransportEvent::ViewUpdated {
                view: inner.current.clone(),
                is_header_only: true,
            }
        }
        Command::StartNextBlock => {
            let mut next = fixture_for_scene("prompt_reason");
            next.header.difficulty = inner.current.header.difficulty;
            inner.current = next.clone();
            TransportEvent::ViewUpdated {
                view: next,
                is_header_only: false,
            }
        }
        Command::EndBlock => {
            inner.current.header.paused = true;
            TransportEvent::ViewUpdated {
                view: inner.current.clone(),
                is_header_only: true,
            }
        }
        Command::StartReview { .. } => {
            let mut next = fixture_for_scene("prompt_reason");
            next.header.phase = TrackPhase::Review;
            next.header.stage = SessionStage::ColdRecall;
            if let SemanticSurface::PromptAndReasonSurface {
                scaffold_card,
                hint_locked,
                ..
            } = &mut next.surface
            {
                *scaffold_card = None;
                *hint_locked = true;
            }
            inner.current = next.clone();
            TransportEvent::ViewUpdated {
                view: next,
                is_header_only: false,
            }
        }
        Command::ShowProgress => {
            if !matches!(
                inner.current.surface,
                SemanticSurface::SkillMapSurface { .. }
            ) {
                inner.saved_study_view = Some(inner.current.clone());
            }
            let mut next = fixture_for_scene("skill_map");
            next.header.difficulty = inner.current.header.difficulty;
            next.header.paused = inner.current.header.paused;
            inner.current = next.clone();
            TransportEvent::ViewUpdated {
                view: next,
                is_header_only: false,
            }
        }
        Command::ReturnToStudy => {
            let mut next = inner
                .saved_study_view
                .take()
                .unwrap_or_else(|| fixture_for_scene("prompt_reason"));
            next.header.difficulty = inner.current.header.difficulty;
            next.header.paused = false;
            inner.current = next.clone();
            TransportEvent::ViewUpdated {
                view: next,
                is_header_only: false,
            }
        }
        Command::JustTellMe => {
            inner.current.header.turn_mode = TurnMode::JustTellMe;
            if let SemanticSurface::PromptAndReasonSurface {
                explanation_card,
                hint_locked,
                ..
            } = &mut inner.current.surface
            {
                *explanation_card = Some(
                    "### Direct Explanation\n\n\
                     A mutable borrow (`&mut T`) requires exclusive access for its entire live region. \
                     Two mutable references cannot overlap because aliasing mutation violates Rust's \
                     aliasing XOR mutability invariant.\n\n\
                     **Follow-up check:** Restate why non-lexical lifetimes (NLL) still allow sequential `&mut` borrows."
                        .to_owned(),
                );
                *hint_locked = true;
            }
            TransportEvent::ViewUpdated {
                view: inner.current.clone(),
                is_header_only: false,
            }
        }
        Command::ConfirmPlacement { override_focus } => {
            let mut next = fixture_for_scene("prompt_reason");
            if let Some(focus) = override_focus {
                next.header.visible_focus = Some(focus);
            }
            inner.current = next.clone();
            TransportEvent::ViewUpdated {
                view: next,
                is_header_only: false,
            }
        }
        Command::OverrideFocus { subskill_id } => {
            let mut next = fixture_for_scene("prompt_reason");
            next.header.visible_focus = Some(subskill_id);
            next.header.difficulty = inner.current.header.difficulty;
            inner.current = next.clone();
            TransportEvent::ViewUpdated {
                view: next,
                is_header_only: false,
            }
        }
        Command::SubmitAnswer { submission } => {
            if let UserSubmission::SandboxExercise {
                submit_final: false,
                submitted_artifact,
                ..
            } = submission
            {
                if let SemanticSurface::SandboxExerciseSurface {
                    starter_artifact,
                    last_runner_output,
                    ..
                } = &mut inner.current.surface
                {
                    *starter_artifact = submitted_artifact;
                    *last_runner_output = Some(
                        "running 2 tests\n\
                         test split_first_mut_non_empty ... ok\n\
                         test split_first_mut_empty ... ok\n\n\
                         test result: ok. 2 passed; 0 failed"
                            .to_owned(),
                    );
                }
                return TransportEvent::ViewUpdated {
                    view: inner.current.clone(),
                    is_header_only: false,
                };
            }

            let next_scene = match inner.current.surface {
                SemanticSurface::PromptAndReasonSurface { .. } => "flaw_spotter",
                SemanticSurface::FlawSpotterSurface { .. } => "teach_back",
                SemanticSurface::TeachBackSurface { .. } => "skill_map",
                SemanticSurface::SkillMapSurface { .. } => "debrief",
                SemanticSurface::SandboxExerciseSurface { .. } => "debrief",
                SemanticSurface::ExcerptInterrogationSurface { .. } => "debrief",
                SemanticSurface::SessionDebriefSurface { .. } => "prompt_reason",
            };
            let mut next = fixture_for_scene(next_scene);
            next.header.difficulty = inner.current.header.difficulty;
            inner.current = next.clone();
            TransportEvent::ViewUpdated {
                view: next,
                is_header_only: false,
            }
        }
        Command::StartTrack { .. } | Command::ConfirmIntent { .. } => {
            let next = fixture_for_scene("prompt_reason");
            inner.current = next.clone();
            TransportEvent::ViewUpdated {
                view: next,
                is_header_only: false,
            }
        }
    }
}

fn topic(raw: &str) -> TopicId {
    TopicId::new(raw).expect("valid fixture topic slug")
}

fn subskill(raw: &str) -> SubskillId {
    SubskillId::new(raw).expect("valid fixture subskill slug")
}

fn source(raw: &str) -> SourceId {
    SourceId::new(raw).expect("valid fixture source slug")
}

fn base_header(
    phase: TrackPhase,
    stage: SessionStage,
    focus: Option<&str>,
    turn_mode: TurnMode,
) -> WorkspaceHeader {
    WorkspaceHeader {
        topic_id: Some(topic("rust-ownership")),
        phase,
        stage,
        visible_focus: focus.map(subskill),
        turn_mode,
        difficulty: DifficultyBias::Standard,
        paused: false,
    }
}

/// Deterministic fixture views for all 7 `SemanticSurface` variants plus
/// `placement_review` and `paused`.
pub fn fixture_for_scene(name: &str) -> ActiveWorkspaceView {
    match name {
        "flaw_spotter" => ActiveWorkspaceView {
            header: base_header(
                TrackPhase::DeepStudySession,
                SessionStage::FrontierClimb,
                Some("aliasing-and-borrowing"),
                TurnMode::EdgeCaseProbe,
            ),
            surface: SemanticSurface::FlawSpotterSurface {
                numbered_artifact: [
                    "1: fn append_first(items: &mut Vec<String>) {",
                    "2:     let first = &items[0];",
                    "3:     items.push(first.clone());",
                    "4:     println!(\"first was: {first}\");",
                    "5: }",
                ]
                .join("\n"),
                language_or_domain: "rust".to_owned(),
                prompt_question: "Select the exact lines that create a borrow-checker conflict and explain why reallocation invalidates the borrow.".to_owned(),
            },
        },
        "teach_back" => ActiveWorkspaceView {
            header: base_header(
                TrackPhase::DeepStudySession,
                SessionStage::CompressedSynthesis,
                Some("lifetime-elision"),
                TurnMode::TeachBack,
            ),
            surface: SemanticSurface::TeachBackSurface {
                target_concept: "Lifetime Elision & Output Borrow Provenance".to_owned(),
                evaluation_criteria: vec![
                    "State the three lifetime elision rules accurately.".to_owned(),
                    "Explain when the compiler refuses to elide an output reference lifetime.".to_owned(),
                    "Give a concrete counterexample with two input references where explicit annotations are required.".to_owned(),
                ],
            },
        },
        "skill_map" => ActiveWorkspaceView {
            header: base_header(
                TrackPhase::DeepStudySession,
                SessionStage::FrontierClimb,
                Some("aliasing-and-borrowing"),
                TurnMode::Normal,
            ),
            surface: skill_map_surface(false),
        },
        "placement_review" => ActiveWorkspaceView {
            header: base_header(
                TrackPhase::PlacementReview,
                SessionStage::ColdRecall,
                Some("aliasing-and-borrowing"),
                TurnMode::Normal,
            ),
            surface: skill_map_surface(true),
        },
        "debrief" => ActiveWorkspaceView {
            header: base_header(
                TrackPhase::DeepStudySession,
                SessionStage::Debrief,
                None,
                TurnMode::Normal,
            ),
            surface: SemanticSurface::SessionDebriefSurface {
                debrief: DebriefSummary {
                    frontier_gains: vec![
                        "aliasing-and-borrowing: Level 2 (Guided) -> Level 4 (Independent)".to_owned(),
                        "lifetime-elision: Level 1 (Novice) -> Level 3 (Developing)".to_owned(),
                    ],
                    implicit_fire_refreshes: vec![
                        subskill("move-semantics"),
                        subskill("stack-vs-heap"),
                    ],
                    newly_recorded_misconceptions: vec![
                        "Assumed &mut borrows always end at lexical block close rather than last use (NLL).".to_owned(),
                    ],
                    summary_markdown: "### Session Debrief\n\n\
                        You resolved the borrow-reallocation conflict cleanly and articulated the \
                        elision rules under pressure.\n\n\
                        - Next recommended frontier: **interior-mutability** (`RefCell` / `Cell`).\n\
                        - Two prerequisite skills received implicit FIRe memory refreshes."
                        .to_owned(),
                },
                track_completed: false,
            },
        },
        "sandbox_exercise" => ActiveWorkspaceView {
            header: base_header(
                TrackPhase::DeepStudySession,
                SessionStage::FrontierClimb,
                Some("slice-splitting"),
                TurnMode::Normal,
            ),
            surface: SemanticSurface::SandboxExerciseSurface {
                starter_artifact: "pub fn split_first_mut<T>(slice: &mut [T]) -> Option<(&mut T, &mut [T])> {\n    // TODO: return disjoint mutable references\n    todo!()\n}".to_owned(),
                language: "rust".to_owned(),
                exercise_prompt: "Implement `split_first_mut` without violating aliasing rules, then run tests before final submission.".to_owned(),
                test_specs: vec![
                    TestSpec {
                        name: "split_first_mut_non_empty".to_owned(),
                        description: "Splits a 3-element slice into head and remaining 2-element tail.".to_owned(),
                    },
                    TestSpec {
                        name: "split_first_mut_empty".to_owned(),
                        description: "Returns None for an empty slice.".to_owned(),
                    },
                ],
                last_runner_output: None,
            },
        },
        "excerpt_interrogation" => ActiveWorkspaceView {
            header: base_header(
                TrackPhase::DeepStudySession,
                SessionStage::FrontierClimb,
                Some("aliasing-and-borrowing"),
                TurnMode::Normal,
            ),
            surface: SemanticSurface::ExcerptInterrogationSurface {
                source_id: source("rust-nomicon-aliasing"),
                citation: "The Rustonomicon, Ch. 3.1 — Aliasing".to_owned(),
                excerpt_markdown: "Variables and pointers *alias* if they refer to overlapping regions of memory.\n\n\
                    Why does Rust care about aliasing? Knowing that a `&mut` reference cannot alias \
                    lets the compiler keep values in registers and reorder reads/writes safely."
                    .to_owned(),
                highlighted_anchor: "Knowing that a `&mut` reference cannot alias lets the compiler keep values in registers".to_owned(),
                question: "How does this guarantee prevent iterator invalidation in safe Rust without a garbage collector?".to_owned(),
            },
        },
        "paused" => {
            let mut view = fixture_for_scene("prompt_reason");
            view.header.paused = true;
            view
        }
        _ => ActiveWorkspaceView {
            header: base_header(
                TrackPhase::DeepStudySession,
                SessionStage::FrontierClimb,
                Some("aliasing-and-borrowing"),
                TurnMode::Normal,
            ),
            surface: SemanticSurface::PromptAndReasonSurface {
                prompt_markdown: "## Frontier Climb: Shared vs Exclusive Borrows\n\n\
                    Suppose a function holds an immutable reference `r = &v[0]` into a `Vec<i32>` and then calls `v.push(42)` before reading `*r` again.\n\n\
                    Why does Rust reject this at compile time, and what memory hazard would occur if it compiled?"
                    .to_owned(),
                scaffold_card: Some(
                    "Think about what `Vec::push` may do to the heap buffer when `len == capacity`."
                        .to_owned(),
                ),
                explanation_card: None,
                timer_seconds: Some(120),
                hint_locked: false,
            },
        },
    }
}

fn skill_map_surface(placement_review: bool) -> SemanticSurface {
    SemanticSurface::SkillMapSurface {
        nodes: vec![
            SkillMapNode {
                id: subskill("stack-vs-heap"),
                title: "Stack vs Heap Allocation".to_owned(),
                mastery_level: MasteryLevel::INDEPENDENT,
                target_level: MasteryLevel::INDEPENDENT,
                retrievability: 0.94,
                on_frontier: false,
                active_misconceptions: vec![],
            },
            SkillMapNode {
                id: subskill("move-semantics"),
                title: "Move Semantics & Drop".to_owned(),
                mastery_level: MasteryLevel::INDEPENDENT,
                target_level: MasteryLevel::INDEPENDENT,
                retrievability: 0.88,
                on_frontier: false,
                active_misconceptions: vec![],
            },
            SkillMapNode {
                id: subskill("aliasing-and-borrowing"),
                title: "Aliasing & Borrowing (NLL)".to_owned(),
                mastery_level: MasteryLevel::DEVELOPING,
                target_level: MasteryLevel::INDEPENDENT,
                retrievability: 0.72,
                on_frontier: true,
                active_misconceptions: vec![
                    "Conflated lexical scope with NLL live region".to_owned(),
                ],
            },
            SkillMapNode {
                id: subskill("lifetime-elision"),
                title: "Lifetime Elision Rules".to_owned(),
                mastery_level: MasteryLevel::GUIDED,
                target_level: MasteryLevel::INDEPENDENT,
                retrievability: 0.54,
                on_frontier: true,
                active_misconceptions: vec![],
            },
            SkillMapNode {
                id: subskill("interior-mutability"),
                title: "Interior Mutability (Cell / RefCell)".to_owned(),
                mastery_level: MasteryLevel::UNSEEN,
                target_level: MasteryLevel::INDEPENDENT,
                retrievability: 0.0,
                on_frontier: false,
                active_misconceptions: vec![],
            },
        ],
        edges: vec![
            SkillMapEdge {
                from: subskill("stack-vs-heap"),
                to: subskill("move-semantics"),
                weight: 0.8,
            },
            SkillMapEdge {
                from: subskill("move-semantics"),
                to: subskill("aliasing-and-borrowing"),
                weight: 1.0,
            },
            SkillMapEdge {
                from: subskill("aliasing-and-borrowing"),
                to: subskill("lifetime-elision"),
                weight: 0.9,
            },
            SkillMapEdge {
                from: subskill("aliasing-and-borrowing"),
                to: subskill("interior-mutability"),
                weight: 0.85,
            },
        ],
        proposed_focus: Some(subskill("aliasing-and-borrowing")),
        placement_review,
    }
}
