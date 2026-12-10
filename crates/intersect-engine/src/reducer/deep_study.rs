use super::*;

// ---------------------------------------------------------------------------------------------
// Deep study
// ---------------------------------------------------------------------------------------------

/// Working context for one deep-study tutor turn. `work` is a copy of the vault DAG that every
/// mastery and FSRS update is applied to, so later logic in the same reduce sees them.
pub(super) struct TurnCx<'a> {
    pub(super) state: &'a SessionState,
    pub(super) now: DateTime<Utc>,
    pub(super) eb: &'a mut EventBuilder,
    pub(super) effects: &'a mut Vec<Effect>,
    pub(super) work: SkillDag,
}

/// What the committed view shows.
enum CommitSurface {
    /// The tutor's own question and cards.
    Tutor,
    /// A transition notice. The commit carries no question; the tutor owes an opener.
    Transition(String),
    /// A notice that keeps the tutor's question in the event (final exam hand-off).
    Notice(String),
    /// Return to a view the learner already saw (silent surprise return).
    Resume(SemanticSurface),
    /// A teach-back prompt with its evaluation criteria.
    TeachBack {
        target_concept: String,
        evaluation_criteria: Vec<String>,
    },
}

struct CommitPlan {
    subskill: SubskillId,
    visible_focus: SubskillId,
    next_mode: TurnMode,
    next_stage: SessionStage,
    failed_attempts: u8,
    scaffolds_used: u8,
    hint_turn: Option<TurnNumber>,
    surface: CommitSurface,
}

impl TurnCx<'_> {
    fn mastery(
        &mut self,
        id: &SubskillId,
        before: MasteryLevel,
        after: MasteryLevel,
        evidence_added: Option<EvidenceRecord>,
        evidence_cleared: bool,
    ) {
        let seq = self.eb.push(DomainEvent::MasteryUpdated {
            subskill_id: id.clone(),
            before_level: before,
            after_level: after,
            evidence_added: evidence_added.clone(),
            evidence_cleared,
        });
        self.effects.push(Effect::PersistVaultMutation {
            mutation: VaultMutation::ApplyMasteryUpdate {
                session_id: self.state.session_id.clone(),
                seq,
                subskill_id: id.clone(),
                before_level: before,
                after_level: after,
                evidence_added: evidence_added.clone(),
                evidence_cleared,
            },
        });
        if let Some(sub) = self.work.subskills.get_mut(id) {
            sub.mastery_level = after;
            if evidence_cleared {
                sub.evidence_at_current_level.clear();
            } else if let Some(ev) = evidence_added {
                sub.evidence_at_current_level.push(ev);
            }
        }
    }

    /// Records a mastery step's level and evidence change when it has one.
    fn apply_outcome(&mut self, id: &SubskillId, outcome: &MasteryOutcome) {
        if outcome.after_level != outcome.before_level
            || outcome.evidence_added.is_some()
            || outcome.evidence_cleared
        {
            self.mastery(
                id,
                outcome.before_level,
                outcome.after_level,
                outcome.evidence_added.clone(),
                outcome.evidence_cleared,
            );
        }
    }

    /// One explicit review plus its FIRe fan-out. Empty when the skill was already reviewed today.
    fn fsrs(&mut self, id: &SubskillId, rating: FsrsRating) {
        let cfg = self.state.scheduler.clone();
        for update in schedule_outcome(&self.work, id, rating, self.now, &cfg) {
            let seq = self.eb.push(DomainEvent::FsrsUpdated {
                subskill_id: update.subskill_id.clone(),
                credit: update.credit.clone(),
                before: update.before.clone(),
                after: update.after.clone(),
            });
            self.effects.push(Effect::PersistVaultMutation {
                mutation: VaultMutation::ApplyFsrsUpdate {
                    session_id: self.state.session_id.clone(),
                    seq,
                    subskill_id: update.subskill_id.clone(),
                    before: update.before,
                    after: update.after.clone(),
                },
            });
            if let Some(sub) = self.work.subskills.get_mut(&update.subskill_id) {
                sub.fsrs = update.after;
            }
        }
    }

    /// Demotes `id` one level, recording the change when something moved.
    fn demote(&mut self, id: &SubskillId) -> Option<MasteryLevel> {
        let sub = self.work.subskills.get(id)?;
        let (before, after, cleared) = demote_subskill(sub);
        if before != after || !sub.evidence_at_current_level.is_empty() {
            self.mastery(id, before, after, None, cleared);
        }
        Some(before)
    }

    fn commit(&mut self, turn: TurnNumber, output: TutorTurnOutput, plan: CommitPlan) {
        let mut header = header_from(&self.eb.state);
        header.phase = TrackPhase::DeepStudySession;
        header.stage = plan.next_stage;
        header.visible_focus = Some(plan.visible_focus);
        header.turn_mode = if self.eb.state.surprise.is_some() {
            TurnMode::Normal
        } else {
            plan.next_mode
        };
        let hint_locked = matches!(
            plan.next_mode,
            TurnMode::DevilsAdvocate | TurnMode::ForcedRetest | TurnMode::EdgeCaseProbe
        ) || matches!(
            plan.next_stage,
            SessionStage::ColdRecall | SessionStage::CompressedSynthesis
        );
        let awaiting_opener = matches!(plan.surface, CommitSurface::Transition(_));
        let last_feedback = if self.state.pending_submission.is_none()
            || matches!(plan.surface, CommitSurface::Resume(_))
        {
            None
        } else {
            feedback_for(&output)
        };
        let surface = match plan.surface {
            CommitSurface::Tutor => match &output.surface {
                SemanticSurface::PromptAndReasonSurface { timer_seconds, .. } => {
                    SemanticSurface::PromptAndReasonSurface {
                        prompt_markdown: output.question.clone(),
                        scaffold_card: output.scaffold_markdown.clone(),
                        explanation_card: output.explanation_markdown.clone(),
                        timer_seconds: *timer_seconds,
                        hint_locked,
                    }
                }
                other => other.clone(),
            },
            CommitSurface::Transition(text) => SemanticSurface::PromptAndReasonSurface {
                prompt_markdown: text,
                scaffold_card: output.scaffold_markdown.clone(),
                explanation_card: output.explanation_markdown.clone(),
                timer_seconds: None,
                hint_locked: true,
            },
            CommitSurface::Notice(text) => SemanticSurface::PromptAndReasonSurface {
                prompt_markdown: text,
                scaffold_card: None,
                explanation_card: None,
                timer_seconds: None,
                hint_locked: true,
            },
            CommitSurface::Resume(surface) => surface,
            CommitSurface::TeachBack {
                target_concept,
                evaluation_criteria,
            } => SemanticSurface::TeachBackSurface {
                target_concept,
                evaluation_criteria,
            },
        };
        let view = ActiveWorkspaceView {
            header,
            surface,
            last_feedback,
        };
        self.eb.push(DomainEvent::TutorTurnCommitted {
            turn,
            subskill_id: Some(plan.subskill),
            output: Box::new(output),
            next_phase: TrackPhase::DeepStudySession,
            next_stage: plan.next_stage,
            next_mode: plan.next_mode,
            failed_attempts: plan.failed_attempts,
            scaffolds_used_on_subskill: plan.scaffolds_used,
            recent_hint_turn: plan.hint_turn,
            view: view.clone(),
            awaiting_opener,
        });
        self.effects.push(Effect::UpdateUiSurface { view });
    }

    /// Asks the tutor for whatever the (projected) state now owes.
    fn ask_tutor(&mut self) {
        self.effects.push(tutor_effect(&self.eb.state, None, 0));
    }
}

