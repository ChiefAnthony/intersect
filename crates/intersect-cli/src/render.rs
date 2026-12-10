//! Plain-text rendering of workspace views for the interactive terminal.
//!
//! Rendering reads only the view, never session state. The header already carries the masked
//! `visible_focus` and `turn_mode`, so a stealth surprise review cannot leak through here.

use intersect_domain::{ActiveWorkspaceView, CaptureItem, DebriefSummary, SemanticSurface};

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
        SemanticSurface::SessionDebriefSurface {
            debrief,
            track_completed,
        } => render_debrief(debrief, *track_completed, pending_captures),
        other => format!(
            "\n{}\n",
            serde_json::to_string_pretty(other).unwrap_or_default()
        ),
    }
}

pub fn render_view(view: &ActiveWorkspaceView, pending_captures: &[CaptureItem]) -> String {
    format!(
        "{}{}",
        render_header(view),
        render_surface(view, pending_captures)
    )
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
