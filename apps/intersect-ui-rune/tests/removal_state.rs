//! Delete and start over on the Study Desk, driven at the state level: the menu, the confirm
//! card, the requests it sends and how it reacts to the daemon's answers. The offline fixture
//! transport applies the operations, so the whole flow also runs without a daemon.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use intersect_domain::{SessionId, TopicId};
use intersect_protocol::{
    RemovalOperation, RemovalPreview, RemovalResult, RemovalTarget, RequestId, RpcError,
    SessionClosedParams,
};
use intersect_ui_rune::UiAppState;
use intersect_ui_rune::removal::{RemovalAction, RemovalItem, TopicKind};
use intersect_ui_rune::transport::fixture::{FixtureTransport, fixture_for_scene};
use intersect_ui_rune::transport::{
    ConnectionStatus, ResponseError, TransportError, TransportEvent, WorkspaceTransport,
};

#[derive(Debug, Clone, PartialEq)]
enum Sent {
    Preview(RemovalTarget),
    Remove(RemovalTarget),
    Other(&'static str),
}

struct Recorder {
    sent: Mutex<Vec<Sent>>,
    queue: Mutex<VecDeque<TransportEvent>>,
    next: AtomicU64,
}

impl Recorder {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            sent: Mutex::new(Vec::new()),
            queue: Mutex::new(VecDeque::new()),
            next: AtomicU64::new(1),
        })
    }
    fn id(&self) -> Result<RequestId, TransportError> {
        Ok(RequestId::Number(self.next.fetch_add(1, Ordering::Relaxed)))
    }
    fn push(&self, sent: Sent) -> Result<RequestId, TransportError> {
        self.sent.lock().unwrap().push(sent);
        self.id()
    }
    fn take(&self) -> Vec<Sent> {
        std::mem::take(&mut *self.sent.lock().unwrap())
    }
}

impl WorkspaceTransport for Recorder {
    fn dispatch(&self, _cmd: intersect_domain::Command) -> Result<RequestId, TransportError> {
        self.push(Sent::Other("dispatch"))
    }
    fn list_sessions(&self) -> Result<RequestId, TransportError> {
        self.push(Sent::Other("list_sessions"))
    }
    fn list_captures(&self) -> Result<RequestId, TransportError> {
        self.push(Sent::Other("list_captures"))
    }
    fn list_topics(&self) -> Result<RequestId, TransportError> {
        self.push(Sent::Other("list_topics"))
    }
    fn list_sources(&self) -> Result<RequestId, TransportError> {
        self.push(Sent::Other("list_sources"))
    }
    fn get_settings(&self) -> Result<RequestId, TransportError> {
        self.push(Sent::Other("get_settings"))
    }
    fn preview_removal(&self, target: RemovalTarget) -> Result<RequestId, TransportError> {
        self.push(Sent::Preview(target))
    }
    fn remove(&self, target: RemovalTarget) -> Result<RequestId, TransportError> {
        self.push(Sent::Remove(target))
    }
    fn try_recv(&self) -> Option<TransportEvent> {
        self.queue.lock().unwrap().pop_front()
    }
    fn set_waker(&self, _waker: rune::Waker) {}
    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Fixture
    }
}

fn topic_id(raw: &str) -> TopicId {
    TopicId::new(raw).unwrap()
}

fn book_item() -> RemovalItem {
    RemovalItem::Topic {
        topic_id: topic_id("distributed-systems"),
        title: "Distributed systems".into(),
        kind: TopicKind::Book,
    }
}

fn preview(operation: RemovalOperation, target: &str) -> RemovalPreview {
    RemovalPreview {
        operation,
        target: target.into(),
        title: "Distributed systems".into(),
        is_book: true,
        chapters: 3,
        skills: 4,
        shared_skills_kept: 0,
        sessions: 1,
        beliefs: 2,
        sources: 0,
        removable_sources: 1,
        blocked_by: Vec::new(),
    }
}

fn recording_state() -> (UiAppState, Arc<Recorder>) {
    let recorder = Recorder::new();
    let transport: Arc<dyn WorkspaceTransport> = recorder.clone();
    let state = UiAppState::new(transport);
    recorder.take();
    (state, recorder)
}

#[test]
fn the_row_menu_opens_and_closes_and_is_one_at_a_time() {
    let (mut state, _) = recording_state();
    state.open_row_menu(book_item());
    assert_eq!(state.removal.menu, Some(book_item()));
    state.open_row_menu(book_item());
    assert_eq!(
        state.removal.menu, None,
        "pressing the same row again closes it"
    );
    state.open_row_menu(book_item());
    state.close_row_menu();
    assert_eq!(state.removal.menu, None);
}