/// The verdict line shown after an assessed answer: the tutor's gap explanation when it wrote
/// one, otherwise a short line for the verdict kind.
fn feedback_for(output: &TutorTurnOutput) -> Option<TurnFeedback> {
    let assessment = output.verdict.as_ref()?;
    let summary = assessment
        .explanation_of_gap
        .as_deref()
        .map(str::trim)
        .filter(|gap| !gap.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            match assessment.verdict {
                VerdictKind::Correct => "Solid.",
                VerdictKind::Partial => "Partially right — tighten the mechanism.",
                VerdictKind::Vague => "Too vague — be specific.",
                VerdictKind::Incorrect => "Not quite — recheck the invariant.",
            }
            .to_owned()
        });
    Some(TurnFeedback {
        verdict: assessment.verdict,
        summary,
    })
}

/// Scaffold bookkeeping shared by every turn: a scaffold in the output uses up the one allowed
/// scaffold and opens the hint window. The single MicroScaffold then hands over to Socratic probing.
fn scaffold_state(
    state: &SessionState,
    output: &TutorTurnOutput,
) -> (u8, Option<TurnNumber>, TurnMode) {
    let mut scaffolds = state.scaffolds_used_on_subskill;
    let mut hint_turn = state.recent_hint_turn;
    let mut mode = state.turn_mode;
    if output
        .scaffold_markdown
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
    {
        scaffolds = scaffolds.saturating_add(1);
        hint_turn = Some(state.turn);
        if mode == TurnMode::MicroScaffold {
            mode = TurnMode::Normal;
        }
    }
    (scaffolds, hint_turn, mode)
}

pub(super) fn handle_deep_study_turn(
    cx: &mut TurnCx<'_>,
    output: TutorTurnOutput,
) -> Result<(), EngineError> {
    let state = cx.state;
    if state.stage == SessionStage::Debrief {
        return Err(EngineError::InvalidStageForCommand {
            command: "tutor_turn_generated",
            stage: state.stage,
        });
    }
    if state.surprise.is_some() {
        return if state.pending_submission.is_none() {
            surprise_question(cx, output)
        } else {
            surprise_verdict(cx, output)
        };
    }

    let current = state
        .active_subskill
        .clone()
        .ok_or_else(|| EngineError::Replay("deep study requires an active subskill".into()))?;

    // JustTellMe produces one direct explanation and immediately locks ForcedRetest.
    if state.turn_mode == TurnMode::JustTellMe {
        let next_turn = state.turn.next();
        cx.commit(
            next_turn,
            output,
            CommitPlan {
                subskill: current.clone(),
                visible_focus: current,
                next_mode: TurnMode::ForcedRetest,
                next_stage: state.stage,
                failed_attempts: state.failed_attempts,
                scaffolds_used: state.scaffolds_used_on_subskill,
                hint_turn: Some(next_turn),
                surface: CommitSurface::Tutor,
            },
        );
        return Ok(());
    }

    if state.pending_submission.is_none() {
        return plain_commit(cx, output, current);
    }

    // PrereqCheck and repair turns are detours that run the frontier rules in any stage.
    let detour = state.turn_mode == TurnMode::PrereqCheck || !state.repair_stack.is_empty();
    match state.stage {
        SessionStage::ColdRecall if !detour => cold_turn(cx, output, current),
        SessionStage::CompressedSynthesis if !detour => synthesis_turn(cx, output, current),
        _ => frontier_turn(cx, output, current),
    }
}

fn teach_back_surface(work: &SkillDag, subskill: &SubskillId, question: &str) -> CommitSurface {
    let target_concept = work
        .subskills
        .get(subskill)
        .map(|item| item.title.clone())
        .unwrap_or_else(|| subskill.to_string());
    CommitSurface::TeachBack {
        target_concept,
        evaluation_criteria: vec![
            question.to_owned(),
            "State the core invariant clearly enough for a peer to apply without notes.".into(),
            "Explain a concrete failure case or edge case.".into(),
        ],
    }
}

