//! Deleting and resetting vault content, recoverably.
//!
//! The same planning code produces the confirm-dialog preview and drives execution, so the
//! counts a learner is shown are the counts that change. Nothing is unlinked: every deleted file
//! moves into `<vault>/.trash/<UTC timestamp>-<id>/` at its relative path, every edited file
//! first has its pre-image copied there, and a `manifest.json` names what happened. The trash
//! is never read back by the vault, the index, the watcher or a rebuild.

use intersect_domain::SourceRecord;
use serde_json::json;

use super::*;

/// What a removal acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemovalTarget {
    /// Delete a track, or a whole book with its chapters.
    DeleteTopic {
        topic_id: TopicId,
        /// Also remove sources no remaining track uses.
        delete_sources: bool,
    },
    /// Keep the track and its skill map; clear sessions and progress.
    ResetTopic {
        topic_id: TopicId,
    },
    DeleteSession {
        session_id: SessionId,
    },
    DeleteSource {
        source_id: SourceId,
    },
    DeleteCapture {
        capture_id: CaptureId,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemovalOperation {
    DeleteTopic,
    ResetTopic,
    DeleteSession,
    DeleteSource,
    DeleteCapture,
}

impl RemovalOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DeleteTopic => "delete_topic",
            Self::ResetTopic => "reset_topic",
            Self::DeleteSession => "delete_session",
            Self::DeleteSource => "delete_source",
            Self::DeleteCapture => "delete_capture",
        }
    }
}

/// A track that still uses a source, named so the learner knows what to remove first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopicRef {
    pub topic_id: TopicId,
    pub title: String,
}

/// What a removal would change, counted from the same plan that executes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovalPreview {
    pub operation: RemovalOperation,
    /// The id of the thing acted on.
    pub target: String,
    pub title: String,
    pub is_book: bool,
    /// Chapters under a book container (0 for anything else).
    pub chapters: usize,
    /// Skills deleted (delete) or returned to new (reset).
    pub skills: usize,
    /// Skills another track also owns: they keep their progress.
    pub shared_skills_kept: usize,
    pub sessions: usize,
    pub beliefs: usize,
    /// Sources removed by this operation.
    pub sources: usize,
    /// Sources only this track (or book) uses, whether or not they are being removed.
    pub removable_sources: usize,
    /// Tracks that still use a source; a non-empty list blocks `DeleteSource`.
    pub blocked_by: Vec<TopicRef>,
    /// Study sessions this removal ends (ids, so the daemon can close live ones).
    pub session_ids: Vec<SessionId>,
    /// Skills removed or reset, so the daemon can close reviews that contain them.
    pub skill_ids: Vec<SubskillId>,
}

/// What an executed removal changed, for the caller's index sync and the result it returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovalOutcome {
    pub preview: RemovalPreview,
    pub trash_path: PathBuf,
    pub removed_topics: Vec<TopicId>,
    pub removed_subskills: Vec<SubskillId>,
    pub removed_beliefs: Vec<BeliefId>,
    pub removed_sources: Vec<SourceId>,
    pub removed_captures: Vec<CaptureId>,
    pub removed_sessions: Vec<SessionId>,
    pub edited_topics: Vec<TopicId>,
    pub edited_subskills: Vec<SubskillId>,
    pub edited_beliefs: Vec<BeliefId>,
    pub edited_sources: Vec<SourceId>,
    pub edited_captures: Vec<CaptureId>,
}

/// One file rewrite, with the relative path it lands on.
struct Edit {
    rel: String,
    kind: EditKind,
}

enum EditKind {
    Topic(Topic),
    Subskill(Subskill),
    Source(SourceRecord),
    Capture(CaptureItem),
    /// A belief file rewritten in place (frontmatter edited, body kept).
    Text(String),
}

