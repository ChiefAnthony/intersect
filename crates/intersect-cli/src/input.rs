//! Parsing of learner input typed at the interactive prompts.

use intersect_domain::CodeSpan;

/// Parses line selections such as `3`, `3-4,7` or `2, 5-6` into inclusive 1-based spans.
pub fn parse_spans(raw: &str) -> Result<Vec<CodeSpan>, String> {
    let mut spans = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (start, end) = match part.split_once('-') {
            Some((a, b)) => (parse_line(a)?, parse_line(b)?),
            None => {
                let n = parse_line(part)?;
                (n, n)
            }
        };
        if start > end {
            return Err(format!("`{part}` runs backwards"));
        }
        spans.push(CodeSpan {
            start_line: start,
            end_line: end,
        });
    }
    if spans.is_empty() {
        return Err("select at least one line, e.g. `3` or `3-4,7`".into());
    }
    Ok(spans)
}

fn parse_line(raw: &str) -> Result<u32, String> {
    let n: u32 = raw
        .trim()
        .parse()
        .map_err(|_| format!("`{}` is not a line number", raw.trim()))?;
    if n == 0 {
        return Err("lines are numbered from 1".into());
    }
    Ok(n)
}

/// The choices at a block debrief.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DebriefChoice {
    NextBlock,
    EndBlock,
}

pub fn parse_debrief_choice(raw: &str) -> Option<DebriefChoice> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "next" | "n" | "" => Some(DebriefChoice::NextBlock),
        "end" | "e" | "quit" | "exit" => Some(DebriefChoice::EndBlock),
        _ => None,
    }
}

/// The submission actions available on a `SandboxExerciseSurface`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxAction {
    RunTests,
    SubmitFinal,
}

pub fn parse_sandbox_action(raw: &str) -> Option<SandboxAction> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "run" | "r" | "test" | "tests" => Some(SandboxAction::RunTests),
        "submit" | "s" | "final" => Some(SandboxAction::SubmitFinal),
        _ => None,
    }
}
