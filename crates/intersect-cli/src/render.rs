//! Plain-text rendering of workspace views for the interactive terminal.
//!
//! Rendering reads only the view, never session state. The header already carries the masked
//! `visible_focus` and `turn_mode`, so a stealth surprise review cannot leak through here.

use std::collections::BTreeSet;

use intersect_domain::{
    ActiveWorkspaceView, CaptureItem, DebriefSummary, SemanticSurface, SourceSection,
};
use intersect_protocol::{
    GetSourceOutlineResult, ListSourcesResult, PlanBookResult, ProviderKind, RemovalOperation,
    RemovalPreview, RemovalResult, SettingsResult, TopicSummary,
};

pub fn render_header(view: &ActiveWorkspaceView) -> String {
    let h = &view.header;
    format!(
        "\n====================================================================\n\
         Topic: {} | Phase: {:?} | Stage: {:?} | Focus: {} | Mode: {:?} | Difficulty: {:?}{}\n\
         ====================================================================",
        h.topic_id.as_ref().map(|t| t.as_str()).unwrap_or("-"),
        h.phase,
        h.stage,
        h.visible_focus.as_ref().map(|s| s.as_str()).unwrap_or("-"),
        h.turn_mode,
        h.difficulty,
        if h.paused { " [PAUSED]" } else { "" }
    )
}

pub fn render_debrief(
    debrief: &DebriefSummary,
    track_completed: bool,
    pending_captures: &[CaptureItem],
) -> String {
    let mut out = format!(
        "\n[{}]\n{}\n",
        if track_completed {
            "Track Complete"
        } else {
            "Session Debrief"
        },
        debrief.summary_markdown
    );
    if !debrief.frontier_gains.is_empty() {
        out.push_str("\nFrontier gains:\n");
        for g in &debrief.frontier_gains {
            out.push_str(&format!("  * {g}\n"));
        }
    }
    if !debrief.implicit_fire_refreshes.is_empty() {
        out.push_str("\nRefreshed implicitly (FIRe):\n");
        for id in &debrief.implicit_fire_refreshes {
            out.push_str(&format!("  * {id}\n"));
        }
    }
    if !debrief.newly_recorded_misconceptions.is_empty() {
        out.push_str("\nMisconceptions to revisit:\n");
        for m in &debrief.newly_recorded_misconceptions {
            out.push_str(&format!("  * {m}\n"));
        }
    }
    if !pending_captures.is_empty() {
        out.push_str("\nPending captures (start one with `intersect start --capture <id>`):\n");
        for c in pending_captures {
            out.push_str(&format!("  * {}: {}\n", c.id, c.concept));
        }
    }
    out
}

/// Renders the surface of `view`. `pending_captures` only matters for debriefs.
pub fn render_surface(view: &ActiveWorkspaceView, pending_captures: &[CaptureItem]) -> String {
    match &view.surface {
        SemanticSurface::PromptAndReasonSurface {
            prompt_markdown,
            scaffold_card,
            explanation_card,
            ..
        } => {
            let mut out = String::new();
            if let Some(exp) = explanation_card {
                out.push_str(&format!("\n[Direct Explanation]\n{exp}\n"));
            }
            if let Some(scaf) = scaffold_card {
                out.push_str(&format!("\n[Micro-Scaffold]\n{scaf}\n"));
            }
            out.push_str(&format!("\n[Prompt]\n{prompt_markdown}\n"));
            out
        }
        SemanticSurface::FlawSpotterSurface {
            numbered_artifact,
            language_or_domain,
            prompt_question,
        } => format!(
            "\n[Spot the Flaw: {language_or_domain}]\n{numbered_artifact}\n\n[Prompt]\n{prompt_question}\n"
        ),
        SemanticSurface::SandboxExerciseSurface {
            starter_artifact,
            language,
            exercise_prompt,
            test_specs,
            last_runner_output,
        } => {
            let mut out = format!("\n[Sandbox Exercise: {language}]\n{exercise_prompt}\n");
            if !test_specs.is_empty() {
                out.push_str("\n[Test Specifications]\n");
                for spec in test_specs {
                    out.push_str(&format!("  * {}: {}\n", spec.name, spec.description));
                }
            }
            out.push_str(&format!("\n[Starter / Draft]\n{starter_artifact}\n"));
            if let Some(runner) = last_runner_output {
                out.push_str(&format!("\n[Runner Output]\n{runner}\n"));
            }
            out
        }
        SemanticSurface::SkillMapSurface {
            nodes,
            proposed_focus,
            placement_review,
            ..
        } => {
            let mut out = format!(
                "\n[{}]\n",
                if *placement_review {
                    "Placement Review - Skill Map"
                } else {
                    "Knowledge Frontier & Progress"
                }
            );
            for n in nodes {
                out.push_str(&format!(
                    "  - {:<28} L{}/L{} {}\n",
                    n.id.as_str(),
                    n.mastery_level.as_u8(),
                    n.target_level.as_u8(),
                    if n.on_frontier { "[FRONTIER]" } else { "" }
                ));
            }
            if let Some(focus) = proposed_focus {
                out.push_str(&format!("Proposed starting focus: {focus}\n"));
            }
            out
        }
        SemanticSurface::ExcerptInterrogationSurface {
            source_id,
            citation,
            excerpt_markdown,
            highlighted_anchor,
            question,
        } => format!(
            "\n[Excerpt Interrogation]\nSource: {source_id} — {citation}\n\n{}\n\nAnchor: {highlighted_anchor}\n\n[Prompt]\n{question}\n",
            highlight_anchor(excerpt_markdown, highlighted_anchor)
        ),
        SemanticSurface::TeachBackSurface {
            target_concept,
            evaluation_criteria,
        } => {
            let mut out = format!("\n[Teach Back] {target_concept}\n");
            if !evaluation_criteria.is_empty() {
                out.push_str("\nExplain it so a peer could apply it, covering:\n");
                for criterion in evaluation_criteria {
                    out.push_str(&format!("  * {criterion}\n"));
                }
            }
            out
        }
        SemanticSurface::SessionDebriefSurface {
            debrief,
            track_completed,
        } => render_debrief(debrief, *track_completed, pending_captures),
    }
}

