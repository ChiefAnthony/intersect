//! The seam the CLI input loops use to drive either a study or a review session.

use intersect_domain::{ActiveWorkspaceView, CaptureItem, Command, SessionId, TrackPhase};

use crate::review::ReviewRuntime;
use crate::runtime::{RuntimeError, SessionRuntime};

/// What the input loops need from a running session, study or review.
///
/// The async methods are a local seam between the CLI loops and the two runtimes, not a
/// public extension point, so the `async_fn_in_trait` lint is intentionally allowed.
#[allow(async_fn_in_trait)]
pub trait Driver {
    fn session_id(&self) -> &SessionId;
    fn view(&self) -> &ActiveWorkspaceView;
    fn finished(&self) -> bool;
    fn pending_captures(&self) -> Vec<CaptureItem>;
    async fn dispatch(&mut self, cmd: Command) -> Result<(), RuntimeError>;
    async fn retry(&mut self) -> Result<(), RuntimeError>;
    /// A step is still owed by the tutor, so `retry` has something to do.
    fn tutor_owed(&self) -> bool;
}

impl Driver for SessionRuntime {
    fn session_id(&self) -> &SessionId {
        SessionRuntime::session_id(self)
    }
    fn view(&self) -> &ActiveWorkspaceView {
        self.active_view()
    }
    fn finished(&self) -> bool {
        self.state().phase == TrackPhase::Completed
    }
    fn pending_captures(&self) -> Vec<CaptureItem> {
        SessionRuntime::pending_captures(self).unwrap_or_default()
    }
    async fn dispatch(&mut self, cmd: Command) -> Result<(), RuntimeError> {
        SessionRuntime::dispatch(self, cmd).await.map(|_| ())
    }
    async fn retry(&mut self) -> Result<(), RuntimeError> {
        self.retry_pending().await
    }
    fn tutor_owed(&self) -> bool {
        self.state().awaiting_tutor_turn || self.state().pending_submission.is_some()
    }
}

impl Driver for ReviewRuntime {
    fn session_id(&self) -> &SessionId {
        ReviewRuntime::session_id(self)
    }
    fn view(&self) -> &ActiveWorkspaceView {
        self.active_view()
    }
    fn finished(&self) -> bool {
        self.is_complete()
    }
    fn pending_captures(&self) -> Vec<CaptureItem> {
        ReviewRuntime::pending_captures(self).unwrap_or_default()
    }
    async fn dispatch(&mut self, cmd: Command) -> Result<(), RuntimeError> {
        ReviewRuntime::dispatch(self, cmd).await.map(|_| ())
    }
    async fn retry(&mut self) -> Result<(), RuntimeError> {
        self.retry_pending().await
    }
    fn tutor_owed(&self) -> bool {
        self.state().awaiting_tutor_turn || self.state().pending_submission.is_some()
    }
}