/// A tutor turn with no submission to assess: an opening question, or a follow-up.
fn plain_commit(
    cx: &mut TurnCx<'_>,
    output: TutorTurnOutput,
    current: SubskillId,
) -> Result<(), EngineError> {
    let state = cx.state;
    let (scaffolds, hint_turn, next_mode) = scaffold_state(state, &output);
    let surface = if state.turn_mode == TurnMode::TeachBack {
        teach_back_surface(&cx.work, &current, &output.question)
    } else {
        CommitSurface::Tutor
    };
    cx.commit(
        state.turn,
        output,
        CommitPlan {
            subskill: current.clone(),
            visible_focus: current,
            next_mode,
            next_stage: state.stage,
            failed_attempts: state.failed_attempts,
            scaffolds_used: scaffolds,
            hint_turn,
            surface,
        },
    );
    Ok(())
}

fn verdict_and_confidence(
    state: &SessionState,
    output: &TutorTurnOutput,
) -> Result<(AssessmentVerdict, intersect_domain::ConfidencePct), EngineError> {
    let verdict = output
        .verdict
        .clone()
        .ok_or(EngineError::Validation(ValidationError::MissingVerdict))?;
    let submission = state
        .pending_submission
        .as_ref()
        .ok_or(EngineError::Validation(ValidationError::MissingVerdict))?;
    Ok((verdict, submission.confidence_pct()))
}

// ---- cold recall ----------------------------------------------------------------------------

/// One hint-locked assessment per cold item. A failure demotes the skill and records Again; the
/// block carries on and the skill is folded into synthesis. Nothing interrupts the block.
fn cold_turn(
    cx: &mut TurnCx<'_>,
    output: TutorTurnOutput,
    item: SubskillId,
) -> Result<(), EngineError> {
    let state = cx.state;
    let (verdict, confidence) = verdict_and_confidence(state, &output)?;

    if cx.work.subskills.contains_key(&item) {
        if verdict.verdict == VerdictKind::Correct {
            // Hint-locked, so the answer is unprompted and never assisted.
            let rating = rating_for(VerdictKind::Correct, confidence, true, false);
            cx.fsrs(&item, rating);
        } else {
            cx.demote(&item);
            cx.fsrs(&item, FsrsRating::Again);
        }
    }

    let next_item = state
        .pacer
        .cold_recall_queue
        .iter()
        .find(|q| **q != item)
        .cloned();
    if let Some(next) = next_item {
        cx.commit(
            state.turn,
            output,
            CommitPlan {
                subskill: next.clone(),
                visible_focus: next.clone(),
                next_mode: TurnMode::Normal,
                next_stage: SessionStage::ColdRecall,
                failed_attempts: 0,
                scaffolds_used: 0,
                hint_turn: state.recent_hint_turn,
                surface: CommitSurface::Transition(format!("Cold recall: `{next}`.")),
            },
        );
        cx.ask_tutor();
        return Ok(());
    }

    // The queue is spent: move on to the frontier, or straight to synthesis with no targets.
    let first_target = state.pacer.frontier_targets.first().cloned();
    let anchor = first_target.clone().unwrap_or_else(|| item.clone());
    cx.commit(
        state.turn,
        output,
        CommitPlan {
            subskill: anchor.clone(),
            visible_focus: anchor,
            next_mode: TurnMode::Normal,
            next_stage: SessionStage::ColdRecall,
            failed_attempts: 0,
            scaffolds_used: 0,
            hint_turn: state.recent_hint_turn,
            surface: CommitSurface::Transition("Cold recall done.".into()),
        },
    );
    match first_target {
        Some(first) => {
            let mode = initial_mode_for_subskill(cx.work.subskills.get(&first), state.target_level);
            let mut header = header_from(&cx.eb.state);
            header.stage = SessionStage::FrontierClimb;
            header.visible_focus = Some(first.clone());
            header.turn_mode = mode;
            let view = prompt_view(header, format!("Frontier climb on `{first}`."), false);
            cx.eb.push(DomainEvent::StageAdvanced {
                next_stage: SessionStage::FrontierClimb,
                synthesis_items: Vec::new(),
                view: view.clone(),
            });
            cx.effects.push(Effect::UpdateUiSurface { view });
            cx.ask_tutor();
        }
        None => begin_synthesis(cx, None),
    }
    Ok(())
}

// ---- frontier climb (also PrereqCheck and repair detours) ----------------------------------

enum TurnTransition {
    Continue,
    SpawnPrereq(SubskillId),
    ReturnToOrigin(SubskillId),
    PushRepair {
        origin: SubskillId,
        repair: SubskillId,
        restore_level: MasteryLevel,
    },
    PopRepair {
        origin: SubskillId,
    },
    AdvanceFocus(SubskillId),
}

struct TurnResult {
    next_mode: TurnMode,
    next_failed: u8,
    next_scaffolds: u8,
    next_hint_turn: Option<TurnNumber>,
    transition: TurnTransition,
    allow_final_exam: bool,
}

fn frontier_turn(
    cx: &mut TurnCx<'_>,
    output: TutorTurnOutput,
    focus: SubskillId,
) -> Result<(), EngineError> {
    if cx.state.turn_mode == TurnMode::PrereqCheck {
        prereq_check_turn(cx, output, focus)
    } else {
        climb_turn(cx, output, focus)
    }
}