/// Everything one removal does, decided once and used for both the preview and execution.
struct Plan {
    preview: RemovalPreview,
    /// Files to move into the trash, in execution order (relative paths).
    moves: Vec<String>,
    /// Files to rewrite after their pre-image is copied to the trash.
    edits: Vec<Edit>,
    removed_topics: Vec<TopicId>,
    removed_subskills: Vec<SubskillId>,
    removed_beliefs: Vec<BeliefId>,
    removed_sources: Vec<SourceId>,
    removed_captures: Vec<CaptureId>,
    removed_sessions: Vec<SessionId>,
    edited_topics: Vec<TopicId>,
    edited_subskills: Vec<SubskillId>,
    edited_beliefs: Vec<BeliefId>,
    edited_sources: Vec<SourceId>,
    edited_captures: Vec<CaptureId>,
    /// Topics started over that keep their skill map (see `mark_skill_map_kept`).
    kept_maps: Vec<TopicId>,
}

impl Plan {
    fn new(operation: RemovalOperation, target: String, title: String) -> Self {
        Self {
            preview: RemovalPreview {
                operation,
                target,
                title,
                is_book: false,
                chapters: 0,
                skills: 0,
                shared_skills_kept: 0,
                sessions: 0,
                beliefs: 0,
                sources: 0,
                removable_sources: 0,
                blocked_by: Vec::new(),
                session_ids: Vec::new(),
                skill_ids: Vec::new(),
            },
            moves: Vec::new(),
            edits: Vec::new(),
            removed_topics: Vec::new(),
            removed_subskills: Vec::new(),
            removed_beliefs: Vec::new(),
            removed_sources: Vec::new(),
            removed_captures: Vec::new(),
            removed_sessions: Vec::new(),
            edited_topics: Vec::new(),
            kept_maps: Vec::new(),
            edited_subskills: Vec::new(),
            edited_beliefs: Vec::new(),
            edited_sources: Vec::new(),
            edited_captures: Vec::new(),
        }
    }

    fn edit(&mut self, rel: String, kind: EditKind) {
        self.edits.push(Edit { rel, kind });
    }
}

/// Beliefs a removal deletes or rewrites.
#[derive(Default)]
struct BeliefPlan {
    moves: Vec<String>,
    edits: Vec<(String, String)>,
    removed: Vec<BeliefId>,
    edited: Vec<BeliefId>,
}

/// A topic and every descendant chapter.
fn topic_subtree(dag: &SkillDag, root: &TopicId) -> BTreeSet<TopicId> {
    let mut set = BTreeSet::from([root.clone()]);
    loop {
        let before = set.len();
        for topic in dag.topics.values() {
            if let Some(parent) = &topic.parent_topic
                && set.contains(parent)
            {
                set.insert(topic.id.clone());
            }
        }
        if set.len() == before {
            return set;
        }
    }
}

/// For every skill, the existing topics that own it: those it names in `topics` and those that
/// list it in `subskills`.
fn skill_owners(dag: &SkillDag) -> BTreeMap<SubskillId, BTreeSet<TopicId>> {
    let mut owners: BTreeMap<SubskillId, BTreeSet<TopicId>> = BTreeMap::new();
    for sub in dag.subskills.values() {
        let entry = owners.entry(sub.id.clone()).or_default();
        for topic in &sub.topics {
            if dag.topics.contains_key(topic) {
                entry.insert(topic.clone());
            }
        }
    }
    for topic in dag.topics.values() {
        for sub in &topic.subskills {
            if let Some(entry) = owners.get_mut(sub) {
                entry.insert(topic.id.clone());
            }
        }
    }
    owners
}

/// Topics that use a source: its own back-references plus every topic that names it.
fn source_users(dag: &SkillDag, record: &SourceRecord) -> BTreeSet<TopicId> {
    let mut users: BTreeSet<TopicId> = record
        .topics
        .iter()
        .filter(|topic| dag.topics.contains_key(*topic))
        .cloned()
        .collect();
    for topic in dag.topics.values() {
        if topic.sources.contains(&record.id)
            || topic
                .source_scopes
                .iter()
                .any(|scope| scope.source_id == record.id)
        {
            users.insert(topic.id.clone());
        }
    }
    users
}

fn rel_topic(id: &TopicId) -> String {
    format!("topics/{}.md", id.as_str())
}
fn rel_subskill(id: &SubskillId) -> String {
    format!("subskills/{}.md", id.as_str())
}
fn rel_source(id: &SourceId) -> String {
    format!("sources/{}.md", id.as_str())
}
fn rel_capture(id: &CaptureId) -> String {
    format!("captures/{}.md", id.as_str())
}
/// The events log is what makes a session discoverable, so it moves last: a crash between two
/// moves leaves a session the same request still finds and finishes.
fn rel_session_files(id: &SessionId) -> [String; 3] {
    [
        format!("sessions/{}.md", id.as_str()),
        format!("sessions/{}.lock", id.as_str()),
        format!("sessions/{}.events.jsonl", id.as_str()),
    ]
}

