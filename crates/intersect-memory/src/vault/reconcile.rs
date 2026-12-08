use super::*;

impl VaultStore {
    /// Reconciles all session logs against subskill Markdown files on vault open,
    /// healing any crash between `.events.jsonl` fsync and `.md` atomic write.
    pub fn reconcile_all_sessions(&self) -> Result<ReconcileReport, VaultError> {
        let mut report = ReconcileReport::default();
        for session_id in self.list_session_ids()? {
            let sub_report = self.reconcile_session(&session_id)?;
            report.reapplied += sub_report.reapplied;
            report.conflicts.extend(sub_report.conflicts);
        }
        Ok(report)
    }

    pub fn reconcile_session(&self, session_id: &SessionId) -> Result<ReconcileReport, VaultError> {
        let mut report = ReconcileReport::default();
        let events = self.load_session_events(session_id)?;
        for env in &events {
            let subskill_id = match &env.event {
                DomainEvent::MasteryUpdated { subskill_id, .. }
                | DomainEvent::FsrsUpdated { subskill_id, .. } => subskill_id,
                _ => continue,
            };
            if !self.subskill_path(subskill_id).exists() {
                continue;
            }
            let sub = self.load_subskill(subskill_id)?;
            if sub
                .last_applied_events
                .get(session_id)
                .is_some_and(|applied| *applied >= env.seq)
            {
                continue;
            }
            let outcome = match &env.event {
                DomainEvent::MasteryUpdated {
                    before_level,
                    after_level,
                    evidence_added,
                    evidence_cleared,
                    ..
                } => self.apply_mastery_update_idempotent(
                    session_id,
                    env.seq,
                    subskill_id,
                    *before_level,
                    *after_level,
                    evidence_added.as_ref(),
                    *evidence_cleared,
                )?,
                DomainEvent::FsrsUpdated { before, after, .. } => self
                    .apply_fsrs_update_idempotent(
                        session_id,
                        env.seq,
                        subskill_id,
                        before,
                        after,
                    )?,
                _ => continue,
            };
            match outcome {
                Some(conflict) => report.conflicts.push(conflict),
                None => report.reapplied += 1,
            }
        }
        Ok(report)
    }
}
