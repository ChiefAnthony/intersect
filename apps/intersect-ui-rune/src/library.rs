//! What the Study Desk does beyond starting a track: add a source (file dialog or drag and
//! drop), plan a book from a source, and quick capture. The daemon owns every rule (what a
//! source is, how it is chunked, which chapters a book has); this module keeps the draft the
//! learner is typing and hands the daemon's answer back to the view.

use std::collections::VecDeque;
use std::path::PathBuf;

use intersect_domain::{SourceId, SourceKind};
use intersect_protocol::{
    AUTO_EMBEDDER, CreateCaptureParams, CreateCaptureResult, IngestSourceParams,
    IngestSourceResult, PlanBookParams, PlanBookResult, SourceSummary,
};
use rune::{FileDialogError, FileDialogOptions, TextEdit, Tx};

use crate::app::UiAppState;
use crate::settings::error_text;
use crate::transport::ResponseError;

/// The study language chips on the plan-book step. `Auto` lets the daemon detect it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StudyLanguageChoice {
    #[default]
    Auto,
    English,
    Swedish,
}

impl StudyLanguageChoice {
    pub const ALL: [Self; 3] = [Self::Auto, Self::English, Self::Swedish];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::English => "English",
            Self::Swedish => "Swedish",
        }
    }

    /// The wire code the daemon accepts; `None` keeps detection.
    pub fn code(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::English => Some("en"),
            Self::Swedish => Some("sv"),
        }
    }
}

/// A source the daemon accepted, with what it reported about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedSource {
    pub source: SourceSummary,
    pub chunk_count: usize,
    pub reused_existing: bool,
    /// Folder entries the daemon left out, each as `"<relative path>: <reason>"`.
    pub skipped: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngestOutcome {
    Added(AddedSource),
    Failed { name: String, message: String },
}

/// One batch of paths being added, one `ingest_source` call at a time.
#[derive(Debug, Clone, Default)]
pub struct IngestState {
    pub queue: VecDeque<PathBuf>,
    /// The file or folder name the daemon is working on now.
    pub current: Option<String>,
    /// Paths in this batch, for "2 of 3".
    pub total: usize,
    pub outcomes: Vec<IngestOutcome>,
}

impl IngestState {
    pub fn busy(&self) -> bool {
        self.current.is_some()
    }

    /// "Adding notes (2 of 3)…" while the daemon works.
    pub fn progress_label(&self) -> Option<String> {
        let name = self.current.as_ref()?;
        let done = self.outcomes.len() + 1;
        Some(if self.total > 1 {
            format!("Adding {name} ({done} of {})…", self.total)
        } else {
            format!("Adding {name}…")
        })
    }

    pub fn has_results(&self) -> bool {
        !self.outcomes.is_empty()
    }
}

/// The plan-book step: a title prefilled from the source, a study language, then the
/// chapters the daemon created.
#[derive(Debug, Clone)]
pub struct PlanState {
    pub source: SourceSummary,
    pub language: StudyLanguageChoice,
    pub planning: bool,
    pub result: Option<PlanBookResult>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct LibraryState {
    pub ingest: IngestState,
    pub plan: Option<PlanState>,
    /// The book title being typed on the plan-book step.
    pub plan_title: TextEdit,
    /// Files are being dragged over the window.
    pub drop_hover: bool,
    pub capture: TextEdit,
    pub capturing: bool,
    pub capture_error: Option<String>,
    /// The concept just captured, shown until the next edit.
    pub captured: Option<String>,
}

/// Sources the daemon can split into chapters. A codebase or a loose file has no outline.
pub fn can_plan_book(kind: SourceKind) -> bool {
    matches!(kind, SourceKind::Pdf | SourceKind::Markdown)
}

fn display_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

impl UiAppState {
    fn can_use_library(&mut self) -> bool {
        if !self.dispatch_enabled() || self.session_busy {
            return false;
        }
        if !self.transport_ready() {
            self.launcher.notice =
                Some("Waiting for the daemon connection — your work is kept.".to_owned());
            return false;
        }
        true
    }

    // ---- Add a source --------------------------------------------------------------------

