use intersect_domain::{
    AssessmentVerdict, SessionStage, SkillDag, StudyLanguage, SubskillId, TrackPhase, TurnMode,
    TutorTurnOutput,
};
use thiserror::Error;

/// Hard cap on the MicroScaffold foothold. A deterministic character count avoids brittle
/// sentence and abbreviation heuristics such as `p. 154` or `e.g.`.
pub const MAX_SCAFFOLD_CHARS: usize = 700;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ValidationError {
    #[error("question must not be empty")]
    EmptyQuestion,
    #[error("verdict is required when responding to a learner submission")]
    MissingVerdict,
    #[error(
        "question contains {0} question marks outside code and quotes; ask one question per turn"
    )]
    MultipleQuestions(usize),
    #[error("question appears to contain a multi-part numbered or bulleted question list")]
    MultiPartList,
    #[error(
        "question appears to be a two-clause compound question; ask one single thing to answer"
    )]
    CompoundQuestion,
    #[error("scaffold_markdown is {len} chars; the foothold must stay within {max} characters")]
    ScaffoldTooLong { len: usize, max: usize },
    #[error(
        "scaffold_markdown is forbidden in phase {phase:?} mode {mode:?} (scaffolds_used={scaffolds_used})"
    )]
    ScaffoldNotAllowed {
        phase: TrackPhase,
        mode: TurnMode,
        scaffolds_used: u8,
    },
    #[error(
        "explanation_markdown is forbidden in phase {phase:?} mode {mode:?} before reveal threshold ({failed_attempts}/{reveal_threshold})"
    )]
    ExplanationNotAllowed {
        phase: TrackPhase,
        mode: TurnMode,
        failed_attempts: u8,
        reveal_threshold: u8,
    },
    #[error(
        "scaffold_markdown is forbidden in {stage:?}: this turn is a single hint-locked assessment"
    )]
    ScaffoldNotAllowedInStage { stage: SessionStage },
    #[error(
        "explanation_markdown is forbidden in {stage:?}: this turn is a single hint-locked assessment"
    )]
    ExplanationNotAllowedInStage { stage: SessionStage },
}

/// Index just past the closer of a literal whose opener ended before `from`, or
/// `None` when it is never closed (the opener is then plain text).
fn find_closer(chars: &[char], from: usize, closer: &[char], escapes: bool) -> Option<usize> {
    let mut i = from;
    while i + closer.len() <= chars.len() {
        if escapes && chars[i] == '\\' {
            i += 2;
        } else if chars[i..i + closer.len()] == *closer {
            return Some(i + closer.len());
        } else {
            i += 1;
        }
    }
    None
}

/// Removes fenced code blocks, inline code spans, and quoted literals ("..." and
/// curly quotes) so `?` characters in code (Rust `?`, SQL placeholders) or quotes do not
/// count as questions. An opener with no closer is kept as plain text so it cannot hide later `?`.
fn strip_code_and_quotes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let n = chars.len();
    let mut i = 0;

    while i < n {
        let (opener_len, closer, escapes): (usize, &[char], bool) = match chars[i] {
            '`' if chars[i..].starts_with(&['`', '`', '`']) => (3, &['`', '`', '`'], false),
            '`' => (1, &['`'], false),
            '"' => (1, &['"'], true),
            '\u{201c}' => (1, &['\u{201d}'], false),
            _ => {
                out.push(chars[i]);
                i += 1;
                continue;
            }
        };

        match find_closer(&chars, i + opener_len, closer, escapes) {
            Some(next) => {
                out.push(' ');
                i = next;
            }
            None => {
                out.extend(&chars[i..i + opener_len]);
                i += opener_len;
            }
        }
    }

    out
}

fn is_list_item_prefix(line: &str) -> bool {
    let trimmed = line.trim_start();
    if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("• ") {
        return true;
    }
    let bytes = trimmed.as_bytes();
    // Match `1. `, `2) `, `a) `, `b. `
    if bytes.len() >= 3
        && (bytes[0].is_ascii_digit() || bytes[0].is_ascii_lowercase())
        && (bytes[1] == b'.' || bytes[1] == b')')
        && bytes[2] == b' '
    {
        return true;
    }
    false
}

/// Interrogative words that open a question clause.
const INTERROGATIVE_WORDS: &[&str] = &[
    "what", "how", "which", "when", "why", "who", "whom", "whose", "where",
];