fn yaml_str_list(value: Option<&serde_yaml_ng::Value>) -> Vec<String> {
    value
        .and_then(|v| v.as_sequence())
        .map(|seq| {
            seq.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Drops `skills` from one belief's `subskills`. `Some(true)` means the belief is now empty and
/// goes, `Some(false)` means it was rewritten, `None` means it is unaffected.
fn strip_belief_skills(
    entry: &mut serde_yaml_ng::Value,
    skills: &BTreeSet<SubskillId>,
) -> Option<bool> {
    let current = yaml_str_list(entry.get("subskills"));
    let kept: Vec<String> = current
        .iter()
        .filter(|raw| !skills.iter().any(|s| s.as_str() == raw.as_str()))
        .cloned()
        .collect();
    if kept.len() == current.len() {
        return None;
    }
    if kept.is_empty() {
        return Some(true);
    }
    if let Some(map) = entry.as_mapping_mut() {
        map.insert(
            "subskills".into(),
            serde_yaml_ng::Value::Sequence(kept.into_iter().map(Into::into).collect()),
        );
    }
    Some(false)
}

fn render_markdown(yaml: &serde_yaml_ng::Value, body: &str) -> Option<String> {
    let mut text = serde_yaml_ng::to_string(yaml).ok()?;
    if !text.ends_with('\n') {
        text.push('\n');
    }
    Some(format!("---\n{text}---\n{body}"))
}

impl VaultStore {
    pub fn trash_dir(&self) -> PathBuf {
        self.root.join(".trash")
    }

    fn skill_map_kept_path(&self, topic_id: &TopicId) -> PathBuf {
        self.root.join(".kept-skill-maps").join(topic_id.as_str())
    }

    /// Records that `topic_id` was started over: its skill map stays, so the next start goes
    /// straight to the diagnostic without asking the architect again.
    pub fn mark_skill_map_kept(&self, topic_id: &TopicId) -> Result<(), VaultError> {
        let path = self.skill_map_kept_path(topic_id);
        atomic_write(&path, b"started over\n")
    }

    /// Whether `topic_id` was started over and has not been diagnosed since.
    pub fn skill_map_kept(&self, topic_id: &TopicId) -> bool {
        self.skill_map_kept_path(topic_id).is_file()
    }

    pub fn clear_skill_map_kept(&self, topic_id: &TopicId) -> Result<(), VaultError> {
        let path = self.skill_map_kept_path(topic_id);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(VaultError::Io { path, source }),
        }
    }

    /// Counts what `target` would change, without touching anything.
    pub fn preview_removal(&self, target: &RemovalTarget) -> Result<RemovalPreview, VaultError> {
        Ok(self.plan_removal(target)?.preview)
    }

    /// Executes `target` recoverably under the vault write lock.
    pub fn apply_removal(&self, target: &RemovalTarget) -> Result<RemovalOutcome, VaultError> {
        self.apply_removal_stopping_after(target, usize::MAX)
    }

    /// Test hook: behaves like a crash after `stop_after` filesystem steps.
    #[doc(hidden)]
    pub fn apply_removal_stopping_after(
        &self,
        target: &RemovalTarget,
        stop_after: usize,
    ) -> Result<RemovalOutcome, VaultError> {
        let first = self.plan_removal(target)?;
        if let RemovalTarget::DeleteSource { source_id } = target
            && !first.preview.blocked_by.is_empty()
        {
            return Err(VaultError::SourceInUse {
                source_id: source_id.clone(),
                topics: first
                    .preview
                    .blocked_by
                    .iter()
                    .map(|t| format!("{} ({})", t.title, t.topic_id))
                    .collect(),
            });
        }
        // Lock order: session locks, then the vault write lock. A session another process still
        // holds refuses the whole removal before anything changes.
        let mut session_locks = Vec::new();
        for session_id in &first.preview.session_ids {
            session_locks.push(self.acquire_session_lock(session_id)?);
        }
        let _write_guard = self.acquire_vault_write_lock()?;
        let plan = self.plan_removal(target)?;
        if plan
            .preview
            .session_ids
            .iter()
            .any(|id| !first.preview.session_ids.contains(id))
        {
            return Err(VaultError::RemovalRefused(
                "a session started while this was being prepared; try again".into(),
            ));
        }
        let outcome = self.execute_plan(target, plan, stop_after)?;
        drop(session_locks);
        Ok(outcome)
    }

    fn plan_removal(&self, target: &RemovalTarget) -> Result<Plan, VaultError> {
        match target {
            RemovalTarget::DeleteTopic {
                topic_id,
                delete_sources,
            } => self.plan_delete_topic(topic_id, *delete_sources),
            RemovalTarget::ResetTopic { topic_id } => self.plan_reset_topic(topic_id),
            RemovalTarget::DeleteSession { session_id } => self.plan_delete_session(session_id),
            RemovalTarget::DeleteSource { source_id } => self.plan_delete_source(source_id),
            RemovalTarget::DeleteCapture { capture_id } => self.plan_delete_capture(capture_id),
        }
    }

    /// The topic a study session belongs to, from its first event. Review logs, empty logs and
    /// logs that do not parse have none.
    fn study_session_topic(&self, id: &SessionId) -> Option<TopicId> {
        let events = self.load_session_events(id).ok()?;
        match &events.first()?.event {
            DomainEvent::SessionStarted { topic_id, .. } => Some(topic_id.clone()),
            _ => None,
        }
    }

    fn study_sessions_of(&self, topics: &BTreeSet<TopicId>) -> Result<Vec<SessionId>, VaultError> {
        Ok(self
            .list_session_ids()?
            .into_iter()
            .filter(|id| {
                self.study_session_topic(id)
                    .is_some_and(|topic| topics.contains(&topic))
            })
            .collect())
    }

    fn session_moves(&self, ids: &[SessionId]) -> Vec<String> {
        ids.iter()
            .flat_map(rel_session_files)
            .filter(|rel| self.root.join(rel).exists())
            .collect()
    }

    /// Which beliefs lose `skills`: deleted when none of their skills remain, rewritten when some
    /// do. Handles both single-belief files and the multi-belief layout.
    fn plan_beliefs(&self, skills: &BTreeSet<SubskillId>) -> Result<BeliefPlan, VaultError> {
        let mut plan = BeliefPlan::default();
        if skills.is_empty() {
            return Ok(plan);
        }
        let dir = self.beliefs_dir();
        let mut paths = Vec::new();
        for entry in fs::read_dir(&dir).map_err(|e| VaultError::Io {
            path: dir.clone(),
            source: e,
        })? {
            let path = entry
                .map_err(|e| VaultError::Io {
                    path: dir.clone(),
                    source: e,
                })?
                .path();
            if path.extension().and_then(|e| e.to_str()) == Some("md") {
                paths.push(path);
            }
        }
        paths.sort();
        for path in paths {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let rel = format!("beliefs/{name}");
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok((yaml, body)) = split_frontmatter(&raw, &path) else {
                continue;
            };
            let Ok(mut value) = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(yaml) else {
                continue;
            };
            let id_of = |entry: &serde_yaml_ng::Value| {
                entry
                    .get("id")
                    .and_then(|v| v.as_str())
                    .and_then(|raw| BeliefId::new(raw).ok())
            };
            if value.get("beliefs").is_some() {
                let Some(entries) = value.get_mut("beliefs").and_then(|v| v.as_sequence_mut())
                else {
                    continue;
                };
                let mut kept = Vec::new();
                let (mut removed, mut edited) = (Vec::new(), Vec::new());
                for mut entry in std::mem::take(entries) {
                    match strip_belief_skills(&mut entry, skills) {
                        Some(true) => removed.extend(id_of(&entry)),
                        Some(false) => {
                            edited.extend(id_of(&entry));
                            kept.push(entry);
                        }
                        None => kept.push(entry),
                    }
                }
                if removed.is_empty() && edited.is_empty() {
                    continue;
                }
                plan.removed.extend(removed);
                if kept.is_empty() {
                    plan.moves.push(rel);
                } else {
                    plan.edited.extend(edited);
                    *entries = kept;
                    if let Some(text) = render_markdown(&value, body) {
                        plan.edits.push((rel, text));
                    }
                }
            } else {
                match strip_belief_skills(&mut value, skills) {
                    None => {}
                    Some(true) => {
                        plan.removed.extend(id_of(&value));
                        plan.moves.push(rel);
                    }
                    Some(false) => {
                        plan.edited.extend(id_of(&value));
                        if let Some(text) = render_markdown(&value, body) {
                            plan.edits.push((rel, text));
                        }
                    }
                }
            }
        }
        Ok(plan)
    }

    fn add_belief_plan(plan: &mut Plan, beliefs: BeliefPlan) {
        plan.preview.beliefs = beliefs.removed.len();
        plan.moves.extend(beliefs.moves);
        for (rel, text) in beliefs.edits {
            plan.edit(rel, EditKind::Text(text));
        }
        plan.removed_beliefs = beliefs.removed;
        plan.edited_beliefs = beliefs.edited;
    }

    fn topic_scope(
        &self,
        dag: &SkillDag,
        topic_id: &TopicId,
    ) -> Result<(Topic, BTreeSet<TopicId>), VaultError> {
        let topic = dag
            .topics
            .get(topic_id)
            .cloned()
            .ok_or_else(|| VaultError::TopicNotFound(topic_id.clone()))?;
        let subtree = topic_subtree(dag, topic_id);
        Ok((topic, subtree))
    }

    fn describe_topic(plan: &mut Plan, dag: &SkillDag, topic: &Topic, subtree: &BTreeSet<TopicId>) {
        let chapters = subtree.len() - 1;
        plan.preview.chapters = chapters;
        plan.preview.is_book =
            topic.parent_topic.is_none() && topic.subskills.is_empty() && chapters > 0;
        let _ = dag;
    }

    fn plan_delete_topic(
        &self,
        topic_id: &TopicId,
        delete_sources: bool,
    ) -> Result<Plan, VaultError> {
        let dag = self.load_dag()?;
        let (topic, removed) = self.topic_scope(&dag, topic_id)?;
        let mut plan = Plan::new(
            RemovalOperation::DeleteTopic,
            topic_id.to_string(),
            topic.title.clone(),
        );
        Self::describe_topic(&mut plan, &dag, &topic, &removed);

        let owners = skill_owners(&dag);
        let mut deleted: BTreeSet<SubskillId> = BTreeSet::new();
        let mut shared: BTreeSet<SubskillId> = BTreeSet::new();
        for (skill, skill_owners) in &owners {
            if skill_owners.is_disjoint(&removed) {
                // Skills no topic owns at all are left alone: they are not this track's.
                continue;
            }
            if skill_owners.is_subset(&removed) {
                deleted.insert(skill.clone());
            } else {
                shared.insert(skill.clone());
            }
        }
        plan.preview.skills = deleted.len();
        plan.preview.shared_skills_kept = shared.len();
        plan.preview.skill_ids = deleted.iter().cloned().collect();

        // Sessions.
        let sessions = self.study_sessions_of(&removed)?;
        plan.preview.sessions = sessions.len();
        plan.preview.session_ids = sessions.clone();
        plan.moves.extend(self.session_moves(&sessions));
        plan.removed_sessions = sessions;

        // Beliefs.
        let beliefs = self.plan_beliefs(&deleted)?;
        Self::add_belief_plan(&mut plan, beliefs);

        // Sources.
        let records = self.list_sources()?;
        let mut removed_sources: BTreeSet<SourceId> = BTreeSet::new();
        for record in &records {
            let users = source_users(&dag, record);
            if !users.is_disjoint(&removed) && users.is_subset(&removed) {
                plan.preview.removable_sources += 1;
                if delete_sources {
                    removed_sources.insert(record.id.clone());
                }
            }
        }
        plan.preview.sources = removed_sources.len();
        for record in &records {
            if removed_sources.contains(&record.id) {
                plan.moves.push(rel_source(&record.id));
                plan.removed_sources.push(record.id.clone());
            } else if record.topics.iter().any(|t| removed.contains(t)) {
                let mut updated = record.clone();
                updated.topics.retain(|t| !removed.contains(t));
                plan.edited_sources.push(record.id.clone());
                plan.edit(rel_source(&record.id), EditKind::Source(updated));
            }
        }

        // Surviving skills lose references to what is gone.
        for sub in dag.subskills.values() {
            if deleted.contains(&sub.id) {
                continue;
            }
            let mut updated = sub.clone();
            updated.topics.retain(|t| !removed.contains(t));
            updated.prerequisites.retain(|p| !deleted.contains(p));
            updated
                .prerequisite_weights
                .retain(|p, _| !deleted.contains(p));
            updated
                .source_anchors
                .retain(|anchor| !removed_sources.contains(&anchor.source_id));
            if updated != *sub {
                plan.edited_subskills.push(sub.id.clone());
                plan.edit(rel_subskill(&sub.id), EditKind::Subskill(updated));
            }
        }

        // Surviving topics.
        for survivor in dag.topics.values() {
            if removed.contains(&survivor.id) {
                continue;
            }
            let mut updated = survivor.clone();
            updated.subskills.retain(|s| !deleted.contains(s));
            updated.sources.retain(|s| !removed_sources.contains(s));
            updated
                .source_scopes
                .retain(|scope| !removed_sources.contains(&scope.source_id));
            if updated
                .parent_topic
                .as_ref()
                .is_some_and(|parent| removed.contains(parent))
            {
                updated.parent_topic = None;
            }
            if updated != *survivor {
                plan.edited_topics.push(survivor.id.clone());
                plan.edit(rel_topic(&survivor.id), EditKind::Topic(updated));
            }
        }

        // A capture that was mapped to a removed track can be started again.
        for capture in self.list_captures()? {
            if let CaptureStatus::Mapped { topic_id } = &capture.status
                && removed.contains(topic_id)
            {
                let mut updated = capture.clone();
                updated.status = CaptureStatus::Pending;
                plan.edited_captures.push(capture.id.clone());
                plan.edit(rel_capture(&capture.id), EditKind::Capture(updated));
            }
        }

        // Skills, then chapters, then the track itself last, so a crash leaves a track that
        // still opens and the same request finishes the job.
        for skill in &deleted {
            plan.moves.push(rel_subskill(skill));
            plan.removed_subskills.push(skill.clone());
        }
        let mut order: Vec<&TopicId> = removed.iter().filter(|t| *t != topic_id).collect();
        order.push(topic_id);
        for id in order {
            plan.moves.push(rel_topic(id));
            plan.removed_topics.push(id.clone());
        }
        Ok(plan)
    }

    fn plan_reset_topic(&self, topic_id: &TopicId) -> Result<Plan, VaultError> {
        let dag = self.load_dag()?;
        let (topic, affected) = self.topic_scope(&dag, topic_id)?;
        let mut plan = Plan::new(
            RemovalOperation::ResetTopic,
            topic_id.to_string(),
            topic.title.clone(),
        );
        Self::describe_topic(&mut plan, &dag, &topic, &affected);

        let owners = skill_owners(&dag);
        let mut reset: BTreeSet<SubskillId> = BTreeSet::new();
        let mut shared = 0usize;
        for (skill, skill_owners) in &owners {
            if skill_owners.is_disjoint(&affected) {
                continue;
            }
            if skill_owners.is_subset(&affected) {
                reset.insert(skill.clone());
            } else {
                shared += 1;
            }
        }
        plan.preview.skills = reset.len();
        plan.preview.shared_skills_kept = shared;
        plan.preview.skill_ids = reset.iter().cloned().collect();

        let sessions = self.study_sessions_of(&affected)?;
        plan.preview.sessions = sessions.len();
        plan.preview.session_ids = sessions.clone();
        plan.removed_sessions = sessions.clone();

        // Back to a new skill. The notes stay: they are the planner's scope for the skill, feed the
        // tutor prompt and passage retrieval, and start over does not re-run the planner.
        // `last_applied_events` stays: it is what stops a kept review
        // session from replaying its old mastery onto the reset skill when the vault reopens.
        for id in &reset {
            let Some(sub) = dag.subskills.get(id) else {
                continue;
            };
            let mut updated = sub.clone();
            updated.mastery_level = MasteryLevel::UNSEEN;
            updated.fsrs = FsrsState::default();
            updated.evidence_at_current_level.clear();
            if updated != *sub {
                plan.edited_subskills.push(id.clone());
                plan.edit(rel_subskill(id), EditKind::Subskill(updated));
            }
        }
        let beliefs = self.plan_beliefs(&reset)?;
        Self::add_belief_plan(&mut plan, beliefs);
        for id in &affected {
            if dag.topics.get(id).is_some_and(|t| !t.subskills.is_empty()) {
                plan.kept_maps.push(id.clone());
            }
            if let Some(t) = dag.topics.get(id)
                && t.placement_completed
            {
                let mut updated = t.clone();
                updated.placement_completed = false;
                plan.edited_topics.push(id.clone());
                plan.edit(rel_topic(id), EditKind::Topic(updated));
            }
        }
        // Sessions go last: until they do, the reset is not yet visible as "start from scratch".
        let mut session_moves = self.session_moves(&sessions);
        plan.moves.append(&mut session_moves);
        Ok(plan)
    }

    fn plan_delete_session(&self, session_id: &SessionId) -> Result<Plan, VaultError> {
        if !self.session_events_path(session_id).exists() {
            return Err(VaultError::SessionNotFound(session_id.clone()));
        }
        let title = self
            .study_session_topic(session_id)
            .and_then(|topic| self.load_topic(&topic).ok().map(|t| t.title))
            .unwrap_or_else(|| format!("Session {session_id}"));
        let mut plan = Plan::new(
            RemovalOperation::DeleteSession,
            session_id.to_string(),
            title,
        );
        plan.preview.sessions = 1;
        plan.preview.session_ids = vec![session_id.clone()];
        plan.moves = self.session_moves(std::slice::from_ref(session_id));
        plan.removed_sessions = vec![session_id.clone()];
        Ok(plan)
    }

    fn plan_delete_source(&self, source_id: &SourceId) -> Result<Plan, VaultError> {
        let record = self.load_source(source_id)?;
        let dag = self.load_dag()?;
        let mut plan = Plan::new(
            RemovalOperation::DeleteSource,
            source_id.to_string(),
            record.title.clone(),
        );
        for user in source_users(&dag, &record) {
            if let Some(topic) = dag.topics.get(&user) {
                plan.preview.blocked_by.push(TopicRef {
                    topic_id: user.clone(),
                    title: topic.title.clone(),
                });
            }
        }
        plan.preview.sources = 1;
        plan.moves.push(rel_source(source_id));
        plan.removed_sources.push(source_id.clone());
        for sub in dag.subskills.values() {
            if sub.source_anchors.iter().any(|a| &a.source_id == source_id) {
                let mut updated = sub.clone();
                updated.source_anchors.retain(|a| &a.source_id != source_id);
                plan.edited_subskills.push(sub.id.clone());
                plan.edit(rel_subskill(&sub.id), EditKind::Subskill(updated));
            }
        }
        Ok(plan)
    }

    fn plan_delete_capture(&self, capture_id: &CaptureId) -> Result<Plan, VaultError> {
        if !self.capture_path(capture_id).exists() {
            return Err(VaultError::CaptureNotFound(capture_id.clone()));
        }
        let title = self
            .load_capture(capture_id)
            .map(|c| c.concept)
            .unwrap_or_else(|_| capture_id.to_string());
        let mut plan = Plan::new(
            RemovalOperation::DeleteCapture,
            capture_id.to_string(),
            title,
        );
        plan.moves.push(rel_capture(capture_id));
        plan.removed_captures.push(capture_id.clone());
        Ok(plan)
    }

    fn new_trash_dir(&self, label: &str) -> Result<PathBuf, VaultError> {
        let stamp = Utc::now().format("%Y%m%dT%H%M%SZ");
        let base = self.trash_dir();
        let mut candidate = base.join(format!("{stamp}-{label}"));
        let mut n = 1;
        while candidate.exists() {
            n += 1;
            candidate = base.join(format!("{stamp}-{label}-{n}"));
        }
        fs::create_dir_all(&candidate).map_err(|e| VaultError::Io {
            path: candidate.clone(),
            source: e,
        })?;
        Ok(candidate)
    }

    fn execute_plan(
        &self,
        target: &RemovalTarget,
        plan: Plan,
        stop_after: usize,
    ) -> Result<RemovalOutcome, VaultError> {
        let mut steps = 0usize;
        let mut tick = || -> Result<(), VaultError> {
            if steps >= stop_after {
                return Err(VaultError::RemovalRefused(
                    "interrupted before finishing".into(),
                ));
            }
            steps += 1;
            Ok(())
        };
        let io = |path: &Path, source: std::io::Error| VaultError::Io {
            path: path.to_path_buf(),
            source,
        };
        let to_trash = |trash: &Path, rel: &str| -> Result<PathBuf, VaultError> {
            let dest = trash.join(rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
            }
            Ok(dest)
        };

        // The manifest and pre-images come first so that whatever happens next is recoverable.
        let trash = self.new_trash_dir(&plan.preview.target)?;
        let moves: Vec<&String> = plan
            .moves
            .iter()
            .filter(|rel| self.root.join(rel).exists())
            .collect();
        let manifest = json!({
            "version": 1,
            "operation": plan.preview.operation.as_str(),
            "target": plan.preview.target,
            "title": plan.preview.title,
            "created_at": Utc::now().to_rfc3339(),
            "delete_sources": matches!(
                target,
                RemovalTarget::DeleteTopic { delete_sources: true, .. }
            ),
            "moved": moves,
            "edited": plan.edits.iter().map(|e| e.rel.as_str()).collect::<Vec<_>>(),
        });
        tick()?;
        let manifest_path = trash.join("manifest.json");
        atomic_write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest)?.as_bytes(),
        )?;

        for edit in &plan.edits {
            let from = self.root.join(&edit.rel);
            if from.exists() {
                tick()?;
                let dest = to_trash(&trash, &edit.rel)?;
                fs::copy(&from, &dest).map_err(|e| io(&from, e))?;
            }
        }
        for edit in &plan.edits {
            tick()?;
            match &edit.kind {
                EditKind::Topic(topic) => self.save_topic(topic)?,
                EditKind::Subskill(sub) => self.save_subskill(sub)?,
                EditKind::Source(record) => self.write_source_unlocked(record)?,
                EditKind::Capture(capture) => self.save_capture(capture)?,
                EditKind::Text(text) => atomic_write(&self.root.join(&edit.rel), text.as_bytes())?,
            }
        }
        for rel in &plan.moves {
            let from = self.root.join(rel);
            if !from.exists() {
                continue;
            }
            tick()?;
            let dest = to_trash(&trash, rel)?;
            if fs::rename(&from, &dest).is_err() {
                fs::copy(&from, &dest).map_err(|e| io(&from, e))?;
                fs::remove_file(&from).map_err(|e| io(&from, e))?;
            }
        }
        // Start over leaves a note that the skill map is to be kept as it is; deleting a topic
        // clears any such note so a later topic with the same id starts fresh.
        if plan.preview.operation == RemovalOperation::ResetTopic {
            for id in &plan.kept_maps {
                self.mark_skill_map_kept(id)?;
            }
        }
        for id in &plan.removed_topics {
            self.clear_skill_map_kept(id)?;
        }
        // Make the renames durable.
        for sub in [
            "topics",
            "subskills",
            "beliefs",
            "sources",
            "sessions",
            "captures",
        ] {
            let dir = self.root.join(sub);
            if dir.is_dir() {
                sync_dir(&dir)?;
            }
        }

        Ok(RemovalOutcome {
            preview: plan.preview,
            trash_path: trash,
            removed_topics: plan.removed_topics,
            removed_subskills: plan.removed_subskills,
            removed_beliefs: plan.removed_beliefs,
            removed_sources: plan.removed_sources,
            removed_captures: plan.removed_captures,
            removed_sessions: plan.removed_sessions,
            edited_topics: plan.edited_topics,
            edited_subskills: plan.edited_subskills,
            edited_beliefs: plan.edited_beliefs,
            edited_sources: plan.edited_sources,
            edited_captures: plan.edited_captures,
        })
    }
}