    /// Open the native file or folder dialog. The answer comes back as a later action.
    pub fn choose_source(&mut self, folder: bool, tx: &mut Tx) {
        if self.library.ingest.busy() || !self.can_use_library() {
            return;
        }
        if folder {
            let options = FileDialogOptions {
                title: "Add a folder of notes, posts or code".into(),
                ..Default::default()
            };
            tx.open_folder(options, |state: &mut UiAppState, result, _tx: &mut Tx| {
                state.sources_picked(result.map(|path| path.map(|path| vec![path])));
            });
        } else {
            let options = FileDialogOptions {
                title: "Add a PDF or Markdown file".into(),
                ..Default::default()
            }
            .filter("Books and notes", &["pdf", "md", "markdown", "txt"]);
            tx.open_files(options, |state: &mut UiAppState, result, _tx: &mut Tx| {
                state.sources_picked(result);
            });
        }
    }

    pub(crate) fn sources_picked(&mut self, result: Result<Option<Vec<PathBuf>>, FileDialogError>) {
        match result {
            Ok(Some(paths)) => self.add_sources(paths),
            Ok(None) => {}
            Err(error) => {
                self.library.ingest.outcomes.push(IngestOutcome::Failed {
                    name: "File dialog".to_owned(),
                    message: error.to_string(),
                });
            }
        }
    }

    /// Queue files or folders for `ingest_source`, one at a time.
    pub fn add_sources(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() || !self.can_use_library() {
            return;
        }
        let ingest = &mut self.library.ingest;
        if !ingest.busy() {
            *ingest = IngestState::default();
        }
        ingest.total += paths.len();
        ingest.queue.extend(paths);
        if !self.library.ingest.busy() {
            self.start_next_ingest();
        }
    }

    fn start_next_ingest(&mut self) {
        while let Some(path) = self.library.ingest.queue.pop_front() {
            let name = display_name(&path);
            let params = IngestSourceParams {
                path: path.to_string_lossy().into_owned(),
                source_id: None,
                title: None,
                embedder: Some(AUTO_EMBEDDER.to_owned()),
            };
            match self.transport.ingest_source(params) {
                Ok(_) => {
                    self.library.ingest.current = Some(name);
                    return;
                }
                Err(error) => self.library.ingest.outcomes.push(IngestOutcome::Failed {
                    name,
                    message: error.to_string(),
                }),
            }
        }
        self.finish_ingest_batch();
    }

    /// The batch is done: offer to plan the last book it added.
    fn finish_ingest_batch(&mut self) {
        self.library.ingest.current = None;
        self.refresh_library();
        let book = self
            .library
            .ingest
            .outcomes
            .iter()
            .rev()
            .find_map(|outcome| match outcome {
                IngestOutcome::Added(added) if can_plan_book(added.source.kind) => {
                    Some(added.source.clone())
                }
                _ => None,
            });
        if let Some(source) = book
            && self.library.plan.as_ref().is_none_or(|plan| !plan.planning)
        {
            self.open_plan(source);
        }
    }

    pub(crate) fn source_ingested(&mut self, result: IngestSourceResult) {
        self.library.ingest.current = None;
        self.library
            .ingest
            .outcomes
            .push(IngestOutcome::Added(AddedSource {
                source: result.source,
                chunk_count: result.chunk_count,
                reused_existing: result.reused_existing,
                skipped: result.skipped,
            }));
        self.start_next_ingest();
    }

    pub(crate) fn source_ingest_failed(&mut self, error: &ResponseError) {
        let name = self
            .library
            .ingest
            .current
            .take()
            .unwrap_or_else(|| "Source".to_owned());
        self.library.ingest.outcomes.push(IngestOutcome::Failed {
            name,
            message: error_text(error),
        });
        self.start_next_ingest();
    }

    pub fn dismiss_ingest_results(&mut self) {
        if !self.library.ingest.busy() {
            self.library.ingest = IngestState::default();
        }
    }

    /// Files dropped on the window.
    pub fn files_dropped(&mut self, paths: &[PathBuf]) {
        self.library.drop_hover = false;
        if self.shows_launcher() {
            self.add_sources(paths.to_vec());
        }
    }

    pub fn set_drop_hover(&mut self, over: bool) {
        self.library.drop_hover = over && self.shows_launcher();
    }

