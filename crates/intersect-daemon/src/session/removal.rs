//! Delete and start over: previews, closing the sessions in the way, and the recoverable move
//! of files into the vault's trash. The vault crate decides what changes; this module only
//! makes the running daemon safe to change underneath.

use std::sync::Arc;
use std::time::Duration;

use intersect_domain::{DomainEvent, SubskillId};
use intersect_memory::{
    RemovalOperation as MemOperation, RemovalPreview as MemPreview, RemovalTarget as MemTarget,
    SqliteIndex, VaultError,
};
use intersect_protocol::{
    PreviewRemovalParams, RemovalOperation, RemovalPreview, RemovalResult, RemovalTarget, RpcError,
    SessionClosedParams, TopicRef,
};
use tokio::sync::oneshot;

use super::{ActorCommand, DaemonHandle, SessionEvent, SessionHandle, SessionKind};
use crate::beliefs::DRAIN_TIMEOUT;

/// How long a removal waits for an extraction already in flight before relying on the
/// worker's own checks.
const BELIEF_FLUSH_TIMEOUT: Duration = Duration::from_secs(60);

fn to_memory_target(target: &RemovalTarget) -> MemTarget {
    match target {
        RemovalTarget::Topic {
            topic_id,
            delete_sources,
        } => MemTarget::DeleteTopic {
            topic_id: topic_id.clone(),
            delete_sources: *delete_sources,
        },
        RemovalTarget::ResetTopic { topic_id } => MemTarget::ResetTopic {
            topic_id: topic_id.clone(),
        },
        RemovalTarget::Session { session_id } => MemTarget::DeleteSession {
            session_id: session_id.clone(),
        },
        RemovalTarget::Source { source_id } => MemTarget::DeleteSource {
            source_id: source_id.clone(),
        },
        RemovalTarget::Capture { capture_id } => MemTarget::DeleteCapture {
            capture_id: capture_id.clone(),
        },
    }
}

fn wire_preview(preview: &MemPreview) -> RemovalPreview {
    RemovalPreview {
        operation: match preview.operation {
            MemOperation::DeleteTopic => RemovalOperation::DeleteTopic,
            MemOperation::ResetTopic => RemovalOperation::ResetTopic,
            MemOperation::DeleteSession => RemovalOperation::DeleteSession,
            MemOperation::DeleteSource => RemovalOperation::DeleteSource,
            MemOperation::DeleteCapture => RemovalOperation::DeleteCapture,
        },
        target: preview.target.clone(),
        title: preview.title.clone(),
        is_book: preview.is_book,
        chapters: preview.chapters,
        skills: preview.skills,
        shared_skills_kept: preview.shared_skills_kept,
        sessions: preview.sessions,
        beliefs: preview.beliefs,
        sources: preview.sources,
        removable_sources: preview.removable_sources,
        blocked_by: preview
            .blocked_by
            .iter()
            .map(|t| TopicRef {
                topic_id: t.topic_id.clone(),
                title: t.title.clone(),
            })
            .collect(),
    }
}

fn map_removal_error(err: VaultError) -> RpcError {
    match err {
        VaultError::TopicNotFound(id) => RpcError::NotFound {
            what: format!("topic {id}"),
        },
        VaultError::SessionNotFound(id) => RpcError::NotFound {
            what: format!("session {id}"),
        },
        VaultError::CaptureNotFound(id) => RpcError::NotFound {
            what: format!("capture {id}"),
        },
        VaultError::SourceNotFound(id) => RpcError::NotFound {
            what: format!("source {id}"),
        },
        VaultError::SourceInUse { topics, .. } => RpcError::Engine {
            message: format!(
                "This source is still used by {}. Delete those first, or start over without it.",
                topics.join(", ")
            ),
        },
        VaultError::SessionLocked(id) => RpcError::Engine {
            message: format!("Session {id} is open somewhere else. Close it there first."),
        },
        VaultError::RemovalRefused(message) => RpcError::Engine { message },
        other => RpcError::Internal {
            message: other.to_string(),
        },
    }
}

impl DaemonHandle {
    /// What deleting or starting over would change, counted by the same plan that runs it.
    pub fn preview_removal(
        &self,
        params: PreviewRemovalParams,
    ) -> Result<RemovalPreview, RpcError> {
        let preview = self
            .inner
            .vault
            .preview_removal(&to_memory_target(&params.target))
            .map_err(map_removal_error)?;
        Ok(wire_preview(&preview))
    }

    /// Open sessions a removal has to close: the study sessions it deletes, plus any open
    /// review whose queue holds a skill it deletes or resets.
    fn sessions_in_the_way(&self, preview: &MemPreview) -> Vec<Arc<SessionHandle>> {
        let open: Vec<Arc<SessionHandle>> = self
            .inner
            .sessions
            .lock()
            .map(|sessions| sessions.values().cloned().collect())
            .unwrap_or_default();
        open.into_iter()
            .filter(|handle| {
                if preview.session_ids.contains(&handle.id) {
                    return true;
                }
                handle.kind == SessionKind::Review
                    && self
                        .review_queue(&handle.id)
                        .iter()
                        .any(|skill| preview.skill_ids.contains(skill))
            })
            .collect()
    }