pub fn render_view(view: &ActiveWorkspaceView, pending_captures: &[CaptureItem]) -> String {
    format!(
        "{}{}{}",
        render_header(view),
        render_feedback(view),
        render_surface(view, pending_captures)
    )
}

/// The verdict and gap line, printed before the surface it belongs to.
fn render_feedback(view: &ActiveWorkspaceView) -> String {
    view.last_feedback
        .as_ref()
        .map_or_else(String::new, |feedback| {
            format!(
                "\n[Feedback: {:?}] {}\n",
                feedback.verdict, feedback.summary
            )
        })
}

pub fn render_sources(result: &ListSourcesResult) -> String {
    if result.sources.is_empty() {
        return "No sources ingested yet. Add one with `intersect ingest <path>`.\n".into();
    }
    let mut out = String::from("\nSources\n");
    for source in &result.sources {
        out.push_str(&format!(
            "  {:<28} {} ({:?}, {} chunks)\n",
            source.source_id.as_str(),
            source.title,
            source.kind,
            source.chunk_count
        ));
    }
    out
}

pub fn render_source_outline(outline: &GetSourceOutlineResult) -> String {
    let source = &outline.source;
    let mut out = format!(
        "\n{} ({})\n  {:?}, {} chunks\n",
        source.title, source.source_id, source.kind, source.chunk_count
    );
    if outline.sections.is_empty() {
        out.push_str("\n  No chapter outline was extracted for this source.\n");
        return out;
    }
    out.push('\n');
    let base_level = outline
        .sections
        .iter()
        .map(|section| section.level)
        .min()
        .unwrap_or(0);
    for (position, section) in outline.sections.iter().enumerate() {
        let indent = "  ".repeat(usize::from(section.level.saturating_sub(base_level)));
        out.push_str(&format!(
            "  {indent}{:>2}. {}{}  ({} chunks)\n",
            position + 1,
            section.title,
            section_page_suffix(section),
            section_chunk_count(section)
        ));
    }
    out
}

pub fn render_plan_book(result: &PlanBookResult) -> String {
    let parent = &result.parent_topic;
    let mut out = format!(
        "\nPlanned book: {} ({})\n  target: {} (L{})\n",
        parent.title,
        parent.topic_id,
        parent.target_level.label(),
        parent.target_level.as_u8()
    );
    if result.chapter_topics.is_empty() {
        out.push_str("  No chapters were planned.\n");
        return out;
    }
    out.push('\n');
    for (position, chapter) in result.chapter_topics.iter().enumerate() {
        out.push_str(&format!(
            "  {:>2}. {}  (topic: {})\n",
            position + 1,
            chapter.title,
            chapter.topic_id
        ));
    }
    out.push_str("\nStart a chapter with: intersect start --topic-id <topic-id>\n");
    out
}

