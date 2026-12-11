use super::*;

#[derive(Deserialize)]
struct ReconcileProbe<'a> {
    seq: EventSeq,
    #[serde(borrow)]
    event: ReconcileEventProbe<'a>,
}

#[derive(Deserialize)]
struct ReconcileEventProbe<'a> {
    #[serde(default)]
    subskill_id: Option<&'a str>,
}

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
        let key = path.file_name().map(OsString::from);
        let session_stamp = FileStamp::of_path(&path);
        let subskills_dir_stamp = FileStamp::of_path(&self.subskills_dir());
        if let (Some(key), Some(st)) = (&key, session_stamp)
            && self.watcher_attached.load(Ordering::Acquire)
            && let Ok(cache) = self.dag_cache.read()
            && cache
                .reconciled_clean
                .get(key)
                .is_some_and(|(s, d)| *s == st && *d == subskills_dir_stamp)
        {
            return Ok(report);
        }

        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(report),
            Err(e) => return Err(VaultError::Io { path, source: e }),
        };
        if !contains_subslice(&bytes, b"\"mastery_updated\"")
            && !contains_subslice(&bytes, b"\"fsrs_updated\"")
        {
            if let (Some(key), Some(st)) = (key, session_stamp)
                && let Ok(mut cache) = self.dag_cache.write()
            {
                cache
                    .reconciled_clean
                    .insert(key, (st, subskills_dir_stamp));
            }
            return Ok(report);
        }

        // Cache loaded subskill watermarks across lines in this session so already-applied
        // mutations avoid both repeated `load_subskill` calls and full `EventEnvelope` parsing.
        let mut applied_cache: HashMap<String, Option<EventSeq>> = HashMap::new();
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

            let Ok(line_str) = std::str::from_utf8(trimmed) else {
                if is_last {
                    break;
                }
                return Err(VaultError::CorruptEventLog {
                    path,
                    reason: format!("mid-file utf-8 error at byte {line_start}"),
                });
            };

            if let Ok(probe) = serde_json::from_str::<ReconcileProbe<'_>>(line_str)
                && let Some(sub_str) = probe.event.subskill_id
            {
                let applied = if let Some(cached) = applied_cache.get(sub_str) {
                    *cached
                } else if let Ok(sub_id) = SubskillId::new(sub_str) {
                    let val = match self.load_subskill(&sub_id) {
                        Ok(sub) => Some(
                            sub.last_applied_events
                                .get(session_id)
                                .copied()
                                .unwrap_or_else(|| EventSeq::new(0)),
                        ),
                        Err(VaultError::Io { source, .. })
                            if source.kind() == std::io::ErrorKind::NotFound =>
                        {
                            None
                        }
                        Err(err) => return Err(err),
                    };
                    applied_cache.insert(sub_str.to_owned(), val);
                    val
                } else {
                    None
                };
                match applied {
                    None => continue,
                    Some(max_seq) if max_seq >= probe.seq => continue,
                    Some(_) => {}
                }
            }

            let env: EventEnvelope = match serde_json::from_str::<EventEnvelope>(line_str) {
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
                applied_cache.insert(subskill_id.as_str().to_owned(), Some(env.seq));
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
            applied_cache.insert(subskill_id.as_str().to_owned(), Some(env.seq));
            match outcome {
                Some(conflict) => report.conflicts.push(conflict),
                None => report.reapplied += 1,
            }
        }

        if report.reapplied == 0
            && report.conflicts.is_empty()
            && let (Some(key), Some(st)) = (key, session_stamp)
            && let Ok(mut cache) = self.dag_cache.write()
        {
            cache
                .reconciled_clean
                .insert(key, (st, subskills_dir_stamp));
        }
        Ok(report)
    }
}