fn prereq_check_turn(
    cx: &mut TurnCx<'_>,
    output: TutorTurnOutput,
    focus: SubskillId,
) -> Result<(), EngineError> {
    let state = cx.state;
    let Some(subskill) = cx.work.subskills.get(&focus).cloned() else {
        return plain_commit(cx, output, focus);
    };
    let (verdict, confidence) = verdict_and_confidence(state, &output)?;
    let passed = verdict.verdict == VerdictKind::Correct;
    let (next_scaffolds, next_hint_turn, _) = scaffold_state(state, &output);

    let outcome = evaluate_single_turn(
        &subskill,
        &verdict,
        TurnMode::PrereqCheck,
        state.turn,
        confidence,
        state.failed_attempts,
        state.recent_hint_turn,
        cx.now,
    );
    cx.apply_outcome(&focus, &outcome);

    let (transition, allow_final_exam) = if passed {
        cx.fsrs(&focus, FsrsRating::Good);
        let t = match state.prereq_origin.clone() {
            Some(origin) => TurnTransition::ReturnToOrigin(origin),
            None => TurnTransition::Continue,
        };
        (t, true)
    } else {
        cx.fsrs(&focus, FsrsRating::Again);
        let t = match state.prereq_origin.clone() {
            Some(origin) if state.repair_stack.len() < MAX_REPAIR_DEPTH => {
                TurnTransition::PushRepair {
                    origin,
                    repair: focus.clone(),
                    restore_level: outcome.before_level,
                }
            }
            Some(origin) => TurnTransition::ReturnToOrigin(origin),
            None => TurnTransition::Continue,
        };
        (t, false)
    };

    finish_frontier_turn(
        cx,
        output,
        focus,
        TurnResult {
            next_mode: TurnMode::Normal,
            next_failed: outcome.failed_attempts,
            next_scaffolds,
            next_hint_turn,
            transition,
            allow_final_exam,
        },
    )
}

fn climb_turn(
    cx: &mut TurnCx<'_>,
    mut output: TutorTurnOutput,
    focus: SubskillId,
) -> Result<(), EngineError> {
    let state = cx.state;
    let Some(subskill) = cx.work.subskills.get(&focus).cloned() else {
        return plain_commit(cx, output, focus);
    };
    if let Some(verdict) = output.verdict.as_mut() {
        validate_suspected_prereq(verdict, &cx.work, &focus);
    }
    let (verdict, confidence) = verdict_and_confidence(state, &output)?;
    let (next_scaffolds, next_hint_turn, _) = scaffold_state(state, &output);

    let outcome = evaluate_mastery_step(
        &subskill,
        &verdict,
        state.turn_mode,
        state.turn,
        confidence,
        state.failed_attempts,
        state.recent_hint_turn,
        state.held_devils_advocate.as_ref(),
        cx.now,
    );
    let next_failed = outcome.failed_attempts;
    let next_mode = outcome.next_mode;

    if let Some(held) = outcome.hold_devils_advocate.clone() {
        cx.eb.push(DomainEvent::DevilsAdvocateHeld {
            subskill_id: focus.clone(),
            held_evidence: held,
            next_mode: TurnMode::DevilsAdvocate,
        });
    }
    if let Some(resolved) = outcome.devils_advocate_resolved {
        cx.eb.push(DomainEvent::DevilsAdvocateResolved {
            subskill_id: focus.clone(),
            passed: resolved,
            failed_attempts: next_failed,
            next_mode,
        });
    }
    cx.apply_outcome(&focus, &outcome);

    if outcome.hold_devils_advocate.is_none() {
        let assisted = matches!(
            state.turn_mode,
            TurnMode::MicroScaffold | TurnMode::JustTellMe
        ) || output
            .scaffold_markdown
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            || state.scaffolds_used_on_subskill > 0
            || within_hint_window(state.recent_hint_turn, state.turn);
        let unprompted = if outcome.devils_advocate_resolved == Some(true) {
            state
                .held_devils_advocate
                .as_ref()
                .is_none_or(|held| held.unprompted)
        } else {
            is_unprompted(state.turn_mode, state.recent_hint_turn, state.turn)
        };
        let rating = rating_for(verdict.verdict, confidence, unprompted, assisted);
        cx.fsrs(&focus, rating);
    }

    let transition = if let Some(prereq) = outcome.prereq_check_target {
        TurnTransition::SpawnPrereq(prereq)
    } else {
        let level_after = cx
            .work
            .subskills
            .get(&focus)
            .map_or(MasteryLevel::UNSEEN, |s| s.mastery_level);
        if let Some(frame) = state
            .repair_stack
            .last()
            .filter(|f| f.repair == focus && level_after >= f.restore_level)
        {
            TurnTransition::PopRepair {
                origin: frame.origin.clone(),
            }
        } else if state.stage == SessionStage::FrontierClimb && pacer::at_target(&cx.work, &focus) {
            let next_focus = if state.pacer.block > 0 {
                state
                    .pacer
                    .frontier_targets
                    .iter()
                    .find(|t| **t != focus && !pacer::at_target(&cx.work, t))
                    .cloned()
            } else {
                cx.work
                    .knowledge_frontier(&state.topic_id)
                    .into_iter()
                    .next()
            };
            match next_focus {
                Some(next) => TurnTransition::AdvanceFocus(next),
                None => TurnTransition::Continue,
            }
        } else {
            TurnTransition::Continue
        }
    };

    let allow_final_exam = !matches!(transition, TurnTransition::SpawnPrereq(_));
    finish_frontier_turn(
        cx,
        output,
        focus,
        TurnResult {
            next_mode,
            next_failed,
            next_scaffolds,
            next_hint_turn,
            transition,
            allow_final_exam,
        },
    )
}

