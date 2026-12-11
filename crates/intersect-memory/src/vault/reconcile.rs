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
        let path = self.session_events_path(session_id);
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(report),
            Err(e) => return Err(VaultError::Io { path, source: e }),
        };
        if !contains_subslice(&bytes, b"\"mastery_updated\"")
            && !contains_subslice(&bytes, b"\"fsrs_updated\"")
        {
            return Ok(report);
        }

        let mut offset = 0usize;
        while offset < bytes.len() {
            let line_start = offset;
            let (line_bytes, next_offset, is_last) =
                match bytes[offset..].iter().position(|&b| b == b'\n') {
                    Some(rel) => {
                        let end = offset + rel;
                        let after = end + 1;
                        (&bytes[offset..end], after, after >= bytes.len())
                    }
                    None => (&bytes[offset..], bytes.len(), true),
                };
            offset = next_offset;

            let trimmed = line_bytes.strip_suffix(b"\r").unwrap_or(line_bytes);
            if trimmed.is_empty() {
                continue;
            }
            if !contains_subslice(trimmed, b"\"mastery_updated\"")
                && !contains_subslice(trimmed, b"\"fsrs_updated\"")
            {
                continue;
            }

            let env: EventEnvelope = match std::str::from_utf8(trimmed)
                .map_err(|e| e.to_string())
                .and_then(|s| serde_json::from_str::<EventEnvelope>(s).map_err(|e| e.to_string()))
            {
                Ok(env) => env,
                Err(_) if is_last => break,
                Err(err) => {
                    return Err(VaultError::CorruptEventLog {
                        path,
                        reason: format!("mid-file parse error at byte {line_start}: {err}"),
                    });
                }
            };

            let subskill_id = match &env.event {
                DomainEvent::MasteryUpdated { subskill_id, .. }
                | DomainEvent::FsrsUpdated { subskill_id, .. } => subskill_id,
                _ => continue,
            };
            let sub = match self.load_subskill(subskill_id) {
                Ok(sub) => sub,
                Err(VaultError::Io { source, .. })
                    if source.kind() == std::io::ErrorKind::NotFound =>
                {
                    continue;
                }
                Err(err) => return Err(err),
            };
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