    fn refresh_library(&mut self) {
        if !self.transport_ready() {
            return;
        }
        let _ = self.transport.list_sources();
        let _ = self.transport.list_topics();
    }

    // ---- Plan a book ---------------------------------------------------------------------

    /// Open the plan-book step for an ingested source, with its title as the book's title.
    pub fn open_plan(&mut self, source: SourceSummary) {
        self.library.plan_title = TextEdit::new(source.title.clone());
        self.library.plan = Some(PlanState {
            source,
            language: StudyLanguageChoice::Auto,
            planning: false,
            result: None,
            error: None,
        });
    }

    /// The Plan book button on a source row.
    pub fn plan_book_for_source(&mut self, id: &SourceId) {
        if self.library.plan.as_ref().is_some_and(|plan| plan.planning) {
            return;
        }
        if let Some(source) = self.launcher.sources.iter().find(|s| &s.source_id == id) {
            self.open_plan(source.clone());
        }
    }

    pub fn close_plan(&mut self) {
        if self.library.plan.as_ref().is_some_and(|plan| plan.planning) {
            return;
        }
        self.library.plan = None;
    }

    pub fn set_plan_language(&mut self, language: StudyLanguageChoice) {
        if let Some(plan) = self.library.plan.as_mut()
            && !plan.planning
            && plan.result.is_none()
        {
            plan.language = language;
            plan.error = None;
        }
    }

    pub fn can_submit_plan(&self) -> bool {
        self.library
            .plan
            .as_ref()
            .is_some_and(|plan| !plan.planning && plan.result.is_none())
            && self.transport_ready()
    }

    pub fn submit_plan(&mut self) {
        if !self.can_submit_plan() || !self.dispatch_enabled() {
            return;
        }
        let Some(plan) = self.library.plan.as_ref() else {
            return;
        };
        let title = self.library.plan_title.text.trim();
        let params = PlanBookParams {
            source_id: plan.source.source_id.clone(),
            title: (!title.is_empty()).then(|| title.to_owned()),
            target_level: None,
            section_indices: Vec::new(),
            study_language: plan.language.code().map(str::to_owned),
        };
        match self.transport.plan_book(params) {
            Ok(_) => {
                if let Some(plan) = self.library.plan.as_mut() {
                    plan.planning = true;
                    plan.error = None;
                }
            }
            Err(error) => {
                if let Some(plan) = self.library.plan.as_mut() {
                    plan.error = Some(error.to_string());
                }
            }
        }
    }

    pub(crate) fn book_planned(&mut self, result: PlanBookResult) {
        self.launcher
            .open_books
            .insert(result.parent_topic.topic_id.clone());
        if let Some(plan) = self.library.plan.as_mut() {
            plan.planning = false;
            plan.error = None;
            plan.result = Some(result);
        }
        self.refresh_library();
    }

    pub(crate) fn book_plan_failed(&mut self, error: &ResponseError) {
        if let Some(plan) = self.library.plan.as_mut() {
            plan.planning = false;
            plan.error = Some(error_text(error));
        }
    }

    // ---- Quick capture -------------------------------------------------------------------

    pub fn can_capture(&self) -> bool {
        !self.library.capturing
            && !self.library.capture.text.trim().is_empty()
            && self.transport_ready()
    }

    pub fn submit_capture(&mut self) {
        if !self.can_capture() || !self.dispatch_enabled() {
            return;
        }
        let params = CreateCaptureParams {
            concept: self.library.capture.text.trim().to_owned(),
            source: None,
        };
        match self.transport.create_capture(params) {
            Ok(_) => {
                self.library.capturing = true;
                self.library.capture_error = None;
                self.library.captured = None;
            }
            Err(error) => self.library.capture_error = Some(error.to_string()),
        }
    }

    pub(crate) fn capture_created(&mut self, result: CreateCaptureResult) {
        self.library.capturing = false;
        self.library.capture = TextEdit::default();
        self.library.capture_error = None;
        self.library.captured = Some(result.capture.concept);
        if self.transport_ready() {
            let _ = self.transport.list_captures();
        }
    }

    pub(crate) fn capture_failed(&mut self, error: &ResponseError) {
        self.library.capturing = false;
        self.library.capture_error = Some(error_text(error));
    }
}