fn finish_frontier_turn(
    cx: &mut TurnCx<'_>,
    output: TutorTurnOutput,
    focus: SubskillId,
    res: TurnResult,
) -> Result<(), EngineError> {
    let state = cx.state;
    if res.allow_final_exam && cx.work.all_topic_subskills_mastered(&state.topic_id) {
        cx.commit(
            state.turn,
            output,
            CommitPlan {
                subskill: focus.clone(),
                visible_focus: focus,
                next_mode: TurnMode::Normal,
                next_stage: state.stage,
                failed_attempts: 0,
                scaffolds_used: 0,
                hint_turn: res.next_hint_turn,
                surface: CommitSurface::Notice(
                    "All subskills reached target mastery. Preparing integrative final assessment..."
                        .into(),
                ),
            },
        );
        cx.effects.push(Effect::GenerateFinalExam {
            topic_id: state.topic_id.clone(),
            subskills: state.topic_subskills.clone(),
        });
        return Ok(());
    }

    let mode_for_origin = |origin: &SubskillId| {
        if state.stage == SessionStage::CompressedSynthesis {
            TurnMode::Normal
        } else {
            initial_mode_for_subskill(cx.work.subskills.get(origin), state.target_level)
        }
    };

    let (next_subskill, next_mode, next_failed, next_scaffolds, transition_text, stack_after) =
        match &res.transition {
            TurnTransition::Continue => (
                focus.clone(),
                res.next_mode,
                res.next_failed,
                res.next_scaffolds,
                None,
                state.repair_stack.len(),
            ),
            TurnTransition::SpawnPrereq(prereq) => (
                prereq.clone(),
                TurnMode::PrereqCheck,
                0,
                0,
                Some(format!("Checking a prerequisite: `{prereq}`.")),
                state.repair_stack.len(),
            ),
            TurnTransition::ReturnToOrigin(origin) => (
                origin.clone(),
                mode_for_origin(origin),
                0,
                0,
                Some(format!("Back to `{origin}`.")),
                state.repair_stack.len(),
            ),
            TurnTransition::PushRepair { .. } => (
                focus.clone(),
                res.next_mode,
                res.next_failed,
                res.next_scaffolds,
                None,
                state.repair_stack.len() + 1,
            ),
            TurnTransition::PopRepair { origin } => (
                origin.clone(),
                mode_for_origin(origin),
                0,
                0,
                Some(format!("Repair complete. Back to `{origin}`.")),
                state.repair_stack.len().saturating_sub(1),
            ),
            TurnTransition::AdvanceFocus(next_focus) => (
                next_focus.clone(),
                initial_mode_for_subskill(cx.work.subskills.get(next_focus), state.target_level),
                0,
                0,
                Some(format!("Moving on to `{next_focus}`.")),
                state.repair_stack.len(),
            ),
        };

    let settled = state.pacer.block > 0
        && state.stage == SessionStage::FrontierClimb
        && res.allow_final_exam
        && stack_after == 0
        && matches!(
            next_mode,
            TurnMode::Normal
                | TurnMode::MicroScaffold
                | TurnMode::EdgeCaseProbe
                | TurnMode::TeachBack
        );
    let budget_spent =
        state.pacer.frontier_turns_used.saturating_add(1) >= state.scheduler.frontier_turn_budget;
    let targets_done = !state.pacer.frontier_targets.is_empty()
        && state
            .pacer
            .frontier_targets
            .iter()
            .all(|t| pacer::at_target(&cx.work, t));
    let end_climb = settled && (budget_spent || targets_done);
    let worked = match &res.transition {
        TurnTransition::ReturnToOrigin(origin) | TurnTransition::PopRepair { origin } => {
            origin.clone()
        }
        _ => focus.clone(),
    };

    let mode_requires_opener = matches!(&res.transition, TurnTransition::Continue)
        && !end_climb
        && res.next_mode != state.turn_mode
        && matches!(
            res.next_mode,
            TurnMode::DevilsAdvocate
                | TurnMode::EdgeCaseProbe
                | TurnMode::TeachBack
                | TurnMode::MicroScaffold
        );
    let mode_opener = match res.next_mode {
        TurnMode::DevilsAdvocate => "Challenging your reasoning...",
        TurnMode::EdgeCaseProbe => "Checking an edge case...",
        TurnMode::TeachBack => "Time to teach it back...",
        TurnMode::MicroScaffold => "Starting with a foothold...",
        _ => "Preparing the next question...",
    };

    // Decide the authored surface before committing, against the pacer counters as they will be
    // after this turn's commit. That lets the committed view show a transition instead of a
    // throwaway tutor question the authored card will immediately replace.
    let (surprise_target, authored_pending) = if !end_climb
        && transition_text.is_none()
        && !mode_requires_opener
        && settled
        && next_mode == TurnMode::Normal
    {
        let (since_surprise, since_flaw, since_sandbox, since_excerpt) =
            projected_pacer_since(state);
        match pending_surprise_target(cx, &next_subskill, since_surprise) {
            Some(target) => (Some(target), None),
            None => (
                None,
                authored_surface_pending(
                    cx,
                    &next_subskill,
                    since_flaw,
                    since_sandbox,
                    since_excerpt,
                ),
            ),
        }
    } else {
        (None, None)
    };

    let surface = if end_climb {
        CommitSurface::Transition("Frontier climb done. Time to connect the pieces.".into())
    } else if let Some(text) = transition_text.clone() {
        CommitSurface::Transition(text)
    } else if mode_requires_opener {
        // The grading call answered under the old mode. Its question is stale, so the tutor owes
        // a fresh opener in the mode the engine just switched into.
        CommitSurface::Transition(mode_opener.into())
    } else if authored_pending.is_some() {
        // An authored card is about to replace this turn. Show only a transition so no throwaway
        // tutor question is ever displayed; the authored surface arrives next.
        CommitSurface::Transition("Preparing an exercise...".into())
    } else if next_mode == TurnMode::TeachBack {
        teach_back_surface(&cx.work, &next_subskill, &output.question)
    } else {
        CommitSurface::Tutor
    };
    let owes_opener = end_climb || transition_text.is_some() || mode_requires_opener;

    cx.commit(
        state.turn,
        output,
        CommitPlan {
            subskill: next_subskill.clone(),
            visible_focus: next_subskill.clone(),
            next_mode,
            next_stage: state.stage,
            failed_attempts: next_failed,
            scaffolds_used: next_scaffolds,
            hint_turn: res.next_hint_turn,
            surface,
        },
    );
    match res.transition {
        TurnTransition::PopRepair { origin } => {
            cx.eb.push(DomainEvent::RepairPopped { origin });
        }
        TurnTransition::PushRepair {
            origin,
            repair,
            restore_level,
        } => {
            cx.eb.push(DomainEvent::RepairPushed {
                origin,
                repair,
                restore_level,
            });
        }
        _ => {}
    }

    if end_climb {
        begin_synthesis(cx, Some(worked));
    } else if owes_opener {
        cx.ask_tutor();
    } else if settled && next_mode == TurnMode::Normal {
        if let Some(target) = surprise_target {
            // Stealth: the view stays put; only the tutor is told the real target and mode.
            let return_mode = cx.eb.state.turn_mode;
            cx.eb.push(DomainEvent::SurpriseReviewStarted {
                target,
                return_mode,
            });
            cx.ask_tutor();
        } else if let Some(surface) = authored_pending {
            emit_authored_surface(cx, surface, &next_subskill);
        }
    }
    Ok(())
}