#[test]
fn asking_to_delete_opens_the_card_and_asks_the_daemon_to_count() {
    let (mut state, recorder) = recording_state();
    state.open_row_menu(book_item());
    state.ask_removal(book_item(), RemovalAction::Delete);
    assert!(state.removal.menu.is_none(), "the menu closes");
    let confirm = state.removal.confirm.as_ref().expect("the card opens");
    assert!(confirm.running && confirm.preview.is_none(), "counting");
    assert!(
        !confirm.can_confirm(),
        "nothing to confirm before the counts arrive"
    );
    assert_eq!(
        recorder.take(),
        vec![Sent::Preview(RemovalTarget::Topic {
            topic_id: topic_id("distributed-systems"),
            delete_sources: false,
        })]
    );
}

#[test]
fn start_over_asks_for_a_reset_and_only_topics_can_be_started_over() {
    let (mut state, recorder) = recording_state();
    state.ask_removal(book_item(), RemovalAction::StartOver);
    assert_eq!(
        recorder.take(),
        vec![Sent::Preview(RemovalTarget::ResetTopic {
            topic_id: topic_id("distributed-systems")
        })]
    );
    state.cancel_removal();
    assert!(state.removal.confirm.is_none());

    let session = RemovalItem::Session {
        session_id: SessionId::new("sess-1").unwrap(),
        title: "Raft".into(),
    };
    assert!(!session.can_start_over());
    state.ask_removal(session, RemovalAction::StartOver);
    assert!(
        state.removal.confirm.is_none(),
        "a session cannot be started over"
    );
    assert!(recorder.take().is_empty());
}

#[test]
fn the_daemons_counts_become_plain_words_and_the_button_names_its_action() {
    let (mut state, _) = recording_state();
    state.ask_removal(book_item(), RemovalAction::Delete);
    state.apply_transport_event(TransportEvent::RemovalPreviewed(preview(
        RemovalOperation::DeleteTopic,
        "distributed-systems",
    )));
    let confirm = state.removal.confirm.as_ref().unwrap();
    assert!(confirm.can_confirm());
    assert_eq!(
        confirm.item.card_title(confirm.action),
        "Delete book “Distributed systems”?"
    );
    assert_eq!(confirm.item.button_label(confirm.action), "Delete book");
    assert_eq!(
        confirm.lines(),
        vec![
            "This removes 3 chapters, 4 skills, 1 study session and 2 recorded misconceptions."
                .to_owned()
        ]
    );
    assert!(confirm.offers_sources(), "one source only this book uses");
}

#[test]
fn a_preview_for_something_else_is_ignored() {
    let (mut state, _) = recording_state();
    state.ask_removal(book_item(), RemovalAction::Delete);
    state.apply_transport_event(TransportEvent::RemovalPreviewed(preview(
        RemovalOperation::DeleteTopic,
        "another-topic",
    )));
    assert!(state.removal.confirm.as_ref().unwrap().preview.is_none());
}

#[test]
fn start_over_words_say_the_next_start_begins_with_a_diagnostic() {
    let (mut state, _) = recording_state();
    state.ask_removal(book_item(), RemovalAction::StartOver);
    state.apply_transport_event(TransportEvent::RemovalPreviewed(preview(
        RemovalOperation::ResetTopic,
        "distributed-systems",
    )));
    let confirm = state.removal.confirm.as_ref().unwrap();
    assert_eq!(confirm.item.button_label(confirm.action), "Start over");
    let lines = confirm.lines().join(" ");
    assert!(lines.contains("sets 4 skills back to new"), "{lines}");
    assert!(lines.contains("diagnostic"), "{lines}");
    assert!(
        !confirm.offers_sources(),
        "start over never removes sources"
    );
}

#[test]
fn the_button_sends_one_request_even_when_pressed_twice() {
    let (mut state, recorder) = recording_state();
    state.ask_removal(book_item(), RemovalAction::Delete);
    state.apply_transport_event(TransportEvent::RemovalPreviewed(preview(
        RemovalOperation::DeleteTopic,
        "distributed-systems",
    )));
    recorder.take();
    state.confirm_removal();
    state.confirm_removal();
    assert_eq!(
        recorder.take(),
        vec![Sent::Remove(RemovalTarget::Topic {
            topic_id: topic_id("distributed-systems"),
            delete_sources: false,
        })]
    );
    assert!(state.removal.confirm.as_ref().unwrap().running);
    state.cancel_removal();
    assert!(
        state.removal.confirm.is_some(),
        "the card stays while the daemon is removing"
    );
}