/// Strict wh-words that indicate a new independent question even without a preceding comma
/// (excludes subordinate/relative `when`, `which`, `where`, `who` to avoid false positives on
/// "when X crashes and when Y recovers" or "which must hold and which breaks").
const UNCOMMA_COMPOUND_WH: &[&str] = &["what", "how", "why"];

/// Auxiliary/modal verbs that can open a yes/no question clause (e.g. "Is X..., and would Y...?").
const AUXILIARY_STARTERS: &[&str] = &[
    "is", "are", "was", "were", "do", "does", "did", "can", "could", "should", "would", "will",
    "has", "have",
];

fn alpha_word(token: &str) -> String {
    token
        .chars()
        .filter(|c| c.is_alphabetic())
        .collect::<String>()
        .to_ascii_lowercase()
}

fn is_question_word(word: &str) -> bool {
    INTERROGATIVE_WORDS.contains(&word) || AUXILIARY_STARTERS.contains(&word)
}

/// Detects a two-clause compound question inside one `?`:
/// - comma/semicolon-coordinated second question (`, and/or <q-word> ...`, `; [and] <q-word> ...`),
///   or uncomma'd `and what/how/why ...` with at least two substantive words before `?`,
/// - only after a question clause has already started (via an interrogative or a sentence-initial
///   auxiliary verb).
///
/// Short single-target tags (", and why?", ", and where?") and subordinate/relative clauses
/// ("when X crashes and when Y recovers", "which must hold and which breaks") stay allowed.
fn has_compound_question(cleaned: &str) -> bool {
    let normalized = cleaned.replace(',', " , ").replace(';', " ; ");
    let tokens: Vec<&str> = normalized.split_whitespace().collect();
    let mut saw_question_head = false;
    for (i, token) in tokens.iter().enumerate() {
        let lower = alpha_word(token);
        let at_sentence_start = i == 0
            || tokens[i - 1].ends_with('.')
            || tokens[i - 1].ends_with('!')
            || tokens[i - 1].ends_with(':');
        if INTERROGATIVE_WORDS.contains(&lower.as_str())
            || (at_sentence_start && AUXILIARY_STARTERS.contains(&lower.as_str()))
        {
            saw_question_head = true;
            continue;
        }
        if !saw_question_head {
            continue;
        }

        let preceded_by_punct = i > 0 && matches!(tokens[i - 1], "," | ";");
        let second_q_idx = if token.eq_ignore_ascii_case("and") || token.eq_ignore_ascii_case("or")
        {
            let Some(next) = tokens.get(i + 1) else {
                continue;
            };
            let next_word = alpha_word(next);
            let is_second_q = if preceded_by_punct {
                is_question_word(&next_word)
            } else {
                token.eq_ignore_ascii_case("and")
                    && UNCOMMA_COMPOUND_WH.contains(&next_word.as_str())
            };
            if !is_second_q {
                continue;
            }
            i + 1
        } else if *token == ";" {
            let Some(next) = tokens.get(i + 1) else {
                continue;
            };
            if next.eq_ignore_ascii_case("and") || next.eq_ignore_ascii_case("or") {
                continue;
            }
            if !is_question_word(&alpha_word(next)) {
                continue;
            }
            i + 1
        } else {
            continue;
        };

        let mut substantive = 0usize;
        for tail in &tokens[second_q_idx + 1..] {
            if tail.contains('?') {
                break;
            }
            if tail.chars().any(|c| c.is_alphanumeric()) {
                substantive += 1;
            }
            if substantive >= 2 {
                return true;
            }
        }
    }
    false
}

/// Swedish question words that can open the first clause.
const SV_INTERROGATIVE_WORDS: &[&str] = &[
    "vad", "varför", "hur", "vilken", "vilket", "vilka", "vem", "var", "när",
];

/// Interrogatives that open a coordinated second clause. The brief calls these out explicitly.
const SV_SECOND_QUESTION_WORDS: &[&str] = &["vad", "varför", "hur"];

const SV_COMPOUND_COORDINATORS: &[&str] = &["och", "samt"];

fn has_compound_question_for(cleaned: &str, language: StudyLanguage) -> bool {
    match language {
        StudyLanguage::English => has_compound_question(cleaned),
        StudyLanguage::Swedish => has_swedish_compound_question(cleaned),
    }
}