/// Which code/prose-bearing authored surface the pacer will schedule next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthoredSurface {
    ExcerptInterrogation,
    FlawSpotter,
    SandboxExercise,
}

/// The pacer's turn counters as they will read after this assessed FrontierClimb commit. The
/// commit's own `TutorTurnCommitted` handle increments them, so every predicate below sees the
/// post-commit values exactly as the reducer's later schedule checks will.
fn projected_pacer_since(state: &SessionState) -> (u8, u8, u8, u8) {
    let p = &state.pacer;
    let ticks = p.block > 0
        && state.phase == TrackPhase::DeepStudySession
        && state.stage == SessionStage::FrontierClimb
        && state.surprise.is_none();
    if ticks {
        (
            p.turns_since_surprise.saturating_add(1),
            p.turns_since_flaw_spotter.saturating_add(1),
            p.turns_since_sandbox.saturating_add(1),
            p.turns_since_excerpt.saturating_add(1),
        )
    } else {
        (
            p.turns_since_surprise,
            p.turns_since_flaw_spotter,
            p.turns_since_sandbox,
            p.turns_since_excerpt,
        )
    }
}

/// The surprise target the schedule will pick after this turn, if any. Mirrors the old
/// `start_surprise_review` check against the projected turn counter without mutating.
fn pending_surprise_target(
    cx: &TurnCx<'_>,
    focus: &SubskillId,
    turns_since_surprise: u8,
) -> Option<SubskillId> {
    let cfg = &cx.state.scheduler;
    let topic = &cx.state.topic_id;
    let interval = pacer::surprise_interval(pacer::due_count(&cx.work, topic, cx.now, cfg), cfg);
    if cx.eb.state.surprise.is_some() || turns_since_surprise < interval {
        return None;
    }
    pacer::surprise_candidate(
        &cx.work,
        topic,
        &cx.state.pacer.frontier_targets,
        Some(focus),
        cx.now,
    )
}

/// Mirrors the excerpt → flaw → sandbox schedule order without mutating.
fn authored_surface_pending(
    cx: &TurnCx<'_>,
    focus: &SubskillId,
    turns_since_flaw_spotter: u8,
    turns_since_sandbox: u8,
    turns_since_excerpt: u8,
) -> Option<AuthoredSurface> {
    let level = cx
        .work
        .subskills
        .get(focus)
        .map_or(MasteryLevel::UNSEEN, |s| s.mastery_level);
    let allow_code = cx.state.allow_code_exercises;
    if pacer::excerpt_interrogation_due(
        !cx.state.source_ids.is_empty(),
        level,
        turns_since_excerpt,
        turns_since_flaw_spotter,
        turns_since_sandbox,
    ) {
        Some(AuthoredSurface::ExcerptInterrogation)
    } else if pacer::flaw_spotter_due(
        allow_code,
        level,
        turns_since_flaw_spotter,
        turns_since_sandbox,
        turns_since_excerpt,
    ) {
        Some(AuthoredSurface::FlawSpotter)
    } else if pacer::sandbox_exercise_due(
        allow_code,
        level,
        turns_since_sandbox,
        turns_since_flaw_spotter,
        turns_since_excerpt,
    ) {
        Some(AuthoredSurface::SandboxExercise)
    } else {
        None
    }
}

/// Emits the one authored effect the pre-commit decision chose. `authored_surface_pending`
/// already checked every due condition against the post-commit pacer projection, so this never
/// re-checks and cannot desync from the committed "Preparing an exercise..." transition.
fn emit_authored_surface(cx: &mut TurnCx<'_>, surface: AuthoredSurface, focus: &SubskillId) {
    match surface {
        AuthoredSurface::ExcerptInterrogation => {
            cx.effects.push(Effect::AuthorExcerptInterrogation {
                subskill_id: focus.clone(),
                source_ids: cx.state.source_ids.clone(),
                source_scopes: cx.state.source_scopes.clone(),
                difficulty: cx.state.difficulty,
            });
        }
        AuthoredSurface::FlawSpotter => {
            cx.effects.push(Effect::AuthorArtifact {
                subskill_id: focus.clone(),
                difficulty: cx.state.difficulty,
            });
        }
        AuthoredSurface::SandboxExercise => {
            cx.effects.push(Effect::AuthorSandboxExercise {
                subskill_id: focus.clone(),
                difficulty: cx.state.difficulty,
            });
        }
    }
}

// ---- surprise review ------------------------------------------------------------------------