#[test]
fn the_source_checkbox_changes_the_request_and_the_words() {
    let (mut state, recorder) = recording_state();
    state.ask_removal(book_item(), RemovalAction::Delete);
    state.apply_transport_event(TransportEvent::RemovalPreviewed(preview(
        RemovalOperation::DeleteTopic,
        "distributed-systems",
    )));
    state.toggle_removal_sources();
    let lines = state.removal.confirm.as_ref().unwrap().lines().join(" ");
    assert!(lines.contains("and 1 source"), "{lines}");
    recorder.take();
    state.confirm_removal();
    assert_eq!(
        recorder.take(),
        vec![Sent::Remove(RemovalTarget::Topic {
            topic_id: topic_id("distributed-systems"),
            delete_sources: true,
        })]
    );
}

#[test]
fn a_refusal_shows_inline_and_the_card_can_be_tried_again_or_cancelled() {
    let (mut state, recorder) = recording_state();
    state.ask_removal(book_item(), RemovalAction::Delete);
    state.apply_transport_event(TransportEvent::RemovalPreviewed(preview(
        RemovalOperation::DeleteTopic,
        "distributed-systems",
    )));
    state.confirm_removal();
    state.apply_transport_event(TransportEvent::RemovalFailed(ResponseError::Typed(
        RpcError::Engine {
            message: "A study session for this is in the middle of a model call. Try again when it finishes.".into(),
        },
    )));
    let confirm = state.removal.confirm.as_ref().unwrap();
    assert!(!confirm.running);
    assert!(confirm.error.as_deref().unwrap().contains("model call"));
    assert!(
        confirm.can_confirm(),
        "pressing again is allowed after a refusal"
    );
    recorder.take();
    state.confirm_removal();
    assert_eq!(recorder.take().len(), 1);
    state.apply_transport_event(TransportEvent::RemovalFailed(ResponseError::Message(
        "nope".into(),
    )));
    state.cancel_removal();
    assert!(state.removal.confirm.is_none());
}

#[test]
fn a_blocked_source_cannot_be_deleted_and_names_its_tracks() {
    let (mut state, _) = recording_state();
    let item = RemovalItem::Source {
        source_id: intersect_domain::SourceId::new("notes").unwrap(),
        title: "Notes".into(),
    };
    state.ask_removal(item, RemovalAction::Delete);
    let mut blocked = preview(RemovalOperation::DeleteSource, "notes");
    blocked.blocked_by = vec![intersect_protocol::TopicRef {
        topic_id: topic_id("raft"),
        title: "Raft".into(),
    }];
    state.apply_transport_event(TransportEvent::RemovalPreviewed(blocked));
    let confirm = state.removal.confirm.as_ref().unwrap();
    assert!(!confirm.can_confirm());
    assert!(confirm.lines().join(" ").contains("“Raft”"));
}

#[test]
fn finishing_refreshes_the_lists_and_leaves_a_note() {
    let (mut state, recorder) = recording_state();
    state.ask_removal(book_item(), RemovalAction::Delete);
    state.apply_transport_event(TransportEvent::RemovalPreviewed(preview(
        RemovalOperation::DeleteTopic,
        "distributed-systems",
    )));
    state.confirm_removal();
    recorder.take();
    state.apply_transport_event(TransportEvent::RemovalDone(RemovalResult {
        preview: preview(RemovalOperation::DeleteTopic, "distributed-systems"),
        trash_path: "/vault/.trash/20261208T120000Z-distributed-systems".into(),
    }));
    assert!(state.removal.confirm.is_none());
    let notice = state.launcher.notice.as_deref().unwrap();
    assert!(notice.contains("Deleted “Distributed systems”"), "{notice}");
    assert!(notice.contains(".trash"), "{notice}");
    let sent = recorder.take();
    for list in [
        "list_sessions",
        "list_captures",
        "list_topics",
        "list_sources",
    ] {
        assert!(
            sent.contains(&Sent::Other(list)),
            "{list} not refreshed: {sent:?}"
        );
    }
}

#[test]
fn a_session_closed_under_the_open_view_returns_to_the_study_desk() {
    let (mut state, _) = recording_state();
    let session = SessionId::new("sess-00000001").unwrap();
    state.apply_transport_event(TransportEvent::SessionBound(
        intersect_protocol::SessionAccepted {
            session_id: session.clone(),
            view_seq: 1,
        },
    ));
    state.apply_transport_event(TransportEvent::ViewUpdated {
        view: fixture_for_scene("prompt_reason"),
        is_header_only: false,
        view_seq: 1,
    });
    assert!(!state.shows_launcher());
    state.apply_transport_event(TransportEvent::SessionClosed(SessionClosedParams {
        session_id: session,
        reason: "This track was deleted.".into(),
    }));
    assert!(state.shows_launcher());
    assert_eq!(state.bound_session, None);
    assert_eq!(
        state.launcher.notice.as_deref(),
        Some("This track was deleted.")
    );
}