    fn review_queue(&self, id: &intersect_domain::SessionId) -> Vec<SubskillId> {
        let Ok(events) = self.inner.vault.load_session_events(id) else {
            return Vec::new();
        };
        match events.first().map(|envelope| &envelope.event) {
            Some(DomainEvent::ReviewSessionStarted { queue, .. }) => queue.clone(),
            _ => Vec::new(),
        }
    }

    /// Stops one session actor, releases its lock, unbinds its clients and tells them why.
    async fn close_session(&self, handle: &Arc<SessionHandle>, reason: &str) {
        if let Ok(mut sessions) = self.inner.sessions.lock() {
            sessions.remove(&handle.id);
        }
        if let Ok(mut bindings) = self.inner.bindings.lock() {
            bindings.retain(|_, bound| bound != &handle.id);
        }
        let _ = handle
            .broadcast
            .send(SessionEvent::Closed(SessionClosedParams {
                session_id: handle.id.clone(),
                reason: reason.to_owned(),
            }));
        let (reply, done) = oneshot::channel();
        if handle.tx.send(ActorCommand::Shutdown { reply }).is_ok() {
            let _ = tokio::time::timeout(DRAIN_TIMEOUT, done).await;
        }
        let task = handle.task.lock().ok().and_then(|mut task| task.take());
        if let Some(task) = task {
            let abort = task.abort_handle();
            if tokio::time::timeout(DRAIN_TIMEOUT, task).await.is_err() {
                abort.abort();
            }
        }
    }

    pub(super) async fn remove(&self, target: RemovalTarget) -> Result<RemovalResult, RpcError> {
        // One removal at a time: each reads the vault, closes sessions, then rewrites files.
        let _gate = self.inner.removal_gate.lock().await;
        let memory_target = to_memory_target(&target);
        let preview = self
            .inner
            .vault
            .preview_removal(&memory_target)
            .map_err(map_removal_error)?;
        if matches!(memory_target, MemTarget::DeleteSource { .. }) && !preview.blocked_by.is_empty()
        {
            let names: Vec<String> = preview
                .blocked_by
                .iter()
                .map(|t| format!("{} ({})", t.title, t.topic_id))
                .collect();
            return Err(map_removal_error(VaultError::SourceInUse {
                source_id: intersect_domain::SourceId::new(preview.target.clone()).map_err(
                    |err| RpcError::Internal {
                        message: err.to_string(),
                    },
                )?,
                topics: names,
            }));
        }

        let in_the_way = self.sessions_in_the_way(&preview);
        for handle in &in_the_way {
            let busy = handle
                .shared
                .lock()
                .map(|shared| shared.busy)
                .unwrap_or(true);
            if busy {
                return Err(RpcError::Engine {
                    message: "A study session for this is in the middle of a model call. \
                              Try again when it finishes."
                        .into(),
                });
            }
        }
        let reason = match preview.operation {
            MemOperation::ResetTopic => "This track was started over.",
            MemOperation::DeleteSession => "This session was deleted.",
            _ => "This track was deleted.",
        };
        let mut revoked: Vec<_> = preview.session_ids.clone();
        for handle in &in_the_way {
            revoked.push(handle.id.clone());
            self.close_session(handle, reason).await;
        }
        // Late belief results about these sessions are dropped; one already being written
        // finishes first so the removal below sweeps it up.
        self.inner.beliefs.revoke_sessions(revoked);
        let _ = tokio::time::timeout(BELIEF_FLUSH_TIMEOUT, self.inner.beliefs.flush()).await;

        let vault = self.inner.vault.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            let outcome = vault.apply_removal(&memory_target)?;
            let mut index = SqliteIndex::open_or_rebuild(&vault).map_err(|err| {
                VaultError::RemovalRefused(format!(
                    "Removed, but the search index could not be updated: {err}. \
                     Rebuild the index to refresh it."
                ))
            })?;
            index.apply_removal(&vault, &outcome).map_err(|err| {
                VaultError::RemovalRefused(format!(
                    "Removed, but the search index could not be updated: {err}. \
                     Rebuild the index to refresh it."
                ))
            })?;
            Ok::<_, VaultError>(outcome)
        })
        .await
        .map_err(|err| RpcError::Internal {
            message: err.to_string(),
        })?
        .map_err(map_removal_error)?;
        Ok(RemovalResult {
            preview: wire_preview(&outcome.preview),
            trash_path: outcome.trash_path.to_string_lossy().into_owned(),
        })
    }
}