/// The tutor's surprise question. It is shown under the unchanged banner.
fn surprise_question(cx: &mut TurnCx<'_>, output: TutorTurnOutput) -> Result<(), EngineError> {
    let state = cx.state;
    let banner = state
        .active_subskill
        .clone()
        .ok_or_else(|| EngineError::Replay("surprise review requires a banner focus".into()))?;
    cx.commit(
        state.turn,
        output,
        CommitPlan {
            subskill: banner.clone(),
            visible_focus: banner,
            next_mode: TurnMode::SurpriseReview,
            next_stage: state.stage,
            failed_attempts: state.failed_attempts,
            scaffolds_used: state.scaffolds_used_on_subskill,
            hint_turn: state.recent_hint_turn,
            surface: CommitSurface::Tutor,
        },
    );
    Ok(())
}

/// Grades the surprise answer. A pass is recorded and the learner silently returns to the
/// question they left. A fail demotes the target and moves focus and banner onto it as a repair.
fn surprise_verdict(cx: &mut TurnCx<'_>, output: TutorTurnOutput) -> Result<(), EngineError> {
    let state = cx.state;
    let surprise = state
        .surprise
        .clone()
        .ok_or_else(|| EngineError::Replay("surprise verdict without a surprise review".into()))?;
    let target = surprise.target.clone();
    let banner = state
        .active_subskill
        .clone()
        .ok_or_else(|| EngineError::Replay("surprise review requires a banner focus".into()))?;
    let (verdict, confidence) = verdict_and_confidence(state, &output)?;
    let passed = verdict.verdict == VerdictKind::Correct;

    let mut restore_level = None;
    if let Some(subskill) = cx.work.subskills.get(&target).cloned() {
        restore_level = Some(subskill.mastery_level);
        if passed {
            // Unprompted evidence at the target's current level, plus a Good review.
            let outcome = evaluate_single_turn(
                &subskill,
                &verdict,
                TurnMode::Normal,
                state.turn,
                confidence,
                0,
                None,
                cx.now,
            );
            cx.apply_outcome(&target, &outcome);
            cx.fsrs(&target, FsrsRating::Good);
        } else {
            cx.demote(&target);
            cx.fsrs(&target, FsrsRating::Again);
        }
    }

    let repair_level =
        restore_level.filter(|_| !passed && state.repair_stack.len() < MAX_REPAIR_DEPTH);
    if let Some(restore_level) = repair_level {
        // The banner moves to the target: the stealth ends.
        cx.commit(
            state.turn,
            output,
            CommitPlan {
                subskill: target.clone(),
                visible_focus: target.clone(),
                next_mode: surprise.return_mode,
                next_stage: state.stage,
                failed_attempts: 0,
                scaffolds_used: 0,
                hint_turn: state.recent_hint_turn,
                surface: CommitSurface::Tutor,
            },
        );
        cx.eb.push(DomainEvent::SurpriseReviewResolved {
            target: target.clone(),
            passed: false,
        });
        cx.eb.push(DomainEvent::RepairPushed {
            origin: banner,
            repair: target,
            restore_level,
        });
    } else {
        // Silent return to the view the learner left. A full repair stack also lands here: the
        // target is demoted but focus stays put.
        cx.commit(
            state.turn,
            output,
            CommitPlan {
                subskill: banner.clone(),
                visible_focus: banner,
                next_mode: TurnMode::SurpriseReview,
                next_stage: state.stage,
                failed_attempts: state.failed_attempts,
                scaffolds_used: state.scaffolds_used_on_subskill,
                hint_turn: state.recent_hint_turn,
                surface: CommitSurface::Resume(surprise.resume_view.surface.clone()),
            },
        );
        cx.eb
            .push(DomainEvent::SurpriseReviewResolved { target, passed });
    }
    Ok(())
}

/// `just_tell_me` during a surprise review. The learner sees an ordinary explanation turn on
/// the banner focus with `ForcedRetest` locked, while the hidden item is graded as a failed
/// surprise review: the same demotion, `Again` rating, and repair push as a wrong answer.
pub(super) fn just_tell_me_during_surprise(
    state: &SessionState,
    dag: &SkillDag,
    now: DateTime<Utc>,
    eb: &mut EventBuilder,
    effects: &mut Vec<Effect>,
) -> Result<(), EngineError> {
    let surprise = state.surprise.clone().ok_or_else(|| {
        EngineError::Replay("just_tell_me surprise path without a surprise review".into())
    })?;
    let banner = state
        .active_subskill
        .clone()
        .ok_or_else(|| EngineError::Replay("surprise review requires a banner focus".into()))?;

    let mut cx = TurnCx {
        state,
        now,
        eb,
        effects,
        work: dag.clone(),
    };
    let mut restore_level = None;
    if let Some(subskill) = cx.work.subskills.get(&surprise.target).cloned() {
        restore_level = Some(subskill.mastery_level);
        cx.demote(&surprise.target);
        cx.fsrs(&surprise.target, FsrsRating::Again);
    }

    // Keep the banner where the learner sees it; the repair is recorded for the engine.
    cx.eb.push(DomainEvent::SurpriseReviewResolved {
        target: surprise.target.clone(),
        passed: false,
    });
    if let Some(restore_level) = restore_level
        && cx.eb.state.repair_stack.len() < MAX_REPAIR_DEPTH
    {
        cx.eb.push(DomainEvent::RepairPushed {
            origin: banner.clone(),
            repair: surprise.target.clone(),
            restore_level,
        });
    }
    cx.eb.push(DomainEvent::JustTellMeInvoked {
        subskill_id: banner,
        next_mode: TurnMode::JustTellMe,
    });
    cx.effects.push(tutor_effect(&cx.eb.state, None, 0));
    Ok(())
}

