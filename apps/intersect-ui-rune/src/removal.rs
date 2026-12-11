//! Delete and start over on the Study Desk. The daemon decides what a removal changes and
//! counts it (`preview_removal`); this module keeps the open row menu and the confirm card,
//! asks the daemon, and puts its numbers into plain words. It never works out a count itself.

use intersect_domain::{CaptureId, SessionId, SourceId, TopicId};
use intersect_protocol::{RemovalOperation, RemovalPreview, RemovalResult, RemovalTarget};

use crate::app::UiAppState;
use crate::settings::error_text;
use crate::transport::ResponseError;

/// What a topic row is, for the words on its menu and confirm card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopicKind {
    Track,
    Book,
    Chapter,
}

impl TopicKind {
    pub fn noun(self) -> &'static str {
        match self {
            Self::Track => "track",
            Self::Book => "book",
            Self::Chapter => "chapter",
        }
    }
}

/// Something on the Study Desk that has a "…" menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemovalItem {
    Topic {
        topic_id: TopicId,
        title: String,
        kind: TopicKind,
    },
    Session {
        session_id: SessionId,
        title: String,
    },
    Source {
        source_id: SourceId,
        title: String,
    },
    Capture {
        capture_id: CaptureId,
        concept: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemovalAction {
    Delete,
    StartOver,
}

impl RemovalItem {
    /// A stable key fragment for the row's menu elements.
    pub fn key(&self) -> String {
        match self {
            Self::Topic { topic_id, .. } => format!("topic-{topic_id}"),
            Self::Session { session_id, .. } => format!("session-{session_id}"),
            Self::Source { source_id, .. } => format!("source-{source_id}"),
            Self::Capture { capture_id, .. } => format!("capture-{capture_id}"),
        }
    }

    /// The id the daemon echoes back as a preview's `target`.
    pub fn id(&self) -> String {
        match self {
            Self::Topic { topic_id, .. } => topic_id.to_string(),
            Self::Session { session_id, .. } => session_id.to_string(),
            Self::Source { source_id, .. } => source_id.to_string(),
            Self::Capture { capture_id, .. } => capture_id.to_string(),
        }
    }

    /// The name shown on the confirm card.
    pub fn name(&self) -> &str {
        match self {
            Self::Topic { title, .. }
            | Self::Session { title, .. }
            | Self::Source { title, .. } => title,
            Self::Capture { concept, .. } => concept,
        }
    }

    /// Only tracks, books and chapters can be started over.
    pub fn can_start_over(&self) -> bool {
        matches!(self, Self::Topic { .. })
    }

    /// The daemon request for `action` on this item.
    pub fn target(&self, action: RemovalAction, also_sources: bool) -> RemovalTarget {
        match (self, action) {
            (Self::Topic { topic_id, .. }, RemovalAction::StartOver) => RemovalTarget::ResetTopic {
                topic_id: topic_id.clone(),
            },
            (Self::Topic { topic_id, .. }, RemovalAction::Delete) => RemovalTarget::Topic {
                topic_id: topic_id.clone(),
                delete_sources: also_sources,
            },
            (Self::Session { session_id, .. }, _) => RemovalTarget::Session {
                session_id: session_id.clone(),
            },
            (Self::Source { source_id, .. }, _) => RemovalTarget::Source {
                source_id: source_id.clone(),
            },
            (Self::Capture { capture_id, .. }, _) => RemovalTarget::Capture {
                capture_id: capture_id.clone(),
            },
        }
    }

    /// "Delete track", "Start over", "Delete session": the confirm button names its action.
    pub fn button_label(&self, action: RemovalAction) -> String {
        match (self, action) {
            (_, RemovalAction::StartOver) => "Start over".to_owned(),
            (Self::Topic { kind, .. }, _) => format!("Delete {}", kind.noun()),
            (Self::Session { .. }, _) => "Delete session".to_owned(),
            (Self::Source { .. }, _) => "Delete source".to_owned(),
            (Self::Capture { .. }, _) => "Delete capture".to_owned(),
        }
    }

    pub fn card_title(&self, action: RemovalAction) -> String {
        match (self, action) {
            (Self::Topic { title, .. }, RemovalAction::StartOver) => {
                format!("Start “{title}” over?")
            }
            (Self::Topic { title, kind, .. }, _) => {
                format!("Delete {} “{title}”?", kind.noun())
            }
            (Self::Session { title, .. }, _) => format!("Delete the session on “{title}”?"),
            (Self::Source { title, .. }, _) => format!("Delete source “{title}”?"),
            (Self::Capture { concept, .. }, _) => format!("Delete captured concept “{concept}”?"),
        }
    }

    /// The accessible name of the row's "…" button.
    pub fn menu_label(&self) -> String {
        format!("More actions for {}", self.name())
    }
}

/// The confirm card: the item, the daemon's counts once they arrive, and the request state.
#[derive(Debug, Clone, PartialEq)]
pub struct RemovalConfirm {
    pub item: RemovalItem,
    /// What else this could start over instead: a chapter and then its book. Empty when there
    /// is no choice.
    pub scopes: Vec<RemovalItem>,
    pub action: RemovalAction,
    /// `None` until the daemon has counted what would change.
    pub preview: Option<RemovalPreview>,
    pub also_sources: bool,
    /// The daemon is working: counting, or removing.
    pub running: bool,
    pub error: Option<String>,
}

impl RemovalConfirm {
    /// The delete button can be pressed: counted, not already running, not blocked.
    pub fn can_confirm(&self) -> bool {
        !self.running
            && self
                .preview
                .as_ref()
                .is_some_and(|preview| preview.blocked_by.is_empty())
    }

    /// Whether the card offers "Also remove the source material".
    pub fn offers_sources(&self) -> bool {
        self.action == RemovalAction::Delete
            && matches!(self.item, RemovalItem::Topic { .. })
            && self
                .preview
                .as_ref()
                .is_some_and(|preview| preview.removable_sources > 0)
    }

    /// The plain-words lines under the title, from the daemon's counts.
    pub fn lines(&self) -> Vec<String> {
        let Some(preview) = &self.preview else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        match preview.operation {
            RemovalOperation::DeleteTopic => {
                let mut parts = Vec::new();
                if preview.chapters > 0 {
                    parts.push(plural(preview.chapters, "chapter", "chapters"));
                }
                if preview.skills > 0 {
                    parts.push(plural(preview.skills, "skill", "skills"));
                }
                if preview.sessions > 0 {
                    parts.push(plural(preview.sessions, "study session", "study sessions"));
                }
                if preview.beliefs > 0 {
                    parts.push(plural(
                        preview.beliefs,
                        "recorded misconception",
                        "recorded misconceptions",
                    ));
                }
                if self.also_sources && preview.removable_sources > 0 {
                    parts.push(plural(preview.removable_sources, "source", "sources"));
                }
                lines.push(if parts.is_empty() {
                    "Nothing else is attached to it.".to_owned()
                } else {
                    format!("This removes {}.", join_words(&parts))
                });
            }
            RemovalOperation::ResetTopic => {
                let mut parts = Vec::new();
                if preview.sessions > 0 {
                    parts.push(plural(preview.sessions, "study session", "study sessions"));
                }
                if preview.beliefs > 0 {
                    parts.push(plural(
                        preview.beliefs,
                        "recorded misconception",
                        "recorded misconceptions",
                    ));
                }
                lines.push(if parts.is_empty() {
                    format!(
                        "This sets {} back to new.",
                        plural(preview.skills, "skill", "skills")
                    )
                } else {
                    format!(
                        "This clears {} and sets {} back to new.",
                        join_words(&parts),
                        plural(preview.skills, "skill", "skills")
                    )
                });
                lines.push(
                    "The skill map and sources stay. The next start begins with a short \
                     diagnostic."
                        .to_owned(),
                );
            }
            RemovalOperation::DeleteSession => {
                lines.push("Progress this session already earned stays.".to_owned());
            }
            RemovalOperation::DeleteSource => {
                if preview.blocked_by.is_empty() {
                    lines.push("No track uses this source.".to_owned());
                } else {
                    let names: Vec<String> = preview
                        .blocked_by
                        .iter()
                        .map(|topic| format!("“{}”", topic.title))
                        .collect();
                    lines.push(format!(
                        "It is still used by {}. Delete those, or start them over, first.",
                        join_words(&names)
                    ));
                }
            }
            RemovalOperation::DeleteCapture => {
                lines.push("The concept is removed from your captured list.".to_owned());
            }
        }
        if preview.shared_skills_kept > 0 {
            lines.push(format!(
                "{} shared with other tracks and keep their progress.",
                plural(preview.shared_skills_kept, "skill is", "skills are")
            ));
        }
        lines
    }
}

/// What a delete or start-over said when it finished.
pub fn done_notice(item: &RemovalItem, action: RemovalAction, result: &RemovalResult) -> String {
    let verb = match action {
        RemovalAction::StartOver => "Started over",
        RemovalAction::Delete => "Deleted",
    };
    format!(
        "{verb} “{}”. The removed files were moved to {}.",
        item.name(),
        result.trash_path
    )
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

fn join_words(parts: &[String]) -> String {
    match parts {
        [] => String::new(),
        [only] => only.clone(),
        [head @ .., last] => format!("{} and {last}", head.join(", ")),
    }
}

#[derive(Debug, Clone, Default)]
pub struct RemovalState {
    /// The row whose "…" menu is open.
    pub menu: Option<RemovalItem>,
    pub confirm: Option<RemovalConfirm>,
}

impl UiAppState {
    fn can_remove(&self) -> bool {
        self.dispatch_enabled() && self.transport_ready()
    }

    fn topic_removal_item(&self, id: &TopicId) -> Option<RemovalItem> {
        self.launcher
            .topics
            .iter()
            .find(|topic| &topic.topic_id == id)
            .map(crate::surfaces::launcher::topic_item)
    }

    /// What starting `item` over would start over: itself, or the topic a session studies.
    pub fn start_over_item(&self, item: &RemovalItem) -> Option<RemovalItem> {
        match item {
            RemovalItem::Topic { .. } => Some(item.clone()),
            RemovalItem::Session { session_id, .. } => {
                let sessions = &self.launcher.sessions;
                let session = sessions.iter().find(|s| &s.session_id == session_id)?;
                self.topic_removal_item(session.topic.as_ref()?)
            }
            RemovalItem::Source { .. } | RemovalItem::Capture { .. } => None,
        }
    }

    /// The track or chapter open in the lesson, to start it over from there.
    pub fn open_lesson_item(&self) -> Option<RemovalItem> {
        let id = self.active_view.as_ref()?.header.topic_id.as_ref()?;
        self.topic_removal_item(id)
    }

    /// A chapter with the book it belongs to; nothing for anything else.
    fn start_over_scopes(&self, item: &RemovalItem) -> Vec<RemovalItem> {
        let RemovalItem::Topic { topic_id, .. } = item else {
            return Vec::new();
        };
        let topics = &self.launcher.topics;
        topics
            .iter()
            .find(|topic| &topic.topic_id == topic_id)
            .and_then(|topic| topic.parent_topic.as_ref())
            .and_then(|book| self.topic_removal_item(book))
            .map_or_else(Vec::new, |book| vec![item.clone(), book])
    }

    pub fn open_row_menu(&mut self, item: RemovalItem) {
        if !self.can_remove() || self.removal.confirm.is_some() {
            return;
        }
        if self.removal.menu.as_ref() == Some(&item) {
            self.removal.menu = None;
        } else {
            self.removal.menu = Some(item);
        }
    }

    pub fn close_row_menu(&mut self) {
        self.removal.menu = None;
    }

    /// Close the menu, open the confirm card and ask the daemon what would change.
    pub fn ask_removal(&mut self, item: RemovalItem, action: RemovalAction) {
        self.removal.menu = None;
        if !self.can_remove() || self.removal.confirm.is_some() || self.settings.open {
            return;
        }
        if action == RemovalAction::StartOver && !item.can_start_over() {
            return;
        }
        let scopes = match action {
            RemovalAction::StartOver => self.start_over_scopes(&item),
            RemovalAction::Delete => Vec::new(),
        };
        self.ask_removal_among(item, action, scopes);
    }

    /// Put another of the card's choices on it and count that one instead.
    pub fn choose_removal_scope(&mut self, index: usize) {
        let Some(confirm) = &self.removal.confirm else {
            return;
        };
        let Some(item) = confirm.scopes.get(index).cloned() else {
            return;
        };
        if item == confirm.item || (confirm.running && confirm.preview.is_some()) {
            return;
        }
        let (action, scopes) = (confirm.action, confirm.scopes.clone());
        self.ask_removal_among(item, action, scopes);
    }

    fn ask_removal_among(
        &mut self,
        item: RemovalItem,
        action: RemovalAction,
        scopes: Vec<RemovalItem>,
    ) {
        let mut confirm = RemovalConfirm {
            item,
            scopes,
            action,
            preview: None,
            also_sources: false,
            running: true,
            error: None,
        };
        // Counting needs the "also sources" flag only to decide what the source row of the
        // preview says, so the first ask never removes sources.
        if let Err(error) = self
            .transport
            .preview_removal(confirm.item.target(action, false))
        {
            confirm.running = false;
            confirm.error = Some(error.to_string());
        }
        self.removal.confirm = Some(confirm);
    }

    pub fn cancel_removal(&mut self) {
        // A request that is already running finishes; the card stays so its answer is seen.
        if self
            .removal
            .confirm
            .as_ref()
            .is_some_and(|confirm| confirm.running && confirm.preview.is_some())
        {
            return;
        }
        self.removal.confirm = None;
    }

    pub fn toggle_removal_sources(&mut self) {
        if let Some(confirm) = &mut self.removal.confirm
            && confirm.offers_sources()
            && !confirm.running
        {
            confirm.also_sources = !confirm.also_sources;
        }
    }

    /// Run the removal the card describes. Pressing twice sends one request.
    pub fn confirm_removal(&mut self) {
        let Some(confirm) = &mut self.removal.confirm else {
            return;
        };
        if !confirm.can_confirm() {
            return;
        }
        confirm.running = true;
        confirm.error = None;
        let target = confirm.item.target(confirm.action, confirm.also_sources);
        if let Err(error) = self.transport.remove(target)
            && let Some(confirm) = &mut self.removal.confirm
        {
            confirm.running = false;
            confirm.error = Some(error.to_string());
        }
    }

    pub(crate) fn removal_previewed(&mut self, preview: RemovalPreview) {
        if let Some(confirm) = &mut self.removal.confirm
            && confirm.preview.is_none()
            && preview.target == confirm.item.id()
        {
            confirm.preview = Some(preview);
            confirm.running = false;
        }
    }

    pub(crate) fn removal_preview_failed(&mut self, error: &ResponseError) {
        if let Some(confirm) = &mut self.removal.confirm {
            confirm.running = false;
            confirm.error = Some(error_text(error));
        }
    }

    pub(crate) fn removal_done(&mut self, result: RemovalResult) {
        let Some(confirm) = self.removal.confirm.take() else {
            return;
        };
        self.launcher.notice = Some(done_notice(&confirm.item, confirm.action, &result));
        self.refresh_launcher();
    }

    pub(crate) fn removal_failed(&mut self, error: &ResponseError) {
        if let Some(confirm) = &mut self.removal.confirm {
            confirm.running = false;
            confirm.error = Some(error_text(error));
        }
    }

    /// The daemon closed a session. If this window shows it, go back to the Study Desk.
    pub(crate) fn session_closed(&mut self, params: intersect_protocol::SessionClosedParams) {
        let viewing = self.bound_session.as_ref() == Some(&params.session_id);
        if viewing {
            self.show_launcher();
            self.launcher.notice = Some(params.reason);
        } else {
            self.refresh_launcher();
        }
    }
}

// ---- Snapshot scenes -------------------------------------------------------------------------

impl UiAppState {
    /// A confirm card the daemon already counted, for the `launcher_removal*` scenes. The
    /// counts come from the fixture desk the same way the fixture transport answers them.
    pub fn scene_removal_confirm(
        &mut self,
        scene: &str,
        item: RemovalItem,
        action: RemovalAction,
        error: Option<&str>,
    ) {
        self.set_scene(scene);
        let preview =
            crate::transport::fixture::fixture_removal_preview(scene, &item.target(action, false));
        self.removal.confirm = Some(RemovalConfirm {
            scopes: self.start_over_scopes(&item),
            item,
            action,
            preview,
            also_sources: false,
            running: false,
            error: error.map(str::to_owned),
        });
    }

    /// The topic on the fixture desk titled `title`, as a menu item.
    pub fn scene_topic_item(&self, title: &str) -> Option<RemovalItem> {
        self.launcher
            .topics
            .iter()
            .find(|topic| topic.title == title)
            .map(crate::surfaces::launcher::topic_item)
    }
}
