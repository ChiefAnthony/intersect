use super::*;

// ---------------------------------------------------------------------------------------------
// Final assessment
// ---------------------------------------------------------------------------------------------

pub(super) fn handle_final_assessment_turn(
    state: &SessionState,
    dag: &SkillDag,
    output: TutorTurnOutput,
    now: DateTime<Utc>,
    eb: &mut EventBuilder,
    effects: &mut Vec<Effect>,
) -> Result<(), EngineError> {
    let idx = state.final_exam_index;
    let item = state
        .final_exam_items
        .get(idx)
        .ok_or_else(|| EngineError::Replay("final exam index out of bounds".into()))?;
    let passed = output
        .verdict
        .as_ref()
        .is_some_and(|v| v.verdict == VerdictKind::Correct);
    let missed = if passed {
        Vec::new()
    } else {
        item.target_subskills.clone()
    };

    eb.push(DomainEvent::FinalAssessmentItemScored {
        item_index: idx,
        passed,
        missed_subskills: missed.clone(),
    });
    // Each exam item is an unassisted recall of every skill it targets.
    if let (Some(verdict), Some(submission)) =
        (output.verdict.as_ref(), state.pending_submission.as_ref())
    {
        let rating = rating_for(verdict.verdict, submission.confidence_pct(), true, false);
        let mut work = dag.clone();
        for target in pacer::schedule_order(&work, &item.target_subskills) {
            let before = eb.events.len();
            record_fsrs_review(state, &work, &target, rating, now, eb, effects);
            // Later targets in the same item must see the reviews just recorded.
            for env in &eb.events[before..] {
                if let DomainEvent::FsrsUpdated {
                    subskill_id, after, ..
                } = &env.event
                    && let Some(sub) = work.subskills.get_mut(subskill_id)
                {
                    sub.fsrs = after.clone();
                }
            }
        }
    }

    let mut all_missed = state.final_exam_missed.clone();
    for s in missed {
        if !all_missed.contains(&s) {
            all_missed.push(s);
        }
    }

    let next_idx = idx.saturating_add(1);
    if let Some(next_item) = state.final_exam_items.get(next_idx) {
        let mut header = header_from(state);
        header.phase = TrackPhase::FinalAssessment;
        header.visible_focus = next_item.target_subskills.first().cloned();
        let view = prompt_view(header, next_item.prompt.clone(), true);
        eb.push(DomainEvent::TutorTurnCommitted {
            turn: state.turn,
            subskill_id: next_item.target_subskills.first().cloned(),
            output: Box::new(output),
            next_phase: TrackPhase::FinalAssessment,
            next_stage: state.stage,
            next_mode: TurnMode::Normal,
            failed_attempts: 0,
            scaffolds_used_on_subskill: 0,
            recent_hint_turn: state.recent_hint_turn,
            view: view.clone(),
            awaiting_opener: false,
        });
        effects.push(Effect::UpdateUiSurface { view });
        return Ok(());
    }

    // Final exam completed: either pass track or demote only missed subskills.
    if all_missed.is_empty() {
        let debrief = DebriefSummary {
            frontier_gains: state
                .topic_subskills
                .iter()
                .map(|s| format!("{s}: target reached"))
                .collect(),
            implicit_fire_refreshes: Vec::new(),
            newly_recorded_misconceptions: Vec::new(),
            summary_markdown: format!(
                "Completed mastery track `{}` at target level {}.",
                state.topic_title,
                state.target_level.label()
            ),
        };
        let mut header = header_from(state);
        header.phase = TrackPhase::Completed;
        header.stage = SessionStage::Debrief;
        let view = ActiveWorkspaceView {
            header,
            surface: SemanticSurface::SessionDebriefSurface {
                debrief: debrief.clone(),
                track_completed: true,
            },
            last_feedback: None,
        };
        eb.push(DomainEvent::TrackCompleted {
            debrief: debrief.clone(),
            view: view.clone(),
        });
        effects.push(Effect::PersistVaultMutation {
            mutation: VaultMutation::WriteSessionDebrief {
                session_id: state.session_id.clone(),
                debrief,
            },
        });
        effects.push(Effect::UpdateUiSurface { view });
    } else {
        for missed_id in &all_missed {
            if let Some(sub) = dag.subskills.get(missed_id) {
                let (before, after, cleared) = demote_subskill(sub);
                let seq = eb.push(DomainEvent::MasteryUpdated {
                    subskill_id: missed_id.clone(),
                    before_level: before,
                    after_level: after,
                    evidence_added: None,
                    evidence_cleared: cleared,
                });
                effects.push(Effect::PersistVaultMutation {
                    mutation: VaultMutation::ApplyMasteryUpdate {
                        session_id: state.session_id.clone(),
                        seq,
                        subskill_id: missed_id.clone(),
                        before_level: before,
                        after_level: after,
                        evidence_added: None,
                        evidence_cleared: cleared,
                    },
                });
            }
        }
        let repair_focus = all_missed[0].clone();
        let mut header = header_from(state);
        header.phase = TrackPhase::DeepStudySession;
        header.stage = SessionStage::FrontierClimb;
        header.visible_focus = Some(repair_focus.clone());
        header.turn_mode = TurnMode::Normal;
        let view = prompt_view(
            header,
            format!(
                "Final assessment missed {}. Returning to deep study to repair `{}`.",
                all_missed
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                repair_focus
            ),
            false,
        );
        eb.push(DomainEvent::TutorTurnCommitted {
            turn: state.turn,
            subskill_id: Some(repair_focus),
            output: Box::new(output),
            next_phase: TrackPhase::DeepStudySession,
            next_stage: SessionStage::FrontierClimb,
            next_mode: TurnMode::Normal,
            failed_attempts: 0,
            scaffolds_used_on_subskill: 0,
            recent_hint_turn: state.recent_hint_turn,
            view: view.clone(),
            awaiting_opener: true,
        });
        if state.pacer.block > 0 {
            eb.push(DomainEvent::StudyBlockStarted {
                block: state.pacer.block.saturating_add(1),
                cold_recall_queue: Vec::new(),
                frontier_targets: all_missed,
                view: view.clone(),
            });
        }
        effects.push(Effect::UpdateUiSurface { view });
        effects.push(tutor_effect(&eb.state, None, 0));
    }

    Ok(())
}
