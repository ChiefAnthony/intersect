use super::*;

pub(super) fn handle_diagnostic_turn(
    state: &SessionState,
    dag: &SkillDag,
    output: TutorTurnOutput,
    now: DateTime<Utc>,
    eb: &mut EventBuilder,
    effects: &mut Vec<Effect>,
) -> Result<(), EngineError> {
    let sub_id = state
        .active_subskill
        .clone()
        .or_else(|| state.topic_subskills.first().cloned())
        .ok_or_else(|| EngineError::Replay("diagnostic requires an active subskill".into()))?;

    // Opening diagnostic question (before any learner submission).
    if state.pending_submission.is_none() && state.diagnostic_completed_turns == 0 {
        let mut header = header_from(state);
        header.phase = TrackPhase::Diagnostic;
        header.visible_focus = Some(sub_id.clone());
        let view = prompt_view(header, output.question.clone(), true);
        eb.push(DomainEvent::TutorTurnCommitted {
            turn: state.turn,
            subskill_id: Some(sub_id),
            output: Box::new(output),
            next_phase: TrackPhase::Diagnostic,
            next_stage: SessionStage::FrontierClimb,
            next_mode: TurnMode::Normal,
            failed_attempts: 0,
            scaffolds_used_on_subskill: 0,
            recent_hint_turn: None,
            view: view.clone(),
            awaiting_opener: false,
        });
        effects.push(Effect::UpdateUiSurface { view });
        return Ok(());
    }

    let mut estimates = state.diagnostic_estimates.clone();
    let conf = state
        .pending_submission
        .as_ref()
        .map(|s| s.confidence_pct().as_u8())
        .unwrap_or(0);
    let est = match output.verdict.as_ref().map(|v| v.verdict) {
        Some(VerdictKind::Correct) if conf >= 80 => MasteryLevel::INDEPENDENT,
        Some(VerdictKind::Correct) => MasteryLevel::DEVELOPING,
        Some(VerdictKind::Partial) => MasteryLevel::NOVICE,
        _ => MasteryLevel::UNSEEN,
    };
    estimates.insert(sub_id.clone(), est);
    // Only an answer that shows some memory seeds FSRS; an unknown skill has nothing to schedule.
    if est > MasteryLevel::UNSEEN
        && let (Some(verdict), Some(submission)) =
            (output.verdict.as_ref(), state.pending_submission.as_ref())
    {
        let rating = rating_for(verdict.verdict, submission.confidence_pct(), true, false);
        let updates = schedule_outcome(dag, &sub_id, rating, now, &state.scheduler);
        eb.emit_fsrs(effects, updates);
    }

    let completed = state.diagnostic_completed_turns.saturating_add(1);
    let done = completed >= state.diagnostic_target_turns;
    let next_phase = if done {
        TrackPhase::PlacementReview
    } else {
        TrackPhase::Diagnostic
    };

    let next_subskill = if !done && !state.topic_subskills.is_empty() {
        Some(state.topic_subskills[(completed as usize) % state.topic_subskills.len()].clone())
    } else {
        Some(sub_id.clone())
    };

    let view = if done {
        let mut temp_state = state.clone();
        temp_state.phase = TrackPhase::PlacementReview;
        temp_state.diagnostic_estimates = estimates.clone();
        let seeded_dag = dag_with_diagnostic_estimates(dag, &estimates);
        let proposed = seeded_dag
            .knowledge_frontier(&state.topic_id)
            .into_iter()
            .next()
            .or_else(|| state.topic_subskills.first().cloned());
        build_skill_map_view(&temp_state, &seeded_dag, proposed, true, now)
    } else {
        let mut header = header_from(state);
        header.phase = TrackPhase::Diagnostic;
        header.visible_focus = next_subskill.clone();
        prompt_view(header, output.question.clone(), true)
    };

    eb.push(DomainEvent::DiagnosticTurnRecorded {
        turn: state.turn,
        subskill_id: sub_id,
        completed_diagnostic_turns: completed,
        estimates,
        next_phase,
        view: view.clone(),
    });
    eb.push(DomainEvent::TutorTurnCommitted {
        turn: state.turn,
        subskill_id: next_subskill,
        output: Box::new(output),
        next_phase,
        next_stage: SessionStage::FrontierClimb,
        next_mode: TurnMode::Normal,
        failed_attempts: 0,
        scaffolds_used_on_subskill: 0,
        recent_hint_turn: None,
        view: view.clone(),
        awaiting_opener: false,
    });
    effects.push(Effect::UpdateUiSurface { view });
    Ok(())
}