/// Detects `..., och vad/varför/hur ...?` and `... samt vad/varför/hur ...?` when the coordinated
/// clause carries at least one substantive word before the closing `?`. Short tags like
/// `..., och varför?` stay allowed, matching the English rule.
fn has_swedish_compound_question(cleaned: &str) -> bool {
    let normalized = cleaned.replace(',', " , ").replace(';', " ; ");
    let tokens: Vec<&str> = normalized.split_whitespace().collect();
    let mut saw_question_head = false;
    for (i, token) in tokens.iter().enumerate() {
        let lower = alpha_word(token);
        if SV_INTERROGATIVE_WORDS.contains(&lower.as_str()) {
            saw_question_head = true;
            continue;
        }
        if !saw_question_head || !SV_COMPOUND_COORDINATORS.contains(&lower.as_str()) || i == 0 {
            continue;
        }
        let Some(next) = tokens.get(i + 1) else {
            continue;
        };
        if !SV_SECOND_QUESTION_WORDS.contains(&alpha_word(next).as_str()) {
            continue;
        }
        let mut substantive = 0usize;
        for tail in &tokens[i + 2..] {
            if tail.contains('?') {
                break;
            }
            if tail.chars().any(|c| c.is_alphanumeric()) {
                substantive += 1;
            }
            if substantive >= 1 {
                return true;
            }
        }
    }
    false
}

pub fn validate_single_question(question: &str) -> Result<(), ValidationError> {
    validate_single_question_with_language(question, StudyLanguage::English)
}

pub fn validate_single_question_with_language(
    question: &str,
    language: StudyLanguage,
) -> Result<(), ValidationError> {
    let trimmed = question.trim();
    if trimmed.is_empty() {
        return Err(ValidationError::EmptyQuestion);
    }

    let cleaned = strip_code_and_quotes(trimmed);
    let qmarks = cleaned.chars().filter(|&c| c == '?').count();
    if qmarks > 1 {
        return Err(ValidationError::MultipleQuestions(qmarks));
    }

    // Detect multi-part lists asking multiple prompts (2+ numbered/bulleted prompt lines).
    let list_prompt_lines = cleaned
        .lines()
        .filter(|line| {
            let t = line.trim();
            is_list_item_prefix(t) && t.len() > 4
        })
        .count();
    if list_prompt_lines >= 2 {
        return Err(ValidationError::MultiPartList);
    }

    if has_compound_question_for(cleaned.as_str(), language) {
        return Err(ValidationError::CompoundQuestion);
    }

    Ok(())
}

/// Field allow-list for FrontierClimb-style turns. See [`validate_turn_fields_in_stage`].
pub fn validate_turn_fields(
    output: &mut TutorTurnOutput,
    phase: TrackPhase,
    turn_mode: TurnMode,
    failed_attempts: u8,
    reveal_threshold: u8,
    scaffolds_used: u8,
    submission_pending: bool,
) -> Result<(), ValidationError> {
    validate_turn_fields_in_stage(
        output,
        phase,
        SessionStage::FrontierClimb,
        turn_mode,
        failed_attempts,
        reveal_threshold,
        scaffolds_used,
        submission_pending,
    )
}

/// Stage-aware field allow-list. ColdRecall, CompressedSynthesis, and surprise-review turns are
/// single hint-locked assessments: neither a scaffold nor an explanation is ever allowed.
#[allow(clippy::too_many_arguments)]
pub fn validate_turn_fields_in_stage(
    output: &mut TutorTurnOutput,
    phase: TrackPhase,
    stage: SessionStage,
    turn_mode: TurnMode,
    failed_attempts: u8,
    reveal_threshold: u8,
    scaffolds_used: u8,
    submission_pending: bool,
) -> Result<(), ValidationError> {
    validate_turn_fields_in_stage_with_language(
        output,
        phase,
        stage,
        turn_mode,
        failed_attempts,
        reveal_threshold,
        scaffolds_used,
        submission_pending,
        StudyLanguage::English,
    )
}