#[test]
fn a_session_closed_elsewhere_only_refreshes_the_lists() {
    let (mut state, recorder) = recording_state();
    state.apply_transport_event(TransportEvent::SessionClosed(SessionClosedParams {
        session_id: SessionId::new("sess-other").unwrap(),
        reason: "x".into(),
    }));
    assert!(state.shows_launcher());
    assert!(recorder.take().contains(&Sent::Other("list_sessions")));
}

// ---- The offline fixture applies the operations ------------------------------------------

fn fixture_state() -> (UiAppState, Arc<FixtureTransport>) {
    let fixture = Arc::new(FixtureTransport::new("launcher_removal"));
    let transport: Arc<dyn WorkspaceTransport> = fixture.clone();
    let mut state = UiAppState::new(transport);
    state.set_scene("launcher_removal");
    pump(&mut state);
    (state, fixture)
}

fn pump(state: &mut UiAppState) {
    let transport = state.transport.clone();
    while let Some(event) = transport.try_recv() {
        state.apply_transport_event(event);
    }
}

fn titles(state: &UiAppState) -> Vec<String> {
    state
        .launcher
        .topics
        .iter()
        .map(|t| t.title.clone())
        .collect()
}

#[test]
fn the_fixture_deletes_a_book_with_its_chapters_and_source() {
    let (mut state, _fixture) = fixture_state();
    let before = titles(&state);
    assert!(before.contains(&"Distributed systems".to_owned()));
    let book = RemovalItem::Topic {
        topic_id: topic_id("distributed-systems"),
        title: "Distributed systems".into(),
        kind: TopicKind::Book,
    };
    state.ask_removal(book, RemovalAction::Delete);
    pump(&mut state);
    let confirm = state.removal.confirm.as_ref().expect("counted");
    let counted = confirm.preview.clone().expect("preview arrived");
    assert!(counted.is_book);
    assert_eq!(counted.chapters, 3);
    assert!(confirm.offers_sources());
    state.toggle_removal_sources();
    state.confirm_removal();
    pump(&mut state);
    assert!(
        state.removal.confirm.is_none(),
        "{:?}",
        state.removal.confirm
    );
    assert_eq!(titles(&state), vec!["Raft Consensus".to_owned()]);
    assert!(
        state
            .launcher
            .sources
            .iter()
            .all(|source| source.source_id.as_str() != "distributed-systems-handbook"),
        "the book's own source went with it"
    );
    assert!(
        state
            .launcher
            .sources
            .iter()
            .any(|source| source.source_id.as_str() == "raft-consensus-paper"),
        "another track's source stays"
    );
}

#[test]
fn the_fixture_starts_a_track_over_and_drops_its_session_but_keeps_the_track() {
    let (mut state, _fixture) = fixture_state();
    assert_eq!(state.launcher.sessions.len(), 2);
    let item = RemovalItem::Topic {
        topic_id: topic_id("raft-consensus"),
        title: "Raft Consensus".into(),
        kind: TopicKind::Track,
    };
    state.ask_removal(item, RemovalAction::StartOver);
    pump(&mut state);
    state.confirm_removal();
    pump(&mut state);
    assert!(titles(&state).contains(&"Raft Consensus".to_owned()));
    assert_eq!(
        state.launcher.sessions.len(),
        1,
        "its study session is cleared"
    );
}

#[test]
fn the_fixture_refuses_a_source_a_track_still_uses_and_deletes_a_capture() {
    let (mut state, _fixture) = fixture_state();
    let source = RemovalItem::Source {
        source_id: intersect_domain::SourceId::new("raft-consensus-paper").unwrap(),
        title: "Raft consensus paper".into(),
    };
    state.ask_removal(source, RemovalAction::Delete);
    pump(&mut state);
    let confirm = state.removal.confirm.as_ref().unwrap();
    assert!(!confirm.can_confirm(), "still used by Raft Consensus");
    state.cancel_removal();

    let capture = state.launcher.captures[0].clone();
    let item = RemovalItem::Capture {
        capture_id: capture.id.clone(),
        concept: capture.concept.clone(),
    };
    state.ask_removal(item, RemovalAction::Delete);
    pump(&mut state);
    state.confirm_removal();
    pump(&mut state);
    assert!(state.launcher.captures.iter().all(|c| c.id != capture.id));
}