/// Shows the default provider, the model and effort per job, and every provider with its
/// availability.
pub fn render_settings(settings: &SettingsResult) -> String {
    let model = |value: &str| {
        if value.is_empty() {
            "(provider default)".to_owned()
        } else {
            value.to_owned()
        }
    };
    let effort = |value: &str| {
        if value.is_empty() {
            String::new()
        } else {
            format!("effort {value}")
        }
    };
    let mut out = format!("Default provider: {}\n\nJobs\n", settings.default_provider);
    for (name, model_value, effort_value, does) in [
        (
            "Tutor",
            &settings.models.tutor,
            &settings.efforts.tutor,
            "asks the questions and judges your answers",
        ),
        (
            "Course planner",
            &settings.models.architect,
            &settings.efforts.architect,
            "plans the course and its skills",
        ),
        (
            "Exercise writer",
            &settings.models.author,
            &settings.efforts.author,
            "writes the exercises",
        ),
        (
            "Note-taker",
            &settings.models.extractor,
            &settings.efforts.extractor,
            "tracks what you understand after each answer",
        ),
    ] {
        out.push_str(&format!(
            "  {name:<16} {:<22} {:<12} {does}\n",
            model(model_value),
            effort(effort_value)
        ));
    }
    out.push_str(&format!(
        "  {:<16} {:<22} {:<12} unused: it makes no model call\n",
        "Ingestion",
        model(&settings.models.ingestion),
        ""
    ));
    out.push_str("\nProviders\n");
    for provider in &settings.providers {
        let marker = if provider.id == settings.default_provider {
            "*"
        } else {
            " "
        };
        let kind = match provider.kind {
            ProviderKind::CliHarness => "cli",
            ProviderKind::Http => "http",
        };
        let status = match (&provider.available, &provider.unavailable_reason) {
            (true, _) => "available".to_owned(),
            (false, Some(reason)) => format!("unavailable: {reason}"),
            (false, None) => "unavailable".to_owned(),
        };
        out.push_str(&format!(
            "{marker} {:<14} {kind:<5} {status}\n",
            provider.id
        ));
        if !provider.suggested_models.is_empty() {
            out.push_str(&format!(
                "    models: {}\n",
                provider.suggested_models.join(", ")
            ));
        }
        if !provider.effort_levels.is_empty() {
            out.push_str(&format!(
                "    efforts: {}\n",
                provider.effort_levels.join(", ")
            ));
        }
    }
    out
}

/// Lists book containers first, with their planned child chapters grouped beneath them.
pub fn render_topics(topics: &[TopicSummary]) -> String {
    if topics.is_empty() {
        return "No topics yet. Start one with `intersect start \"<topic>\"`.\n".into();
    }
    let mut out = String::from("\nTopics\n");
    let mut rendered = BTreeSet::new();
    for container in topics.iter().filter(|topic| topic.is_book_container) {
        rendered.insert(container.topic_id.clone());
        let children: Vec<&TopicSummary> = topics
            .iter()
            .filter(|topic| topic.parent_topic.as_ref() == Some(&container.topic_id))
            .collect();
        out.push_str(&format!(
            "\n  {} ({})  [book, {} chapters]\n",
            container.title,
            container.topic_id,
            children.len()
        ));
        for child in &children {
            rendered.insert(child.topic_id.clone());
            out.push_str(&format!(
                "    {:<12} {} ({})\n",
                topic_status(child),
                child.title,
                child.topic_id
            ));
        }
        if children.is_empty() {
            out.push_str("    no chapters planned yet\n");
        }
    }
    for topic in topics
        .iter()
        .filter(|topic| !rendered.contains(&topic.topic_id))
    {
        out.push_str(&format!(
            "  {:<12} {} ({})\n",
            topic_status(topic),
            topic.title,
            topic.topic_id
        ));
    }
    out
}

fn topic_status(topic: &TopicSummary) -> String {
    if topic.is_book_container {
        "Book".into()
    } else if topic.subskill_count == 0 {
        "Not started".into()
    } else {
        format!("{} skills", topic.subskill_count)
    }
}

fn section_page_suffix(section: &SourceSection) -> String {
    match (section.page_start, section.page_end) {
        (Some(start), Some(end)) if start == end => format!(", p. {start}"),
        (Some(start), Some(end)) => format!(", p. {start}–{end}"),
        (Some(start), None) => format!(", p. {start}"),
        (None, Some(end)) => format!(", p. –{end}"),
        (None, None) => String::new(),
    }
}

fn section_chunk_count(section: &SourceSection) -> u32 {
    if section.chunk_end >= section.chunk_start {
        section.chunk_end - section.chunk_start + 1
    } else {
        0
    }
}