/// Same allow-list, with the compound-question gate evaluated in the topic's study language.
#[allow(clippy::too_many_arguments)]
pub fn validate_turn_fields_in_stage_with_language(
    output: &mut TutorTurnOutput,
    phase: TrackPhase,
    stage: SessionStage,
    turn_mode: TurnMode,
    failed_attempts: u8,
    reveal_threshold: u8,
    scaffolds_used: u8,
    submission_pending: bool,
    language: StudyLanguage,
) -> Result<(), ValidationError> {
    let has_scaffold = output
        .scaffold_markdown
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let has_explanation = output
        .explanation_markdown
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());

    match phase {
        TrackPhase::Diagnostic => {
            if has_scaffold {
                return Err(ValidationError::ScaffoldNotAllowed {
                    phase,
                    mode: turn_mode,
                    scaffolds_used,
                });
            }
            if has_explanation {
                return Err(ValidationError::ExplanationNotAllowed {
                    phase,
                    mode: turn_mode,
                    failed_attempts,
                    reveal_threshold,
                });
            }
            // Suppress any explanatory feedback during diagnostic calibration.
            if let Some(verdict) = output.verdict.as_mut() {
                verdict.explanation_of_gap = None;
            }
        }
        TrackPhase::FinalAssessment => {
            if has_scaffold {
                return Err(ValidationError::ScaffoldNotAllowed {
                    phase,
                    mode: turn_mode,
                    scaffolds_used,
                });
            }
            if has_explanation {
                return Err(ValidationError::ExplanationNotAllowed {
                    phase,
                    mode: turn_mode,
                    failed_attempts,
                    reveal_threshold,
                });
            }
        }
        TrackPhase::DeepStudySession => {
            let hint_locked = turn_mode == TurnMode::SurpriseReview
                || (matches!(
                    stage,
                    SessionStage::ColdRecall | SessionStage::CompressedSynthesis
                ) && turn_mode != TurnMode::PrereqCheck);
            if hint_locked {
                if has_scaffold {
                    return Err(ValidationError::ScaffoldNotAllowedInStage { stage });
                }
                if has_explanation {
                    return Err(ValidationError::ExplanationNotAllowedInStage { stage });
                }
            }
            let scaffold_allowed = turn_mode == TurnMode::MicroScaffold && scaffolds_used == 0;
            if has_scaffold && !scaffold_allowed {
                return Err(ValidationError::ScaffoldNotAllowed {
                    phase,
                    mode: turn_mode,
                    scaffolds_used,
                });
            }
            if has_scaffold && scaffold_allowed {
                let len = output
                    .scaffold_markdown
                    .as_deref()
                    .unwrap_or_default()
                    .trim()
                    .chars()
                    .count();
                if len > MAX_SCAFFOLD_CHARS {
                    return Err(ValidationError::ScaffoldTooLong {
                        len,
                        max: MAX_SCAFFOLD_CHARS,
                    });
                }
            }

            let explanation_allowed =
                turn_mode == TurnMode::JustTellMe || failed_attempts >= reveal_threshold;
            if has_explanation && !explanation_allowed {
                return Err(ValidationError::ExplanationNotAllowed {
                    phase,
                    mode: turn_mode,
                    failed_attempts,
                    reveal_threshold,
                });
            }
        }
        TrackPhase::Review => {
            if has_scaffold {
                return Err(ValidationError::ScaffoldNotAllowed {
                    phase,
                    mode: turn_mode,
                    scaffolds_used,
                });
            }
            if has_explanation && !submission_pending {
                return Err(ValidationError::ExplanationNotAllowed {
                    phase,
                    mode: turn_mode,
                    failed_attempts,
                    reveal_threshold,
                });
            }
        }
        _ => {}
    }

    if submission_pending
        && turn_mode != TurnMode::JustTellMe
        && matches!(
            phase,
            TrackPhase::Diagnostic
                | TrackPhase::DeepStudySession
                | TrackPhase::FinalAssessment
                | TrackPhase::Review
        )
        && output.verdict.is_none()
    {
        return Err(ValidationError::MissingVerdict);
    }

    // Validate the active prompt question whenever the phase expects a learner response.
    if matches!(
        phase,
        TrackPhase::Diagnostic | TrackPhase::DeepStudySession | TrackPhase::FinalAssessment
    ) || (phase == TrackPhase::Review && !submission_pending)
    {
        validate_single_question_with_language(&output.question, language)?;
    }

    Ok(())
}

pub fn validate_suspected_prereq(
    verdict: &mut AssessmentVerdict,
    dag: &SkillDag,
    current_subskill: &SubskillId,
) {
    if let Some(ref suspected) = verdict.suspected_weak_prereq {
        let valid = dag
            .subskills
            .get(current_subskill)
            .is_some_and(|s| s.prerequisites.contains(suspected));
        if !valid {
            verdict.suspected_weak_prereq = None;
        }
    }
}