// ---- compressed synthesis -------------------------------------------------------------------

/// A synthesis answer is one assessment of a multi-skill item. A pass credits every member Good.
/// A fail records Again on the lead and routes through attribution over the other members.
fn synthesis_turn(
    cx: &mut TurnCx<'_>,
    output: TutorTurnOutput,
    current: SubskillId,
) -> Result<(), EngineError> {
    let state = cx.state;
    let Some(group) = state.pacer.synthesis_queue.front().cloned() else {
        return plain_commit(cx, output, current);
    };
    let Some(lead) = group.first().cloned() else {
        return plain_commit(cx, output, current);
    };
    let (verdict, _) = verdict_and_confidence(state, &output)?;
    let cfg = state.scheduler.clone();

    let mut spawn: Option<SubskillId> = None;
    if verdict.verdict == VerdictKind::Correct {
        for member in pacer::schedule_order(&cx.work, &group) {
            cx.fsrs(&member, FsrsRating::Good);
        }
    } else {
        cx.fsrs(&lead, FsrsRating::Again);
        // A re-asked item that fails again is not routed away a second time.
        if !state.pacer.synthesis_retry {
            let others: Vec<SubskillId> = group.iter().skip(1).cloned().collect();
            let prereqs = cx
                .work
                .subskills
                .get(&lead)
                .map(|s| s.prerequisites.clone())
                .unwrap_or_default();
            spawn = verdict
                .suspected_weak_prereq
                .clone()
                .filter(|s| {
                    *s != lead
                        && cx.work.subskills.contains_key(s)
                        && (others.contains(s) || prereqs.contains(s))
                })
                .or_else(|| {
                    let candidates = (!others.is_empty()).then_some(others.as_slice());
                    nominate_weak_prereq(&cx.work, &lead, candidates, cx.now, &cfg)
                });
        }
    }

    if let Some(prereq) = spawn {
        // The failed item stays at the head of the queue and is re-asked after the detour.
        cx.commit(
            state.turn,
            output,
            CommitPlan {
                subskill: prereq.clone(),
                visible_focus: prereq.clone(),
                next_mode: TurnMode::PrereqCheck,
                next_stage: state.stage,
                failed_attempts: 0,
                scaffolds_used: 0,
                hint_turn: state.recent_hint_turn,
                surface: CommitSurface::Transition(format!("Checking a prerequisite: `{prereq}`.")),
            },
        );
        cx.ask_tutor();
        return Ok(());
    }

    match state
        .pacer
        .synthesis_queue
        .get(1)
        .and_then(|g| g.first())
        .cloned()
    {
        Some(next_lead) => {
            cx.commit(
                state.turn,
                output,
                CommitPlan {
                    subskill: next_lead.clone(),
                    visible_focus: next_lead.clone(),
                    next_mode: TurnMode::Normal,
                    next_stage: state.stage,
                    failed_attempts: 0,
                    scaffolds_used: 0,
                    hint_turn: state.recent_hint_turn,
                    surface: CommitSurface::Transition(format!(
                        "Next synthesis item: `{next_lead}`."
                    )),
                },
            );
            cx.ask_tutor();
        }
        None => {
            cx.commit(
                state.turn,
                output,
                CommitPlan {
                    subskill: lead.clone(),
                    visible_focus: lead,
                    next_mode: TurnMode::Normal,
                    next_stage: state.stage,
                    failed_attempts: 0,
                    scaffolds_used: 0,
                    hint_turn: state.recent_hint_turn,
                    surface: CommitSurface::Transition("Synthesis done.".into()),
                },
            );
            end_block(cx);
        }
    }
    Ok(())
}

/// Builds the synthesis items for the block and advances to CompressedSynthesis, or debriefs at
/// once when there is nothing to synthesize.
fn begin_synthesis(cx: &mut TurnCx<'_>, worked: Option<SubskillId>) {
    let pacer_state = &cx.eb.state.pacer;
    let other_target = pacer_state
        .frontier_targets
        .iter()
        .find(|t| Some(*t) != worked.as_ref())
        .cloned();
    let groups = pacer::synthesis_groups(
        &cx.work,
        worked.as_ref(),
        other_target.as_ref(),
        &pacer_state.cold_failures,
        cx.now,
        &cx.state.scheduler,
    );
    let Some(lead) = groups.first().and_then(|g| g.first()).cloned() else {
        end_block(cx);
        return;
    };
    let mut header = header_from(&cx.eb.state);
    header.stage = SessionStage::CompressedSynthesis;
    header.visible_focus = Some(lead);
    header.turn_mode = TurnMode::Normal;
    let view = prompt_view(
        header,
        format!(
            "Synthesis: connect {} item(s) from this block.",
            groups.len()
        ),
        true,
    );
    cx.eb.push(DomainEvent::StageAdvanced {
        next_stage: SessionStage::CompressedSynthesis,
        synthesis_items: groups,
        view: view.clone(),
    });
    cx.effects.push(Effect::UpdateUiSurface { view });
    cx.ask_tutor();
}

/// Closes the block with its debrief. The learner then starts the next block or ends the session.
fn end_block(cx: &mut TurnCx<'_>) {
    let debrief = pacer::block_debrief(&cx.eb.state.pacer);
    let mut header = header_from(&cx.eb.state);
    header.stage = SessionStage::Debrief;
    header.visible_focus = None;
    header.turn_mode = TurnMode::Normal;
    let view = ActiveWorkspaceView {
        header,
        surface: SemanticSurface::SessionDebriefSurface {
            debrief: debrief.clone(),
            track_completed: false,
        },
        last_feedback: None,
    };
    cx.eb.push(DomainEvent::BlockDebriefed {
        debrief,
        view: view.clone(),
    });
    cx.effects.push(Effect::UpdateUiSurface { view });
}