/// Where `anchor` sits in `source`, treating any run of whitespace in the source as a match for
/// one space in the anchor. Mirrors the Rust-side validation used when authoring the artifact.
fn anchor_range(source: &str, anchor: &str) -> Option<std::ops::Range<usize>> {
    let mut words = anchor.split_whitespace();
    let first = words.next()?;
    let rest: Vec<&str> = words.collect();
    source.match_indices(first).find_map(|(start, _)| {
        let mut end = start + first.len();
        for word in &rest {
            let tail = &source[end..];
            let gap = tail.len() - tail.trim_start().len();
            if gap == 0 || !tail[gap..].starts_with(word) {
                return None;
            }
            end += gap + word.len();
        }
        Some(start..end)
    })
}

/// Emphasizes the anchor inside the excerpt when it can be located; the caller always prints the
/// plain `Anchor:` line too, so terminals that strip Markdown still show it.
fn highlight_anchor(excerpt: &str, anchor: &str) -> String {
    match anchor_range(excerpt, anchor) {
        Some(range) => format!(
            "{}**{}**{}",
            &excerpt[..range.start],
            &excerpt[range.clone()],
            &excerpt[range.end..]
        ),
        None => excerpt.to_owned(),
    }
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// What a delete or start-over would change, in plain words.
pub fn render_removal_preview(preview: &RemovalPreview) -> String {
    let what = if preview.is_book { "book" } else { "track" };
    let mut parts = Vec::new();
    if preview.chapters > 0 {
        parts.push(count(preview.chapters, "chapter", "chapters"));
    }
    if preview.skills > 0 {
        parts.push(count(preview.skills, "skill", "skills"));
    }
    if preview.sessions > 0 {
        parts.push(count(preview.sessions, "session", "sessions"));
    }
    if preview.beliefs > 0 {
        parts.push(count(
            preview.beliefs,
            "recorded belief",
            "recorded beliefs",
        ));
    }
    if preview.sources > 0 {
        parts.push(count(preview.sources, "source", "sources"));
    }
    let list = if parts.is_empty() {
        "nothing else".to_owned()
    } else {
        parts.join(", ")
    };
    let mut out = String::new();
    match preview.operation {
        RemovalOperation::DeleteTopic => {
            out.push_str(&format!(
                "\nDelete {what} \"{}\" ({})\n  Removes: {list}.\n",
                preview.title, preview.target
            ));
        }
        RemovalOperation::ResetTopic => {
            out.push_str(&format!(
                "\nStart {what} \"{}\" ({}) over\n  Clears {list}, and sets the skills back to new. \
                 Its skill map and sources stay.\n",
                preview.title, preview.target
            ));
        }
        RemovalOperation::DeleteSession => {
            out.push_str(&format!(
                "\nDelete session {} ({})\n  Progress it already earned stays.\n",
                preview.target, preview.title
            ));
        }
        RemovalOperation::DeleteSource => {
            out.push_str(&format!(
                "\nDelete source \"{}\" ({})\n",
                preview.title, preview.target
            ));
            if !preview.blocked_by.is_empty() {
                out.push_str("  Still used by:\n");
                for topic in &preview.blocked_by {
                    out.push_str(&format!("    - {} ({})\n", topic.title, topic.topic_id));
                }
                out.push_str("  Delete or start those over first.\n");
            }
        }
        RemovalOperation::DeleteCapture => {
            out.push_str(&format!(
                "\nDelete captured concept \"{}\" ({})\n",
                preview.title, preview.target
            ));
        }
    }
    if preview.shared_skills_kept > 0 {
        out.push_str(&format!(
            "  {} shared with other tracks and keep their progress.\n",
            count(preview.shared_skills_kept, "skill is", "skills are")
        ));
    }
    if preview.operation == RemovalOperation::DeleteTopic
        && preview.removable_sources > 0
        && preview.sources == 0
    {
        out.push_str(&format!(
            "  {} only this {what} uses. Add --sources to remove {}.\n",
            count(preview.removable_sources, "source is", "sources are"),
            if preview.removable_sources == 1 {
                "it"
            } else {
                "them"
            }
        ));
    }
    out.push_str(
        "  Your original files are not touched. Removed files go to the vault's .trash folder.\n",
    );
    out
}

pub fn render_removal_result(result: &RemovalResult) -> String {
    let verb = match result.preview.operation {
        RemovalOperation::ResetTopic => "Started over",
        _ => "Deleted",
    };
    format!(
        "{verb} \"{}\". Copy files back from {} to undo it.\n",
        result.preview.title, result.trash_path
    )
}
