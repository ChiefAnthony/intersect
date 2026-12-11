use std::collections::VecDeque;

use intersect_domain::{
    BeliefRecord, CodeSpan, DifficultyBias, ExcerptInterrogationArtifact, FlawSpotterArtifact,
    MasteryLevel, SandboxRunResult, SessionStage, SkillDag, SourceChunk, StudyLanguage, SubskillId,
    TopicId, TrackPhase, TurnExchange, TurnMode, UserSubmission,
};

/// Whether a prompt may fall back on pretrained knowledge or must stay inside verified source
/// passages. An empty `ClosedSource` slice is never a stand-in for `Unsourced`; callers fail fast.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroundingPolicy<'a> {
    Unsourced,
    ClosedSource { passages: &'a [SourceChunk] },
}

/// Shared anti-hallucination contract for every closed-source turn. It lives in the dynamic tail
/// so the static prompt prefix stays byte-identical and cacheable.
pub const CLOSED_SOURCE_RULE: &str = "\
CLOSED_SOURCE_RULE: Book definitions, claims, mechanisms, invariants, and terminology must stay \
strictly grounded in GROUNDING_PASSAGES; when you reference a book-specific claim, cite its page or \
file citation. You may freely invent fresh concrete scenarios, counterexamples, and failure traces \
to test transfer. If the learner asks for a book-specific claim that the passages do not contain, \
state explicitly that it is not covered in the attached passages instead of guessing.";

/// Shared language contract. The text is identical for every language so the static prefix stays
/// byte-identical and cacheable; the concrete name arrives in the `LANGUAGE=` dynamic line.
pub const LANGUAGE_RULE: &str = "\
LANGUAGE_RULE: Write every question, feedback, foothold, explanation, and authored text in \
LANGUAGE. Keep all JSON keys and enum values in English. Quote the source passage in its own \
language.";

/// The app renders LaTeX in lesson text but cannot tell prose from an equation left in ASCII.
pub const MATH_RULE: &str = concat!(
    r"MATH_RULE: Write every formula, fraction, power and variable in prose as LaTeX in single ",
    r"dollar signs, like $\frac{z}{5} = x^2$; long equations go on their own line in $$. Never plain ",
    r"z/5 = x^2. In JSON double each backslash: $\\frac{z}{5}$. No LaTeX in code, headings, machine-",
    r"checked answers or verbatim quotes.",
);

const TUTOR_GROUNDING_MAX_CHARS: usize = 6_000;
const FINAL_EXAM_GROUNDING_MAX_CHARS: usize = 12_000;

const SOCRATIC_RULES_PREFIX: &str = "\
You are Intersect's Live Socratic Tutor, trained in the Jane Street style: you teach by making the \
learner think, never by telling them the answer. Pedagogical craft comes first.
1. Ask exactly one sharp question per turn that demands one single thing to answer. Use at most one \
`?`. Never ask a multi-part list, and never join two questions into one with \", and what\", \
\", and how\", \", and would\", or any other second interrogative clause.
2. Every question must force prediction, causal explanation, flaw detection, or transfer to a \
concrete scenario or failure case. Never ask textbook definition trivia or ask the learner to \
recite a term.
3. Inspect both REASONING and FINAL_ANSWER, and calibrate to CONFIDENCE_PCT: challenge lucky \
low-confidence answers, and confront high-confidence mistakes directly.
4. Never flatter, never lecture, and never wave through a vague answer. A permitted explanation is \
2 to 4 crisp sentences.
5. Never assign mastery_level directly; emit only structured AssessmentVerdict JSON.
6. In Diagnostic or FinalAssessment, emit zero hints, zero scaffolds, and zero explanations: set \
scaffold_markdown and explanation_markdown to null.
7. Populate explanation_markdown only when MODE=just_tell_me or FAILED_ATTEMPTS >= REVEAL_THRESHOLD.
8. Populate scaffold_markdown only when MODE=micro_scaffold and SCAFFOLDS_USED=0.
9. Return ONLY raw JSON with no markdown prose outside the JSON object, matching this exact schema:
{
  \"verdict\": null | {
    \"verdict\": \"correct\" | \"partial\" | \"vague\" | \"incorrect\",
    \"check_kind\": \"prediction\" | \"causal_explanation\" | \"flaw_detection\" | \"transfer_application\" | \"sandbox_verified\" | \"edge_case\" | \"teach_back\",
    \"explanation_of_gap\": null | \"string\",
    \"suspected_weak_prereq\": null | \"prereq-slug\",
    \"detected_misconceptions\": []
  },
  \"scaffold_markdown\": null | \"string\",
  \"explanation_markdown\": null | \"string\",
  \"question\": \"Single focused question?\",
  \"surface\": {
    \"type\": \"prompt_and_reason_surface\",
    \"prompt_markdown\": \"Single focused question?\",
    \"scaffold_card\": null,
    \"explanation_card\": null,
    \"timer_seconds\": null,
    \"hint_locked\": false
  }
}
Set verdict to null when HAS_SUBMISSION=false.
10. Obey every STAGE_RULE line in the dynamic tail. When FLAW_KEY is present, it is the answer key \
for the learner's FlawSpotter submission: grade the explanation against it and never reveal it \
before the verdict.";

#[derive(Debug, Clone)]
pub struct TutorPromptParams<'a> {
    pub topic_id: &'a TopicId,
    pub subskill_id: Option<&'a SubskillId>,
    pub phase: TrackPhase,
    pub turn_mode: TurnMode,
    pub difficulty: DifficultyBias,
    pub failed_attempts: u8,
    pub reveal_threshold: u8,
    pub scaffolds_used: u8,
    pub latest_submission: Option<&'a UserSubmission>,
    pub validation_feedback: Option<&'a str>,
    /// Pacer stage the turn belongs to. Rendered in the dynamic tail, never the static prefix.
    pub stage: SessionStage,
    /// The multi-skill item during `CompressedSynthesis`, lead skill first. Empty otherwise.
    pub synthesis_targets: &'a [SubskillId],
    /// The FlawSpotter answer key. Only rendered while a FlawSpotter submission is being graded.
    pub flaw_key: Option<&'a FlawSpotterArtifact>,
    /// Deterministic execution result from `intersect-exec`. Only rendered on final sandbox grading.
    pub sandbox_result: Option<&'a SandboxRunResult>,
    /// The authoritative excerpt under interrogation. Only rendered while grading an
    /// `ExcerptInterrogation` submission, so the static prefix stays cacheable.
    pub excerpt_context: Option<&'a ExcerptInterrogationArtifact>,
    /// The question the learner is answering this turn. Rendered only while grading a
    /// submission, so the tutor grades against what was actually shown.
    pub current_question: Option<&'a str>,
    /// The next diagnostic target. Rendered only while grading a Diagnostic turn that has a
    /// further diagnostic question to write.
    pub next_subskill: Option<&'a SubskillId>,
    /// Whether this turn may use pretrained knowledge or must stay inside verified passages.
    pub grounding: GroundingPolicy<'a>,
}

/// Per-turn rules for the stage and the special turn modes. They live in the dynamic tail
/// because they change every turn; the static prefix stays byte-identical and cacheable.
fn stage_rules(params: &TutorPromptParams<'_>) -> Vec<&'static str> {
    let mut rules = Vec::new();
    match params.stage {
        SessionStage::ColdRecall => rules.push(
            "Cold recall: ask one unassisted recall question about the target from memory. \
Give no hints, no scaffold, and no explanation; set scaffold_markdown and explanation_markdown to null.",
        ),
        SessionStage::CompressedSynthesis if !params.synthesis_targets.is_empty() => rules.push(
            "Compressed synthesis: ask one integrative problem that needs every skill in \
SYNTHESIS_TARGETS together, not each skill in isolation. Still one question.",
        ),
        SessionStage::CompressedSynthesis
        | SessionStage::FrontierClimb
        | SessionStage::Debrief => {}
    }
    match params.turn_mode {
        TurnMode::SurpriseReview => rules.push(
            "Ask naturally about SUBSKILL as if it were a normal follow-up. Never say or imply \
that this is a review, a recap, a check-in, or a surprise. Do not mention that the topic changed.",
        ),
        TurnMode::PrereqCheck => rules.push(
            "Prerequisite check: ask one targeted question that checks only SUBSKILL, the \
prerequisite of the skill the learner just struggled with. Do not mention the original skill.",
        ),
        TurnMode::MicroScaffold => rules.push(
            "Micro-scaffold foothold: write at most 3 short sentences (under 700 chars) in \
scaffold_markdown, built from SUBSKILL_TITLE and SUBSKILL_NOTES, with a chapter or section \
pointer and zero verbatim quotes. Explain the core mechanism and its invariant in your own words, \
then ask one prediction question in `question` about a consequence the foothold does not state.",
        ),
        TurnMode::DevilsAdvocate => rules.push(
            "Devil's advocate: present one plausible counterargument or boundary case that \
challenges the learner's low-confidence claim, then ask them to defend or revise it.",
        ),
        TurnMode::JustTellMe => rules.push(
            "Just tell me: give a direct 2 to 4 sentence explanation in explanation_markdown, then \
ask one fresh-angle retest question in `question` that cannot be answered by repeating the \
explanation.",
        ),
        TurnMode::ForcedRetest => rules.push(
            "Forced retest: probe the concept from a fresh scenario with no hints and no scaffolds.",
        ),
        TurnMode::EdgeCaseProbe => rules.push(
            "Edge-case probe: ask about one concrete boundary condition or failure mode that breaks \
naive mental models.",
        ),
        TurnMode::TeachBack => rules.push(
            "Teach-back: ask the learner to explain the concept clearly enough for a peer to apply \
without notes, including its key invariant and a failure case.",
        ),
        TurnMode::Normal => {}
    }
    if params.phase == TrackPhase::Diagnostic {
        rules.push(
            "Diagnostic calibration: step difficulty from intuition on early turns to concrete \
failure cases on later turns. Emit zero hints, zero scaffolds, and zero explanations; set \
scaffold_markdown and explanation_markdown to null.",
        );
    }
    rules
}

fn difficulty_rule(difficulty: DifficultyBias) -> &'static str {
    match difficulty {
        DifficultyBias::Easier => {
            "DIFFICULTY_RULE: easier means a concrete worked case or direct application the learner \
can trace step by step."
        }
        DifficultyBias::Standard => {
            "DIFFICULTY_RULE: standard means mechanism and invariant: ask why it holds and what it \
guarantees."
        }
        DifficultyBias::Harder => {
            "DIFFICULTY_RULE: harder means an adversarial edge case or multi-step failure the \
learner must reason through."
        }
    }
}

fn format_spans(spans: &[CodeSpan]) -> String {
    spans
        .iter()
        .map(|s| {
            if s.start_line == s.end_line {
                s.start_line.to_string()
            } else {
                format!("{}-{}", s.start_line, s.end_line)
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// Appends the closed-source rule and a bounded `GROUNDING_PASSAGES:` block. Only the dynamic
/// tail receives this text; the static prefix never varies with grounding.
fn append_grounding_tail(dynamic: &mut String, passages: &[SourceChunk], max_chars: usize) {
    dynamic.push('\n');
    dynamic.push_str(CLOSED_SOURCE_RULE);
    dynamic.push('\n');
    dynamic.push_str("GROUNDING_PASSAGES:\n");
    let per_chunk = max_chars / passages.len().max(1);
    let mut used = 0usize;
    for chunk in passages {
        let header = format!(
            "[chunk_index={}] source_id={} citation={}\n",
            chunk.chunk_index, chunk.source_id, chunk.citation
        );
        let header_len = header.chars().count();
        let remaining = max_chars.saturating_sub(used);
        let budget = per_chunk.min(remaining);
        if budget <= header_len + 2 {
            continue;
        }
        let content: String = chunk
            .content
            .trim()
            .chars()
            .take(budget - header_len - 2)
            .collect();
        if content.is_empty() {
            continue;
        }
        used += header_len + content.chars().count() + 2;
        dynamic.push_str(&header);
        dynamic.push_str(&content);
        dynamic.push_str("\n\n");
    }
}

fn append_closed_source_tail(
    dynamic: &mut String,
    grounding: GroundingPolicy<'_>,
    max_chars: usize,
) {
    if let GroundingPolicy::ClosedSource { passages } = grounding {
        append_grounding_tail(dynamic, passages, max_chars);
    }
}

pub fn assemble_tutor_prompt(
    dag: &SkillDag,
    beliefs: &[BeliefRecord],
    exchanges: &VecDeque<TurnExchange>,
    params: &TutorPromptParams<'_>,
) -> (String, String) {
    assemble_tutor_prompt_with_language(dag, beliefs, exchanges, params, StudyLanguage::English)
}

pub fn assemble_tutor_prompt_with_language(
    dag: &SkillDag,
    beliefs: &[BeliefRecord],
    exchanges: &VecDeque<TurnExchange>,
    params: &TutorPromptParams<'_>,
    language: StudyLanguage,
) -> (String, String) {
    // 1. Static cacheable prefix: Socratic rules + compact, mastery-free DAG. Mastery levels and
    // focus-filtered beliefs live in the dynamic tail so this prefix is byte-identical across
    // promotions and focus switches within a topic.
    let mut static_prefix = String::from(SOCRATIC_RULES_PREFIX);
    static_prefix.push_str("\n\n");
    static_prefix.push_str(LANGUAGE_RULE);
    static_prefix.push_str("\n\n");
    static_prefix.push_str(MATH_RULE);
    static_prefix.push_str("\n\n## Active Topic DAG\n");
    for sub in dag.topic_subskills(params.topic_id) {
        let prereqs: Vec<&str> = sub.prerequisites.iter().map(|p| p.as_str()).collect();
        static_prefix.push_str(&format!(
            "- {} (target {}, prereqs: [{}])\n",
            sub.id,
            sub.target_level.as_u8(),
            prereqs.join(", ")
        ));
    }

    // 2. Dynamic tail: bounded exchange window + active TurnMode constraints + latest submission.
    let mut dynamic = String::new();
    dynamic.push_str("ROLE=tutor\n");
    dynamic.push_str(&format!("LANGUAGE={}\n", language.display_name()));
    dynamic.push_str(&format!("PHASE={}\n", enum_snake(&params.phase)));
    dynamic.push_str(&format!("MODE={}\n", enum_snake(&params.turn_mode)));
    dynamic.push_str(&format!("DIFFICULTY={}\n", enum_snake(&params.difficulty)));
    dynamic.push_str(difficulty_rule(params.difficulty));
    dynamic.push('\n');
    dynamic.push_str(&format!("FAILED_ATTEMPTS={}\n", params.failed_attempts));
    dynamic.push_str(&format!("REVEAL_THRESHOLD={}\n", params.reveal_threshold));
    dynamic.push_str(&format!("SCAFFOLDS_USED={}\n", params.scaffolds_used));
    if let Some(topic) = dag.topics.get(params.topic_id) {
        dynamic.push_str(&format!("TOPIC_TITLE={}\n", one_line(&topic.title)));
    }
    if let Some(sub_id) = params.subskill_id {
        dynamic.push_str(&format!("SUBSKILL={}\n", sub_id));
        if let Some(sub) = dag.subskills.get(sub_id) {
            dynamic.push_str(&format!("SUBSKILL_TITLE={}\n", one_line(&sub.title)));
            let notes = one_line(&sub.notes_markdown);
            if !notes.trim().is_empty() {
                dynamic.push_str(&format!("SUBSKILL_NOTES={notes}\n"));
            }
        }
    }
    dynamic.push_str(&format!("STAGE={}\n", enum_snake(&params.stage)));
    for rule in stage_rules(params) {
        dynamic.push_str(&format!("STAGE_RULE: {rule}\n"));
    }
    if !params.synthesis_targets.is_empty() {
        let joined = params
            .synthesis_targets
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join(",");
        dynamic.push_str(&format!("SYNTHESIS_TARGETS={joined}\n"));
    }
    if params.phase == TrackPhase::Diagnostic
        && let Some(next) = params.next_subskill
    {
        dynamic.push_str(&format!("NEXT_SUBSKILL={next}\n"));
        if let Some(sub) = dag.subskills.get(next) {
            dynamic.push_str(&format!("NEXT_SUBSKILL_TITLE={}\n", one_line(&sub.title)));
            let notes = one_line(&sub.notes_markdown);
            if !notes.trim().is_empty() {
                dynamic.push_str(&format!("NEXT_SUBSKILL_NOTES={notes}\n"));
            }
        }
        dynamic.push_str(
            "STAGE_RULE: Diagnostic turn: grade the learner's answer against SUBSKILL, then \
             write your next diagnostic question in `question` targeting NEXT_SUBSKILL (zero \
             hints, scaffolds, or explanations).\n",
        );
    }

    let topic_subskills = dag.topic_subskills(params.topic_id);
    if !topic_subskills.is_empty() {
        dynamic.push_str("\n## Current Mastery\n");
        for sub in topic_subskills {
            dynamic.push_str(&format!(
                "- {} (level {}/{})\n",
                sub.id,
                sub.mastery_level.as_u8(),
                sub.target_level.as_u8()
            ));
        }
    }
    if let Some(sub_id) = params.subskill_id {
        let relevant: Vec<&BeliefRecord> = beliefs
            .iter()
            .filter(|b| b.subskills.contains(sub_id))
            .collect();
        if !relevant.is_empty() {
            dynamic.push_str("\n## Neighborhood Beliefs & Misconceptions\n");
            for b in relevant {
                dynamic.push_str(&format!(
                    "- [{:?}] {} (pattern: {})\n",
                    b.status, b.proposition, b.reasoning_pattern
                ));
            }
        }
    }

    if !exchanges.is_empty() {
        dynamic.push_str("\n## Recent Exchange Window\n");
        for ex in exchanges {
            dynamic.push_str(&format!(
                "Turn {}: Q=\"{}\" | A=\"{}\" (conf={}%, verdict={:?})\n",
                ex.turn,
                ex.question,
                ex.final_answer,
                ex.confidence_pct.as_u8(),
                ex.verdict
            ));
        }
    }

    if let Some(sub) = params.latest_submission {
        let (reasoning, answer) = sub.reasoning_and_answer();
        dynamic.push_str("\nHAS_SUBMISSION=true\n");
        dynamic.push_str(&format!("REASONING={}\n", reasoning.replace('\n', " ")));
        dynamic.push_str(&format!("FINAL_ANSWER={}\n", answer.replace('\n', " ")));
        dynamic.push_str(&format!(
            "CONFIDENCE_PCT={}\n",
            sub.confidence_pct().as_u8()
        ));
        if let Some(question) = params.current_question {
            let question = one_line(question);
            if !question.trim().is_empty() {
                dynamic.push_str(&format!("CURRENT_QUESTION={question}\n"));
            }
        }
    } else {
        dynamic.push_str("\nHAS_SUBMISSION=false\n");
    }

    // The answer key goes out only while a FlawSpotter submission is being graded.
    if let (Some(key), Some(UserSubmission::FlawSpotter { .. })) =
        (params.flaw_key, params.latest_submission)
    {
        dynamic.push_str(&format!(
            "FLAW_KEY=spans {}; explanation: {}\n",
            format_spans(&key.flaw_spans),
            one_line(&key.answer_explanation)
        ));
    }

    // Deterministic sandbox runner output goes out only while grading a final sandbox submission.
    if let (Some(res), Some(UserSubmission::SandboxExercise { .. })) =
        (params.sandbox_result, params.latest_submission)
    {
        dynamic.push_str(&format!(
            "SANDBOX_RESULT=passed={}; timed_out={}; summary={}; stdout={}; stderr={}\n",
            res.passed,
            res.timed_out,
            one_line(&res.summary),
            one_line(&res.stdout),
            one_line(&res.stderr),
        ));
    }

    // The authoritative excerpt goes out only while grading an ExcerptInterrogation submission.
    if let (Some(excerpt), Some(UserSubmission::ExcerptInterrogation { .. })) =
        (params.excerpt_context, params.latest_submission)
    {
        dynamic.push_str(&format!(
            "EXCERPT_CONTEXT=source_id={}; citation={}; highlighted_anchor={}; excerpt_markdown={}; grounding_rubric={}\n",
            excerpt.source_id,
            one_line(&excerpt.citation),
            one_line(&excerpt.highlighted_anchor),
            one_line(&excerpt.excerpt_markdown),
            one_line(&excerpt.grounding_rubric),
        ));
    }

    if let Some(feedback) = params.validation_feedback {
        dynamic.push_str(&format!(
            "\nVALIDATION_RETRY_FEEDBACK: Your previous output violated a hard rule: {}. Fix it and return valid JSON.\n",
            feedback
        ));
    }

    append_closed_source_tail(&mut dynamic, params.grounding, TUTOR_GROUNDING_MAX_CHARS);

    (static_prefix, dynamic)
}

pub fn assemble_architect_prompt(
    topic_id: &TopicId,
    topic_prompt: &str,
    target_level: MasteryLevel,
    validation_feedback: Option<&str>,
) -> (String, String) {
    assemble_architect_prompt_with_sources(
        topic_id,
        topic_prompt,
        target_level,
        &[],
        validation_feedback,
    )
}

const MAX_SOURCE_EXCERPTS: usize = 16;
const MAX_SOURCE_EXCERPT_CHARS: usize = 12_000;

const ARCHITECT_ANCHOR_RULE: &str = "\
Every proposed subskill MUST include \"source_anchors\": [{ \"source_id\": \"<source_id>\", \
\"chunk_index\": <N> }] referencing ONLY the candidate chunks listed above. Copy source_id and \
chunk_index exactly from the [chunk_index=N] source_id=... headers; never invent anchors or cite \
chunks that are not listed.";

/// Appends a bounded excerpt listing plus grounding instructions to the dynamic tail. The
/// static prefix never changes with the presence or absence of sources.
pub fn assemble_architect_prompt_with_sources(
    topic_id: &TopicId,
    topic_prompt: &str,
    target_level: MasteryLevel,
    source_excerpts: &[SourceChunk],
    validation_feedback: Option<&str>,
) -> (String, String) {
    let (static_prefix, dynamic, _) = assemble_architect_prompt_with_rendered_sources(
        topic_id,
        topic_prompt,
        target_level,
        source_excerpts,
        validation_feedback,
    );
    (static_prefix, dynamic)
}

/// Builds the architect prompt and returns exactly the chunks rendered into
/// `SOURCE_EXCERPTS:`. Validation must use this subset, never the untruncated input: an
/// anchor for a chunk the model never saw cannot be called verified.
pub fn assemble_architect_prompt_with_rendered_sources(
    topic_id: &TopicId,
    topic_prompt: &str,
    target_level: MasteryLevel,
    source_excerpts: &[SourceChunk],
    validation_feedback: Option<&str>,
) -> (String, String, Vec<SourceChunk>) {
    assemble_architect_prompt_with_rendered_sources_with_language(
        topic_id,
        topic_prompt,
        target_level,
        source_excerpts,
        validation_feedback,
        StudyLanguage::English,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn assemble_architect_prompt_with_rendered_sources_with_language(
    topic_id: &TopicId,
    topic_prompt: &str,
    target_level: MasteryLevel,
    source_excerpts: &[SourceChunk],
    validation_feedback: Option<&str>,
    language: StudyLanguage,
) -> (String, String, Vec<SourceChunk>) {
    let static_prefix = "\
You are Intersect's Curriculum Architect. Decompose the requested subject into a weighted, \
acyclic prerequisite DAG of 4 to 10 concrete subskills. \
Return ONLY raw JSON with no surrounding commentary, matching this exact schema:
{
  \"topic_id\": \"lowercase-slug\",
  \"title\": \"Topic Title\",
  \"overview_markdown\": \"Short overview\",
  \"subskills\": [
    {
      \"id\": \"lowercase-slug\",
      \"title\": \"Subskill Title\",
      \"prerequisites\": [\"earlier-slug\"],
      \"prerequisite_weights\": {\"earlier-slug\": 0.7},
      \"initial_notes\": \"One-line scope note\"
    }
  ]
}
The topic_id field must equal the given TOPIC_ID exactly. \
Every id must be unique lowercase ascii [a-z0-9-] with no consecutive hyphens. \
Every prerequisite must reference an id in the same list with no cycles, and weights must be in 0.0..=1.0."
        .to_owned();
    let static_prefix = format!("{static_prefix}\n\n{LANGUAGE_RULE}");
    let mut dynamic = format!(
        "ROLE=architect\nLANGUAGE={}\nTOPIC_ID={}\nTOPIC_TITLE={}\nTARGET_LEVEL={}\n",
        language.display_name(),
        topic_id,
        topic_prompt,
        target_level.as_u8()
    );
    let mut rendered = Vec::new();

    if !source_excerpts.is_empty() {
        dynamic.push_str("\nSOURCE_EXCERPTS:\n");
        let selected_count = source_excerpts.len().min(MAX_SOURCE_EXCERPTS);
        let per_chunk = MAX_SOURCE_EXCERPT_CHARS / selected_count.max(1);
        let mut used = 0usize;
        for chunk in source_excerpts.iter().take(selected_count) {
            let header = format!(
                "[chunk_index={}] source_id={} citation={}\n",
                chunk.chunk_index, chunk.source_id, chunk.citation
            );
            let header_len = header.chars().count();
            let remaining = MAX_SOURCE_EXCERPT_CHARS.saturating_sub(used);
            let budget = per_chunk.min(remaining);
            if budget <= header_len + 2 {
                continue;
            }
            let content: String = chunk
                .content
                .trim()
                .chars()
                .take(budget - header_len - 2)
                .collect();
            if content.is_empty() {
                continue;
            }
            used += header_len + content.chars().count() + 2;
            dynamic.push_str(&header);
            dynamic.push_str(&content);
            dynamic.push_str("\n\n");
            rendered.push(chunk.clone());
        }
        dynamic.push_str(CLOSED_SOURCE_RULE);
        dynamic.push('\n');
        dynamic.push_str(ARCHITECT_ANCHOR_RULE);
        dynamic.push('\n');
        dynamic.push_str(
            "Ground the 4-10 subskills directly in these excerpts. Reference real sections or \
             files from the excerpts in each initial_notes.\n",
        );
    }

    if let Some(feedback) = validation_feedback {
        dynamic.push_str(&format!(
            "\nVALIDATION_RETRY_FEEDBACK: Previous curriculum output was rejected: {}. Fix it and return valid JSON.\n",
            feedback
        ));
    }
    (static_prefix, dynamic, rendered)
}

const EXCERPT_AUTHOR_PREFIX: &str = "\
You are Intersect's Exercise & Artifact Author, writing an Excerpt Interrogation: a single \
Socratic question grounded in one verbatim passage from a real source. Hard rules:
1. Choose exactly one candidate by source_id and chunk_index, copying both verbatim from its \
header; never invent a chunk or a source.
2. highlighted_anchor MUST be copied verbatim from that candidate's excerpt text: one short \
phrase or sentence, at least 4 words, with no edits, ellipses, or paraphrase.
3. question MUST ask exactly one focused question (at most one `?`) that forces the learner to \
explain or apply the highlighted passage. Never reveal the answer.
4. grounding_rubric is a concise hidden rubric listing the specific ideas a correct answer must \
contain. It is never shown to the learner.
5. Match DIFFICULTY: easier = concrete recall; standard = explain the mechanism; harder = apply \
it to a new edge case.
Return ONLY raw JSON with no surrounding commentary, matching this exact schema:
{
  \"source_id\": \"source-id-from-the-candidate-header\",
  \"chunk_index\": 0,
  \"highlighted_anchor\": \"verbatim phrase from the selected chunk\",
  \"question\": \"single focused question?\",
  \"grounding_rubric\": \"concise hidden rubric\"
}";

/// Builds the (static prefix, dynamic prompt) pair for excerpt interrogation authoring.
pub fn assemble_excerpt_author_prompt_with_feedback(
    topic_id: &TopicId,
    subskill: &SubskillId,
    difficulty: DifficultyBias,
    candidates: &[SourceChunk],
    validation_feedback: Option<&str>,
) -> (String, String) {
    assemble_excerpt_author_prompt_with_feedback_and_language(
        topic_id,
        subskill,
        difficulty,
        candidates,
        validation_feedback,
        StudyLanguage::English,
    )
}

pub fn assemble_excerpt_author_prompt_with_feedback_and_language(
    topic_id: &TopicId,
    subskill: &SubskillId,
    difficulty: DifficultyBias,
    candidates: &[SourceChunk],
    validation_feedback: Option<&str>,
    language: StudyLanguage,
) -> (String, String) {
    let mut dynamic = format!(
        "ROLE=excerpt_author\nLANGUAGE={}\nTOPIC_ID={topic_id}\nSUBSKILL={subskill}\nDIFFICULTY={}\nCANDIDATE_CHUNKS:\n",
        language.display_name(),
        enum_snake(&difficulty)
    );
    for chunk in candidates {
        dynamic.push_str(&format!(
            "[chunk_index={}] source_id={} citation={}\n{}\n\n",
            chunk.chunk_index,
            chunk.source_id,
            chunk.citation,
            crate::roles::format_chunk_excerpt_markdown(chunk)
        ));
    }
    dynamic.push_str("END_CANDIDATE_CHUNKS\n");
    if let Some(feedback) = validation_feedback {
        dynamic.push_str(&format!("VALIDATION_FEEDBACK={}\n", one_line(feedback)));
    }
    let static_prefix = format!("{EXCERPT_AUTHOR_PREFIX}\n\n{LANGUAGE_RULE}\n\n{MATH_RULE}");
    (static_prefix, dynamic)
}

pub fn assemble_final_exam_prompt(
    topic_id: &TopicId,
    subskills: &[SubskillId],
) -> (String, String) {
    assemble_final_exam_prompt_with_grounding(topic_id, subskills, GroundingPolicy::Unsourced)
}

pub fn assemble_final_exam_prompt_with_grounding(
    topic_id: &TopicId,
    subskills: &[SubskillId],
    grounding: GroundingPolicy<'_>,
) -> (String, String) {
    assemble_final_exam_prompt_with_grounding_and_language(
        topic_id,
        subskills,
        grounding,
        StudyLanguage::English,
    )
}

pub fn assemble_final_exam_prompt_with_grounding_and_language(
    topic_id: &TopicId,
    subskills: &[SubskillId],
    grounding: GroundingPolicy<'_>,
    language: StudyLanguage,
) -> (String, String) {
    let static_prefix = "\
You are Intersect's Curriculum Architect authoring an integrative Final Assessment. \
Include at least one unseen transfer/recall item per subskill plus at least one \
multi-subskill integrative item (integrative: true). \
Return ONLY raw JSON matching this exact schema:
{
  \"items\": [
    {
      \"target_subskills\": [\"subskill-slug\"],
      \"prompt\": \"Single focused unseen question?\",
      \"integrative\": false
    }
  ]
}"
    .to_owned();
    let static_prefix = format!("{static_prefix}\n\n{LANGUAGE_RULE}\n\n{MATH_RULE}");
    let joined = subskills
        .iter()
        .map(|s| s.as_str())
        .collect::<Vec<_>>()
        .join(",");
    let mut dynamic = format!(
        "ROLE=final_exam\nLANGUAGE={}\nTOPIC_ID={}\nSUBSKILLS={}\n",
        language.display_name(),
        topic_id,
        joined
    );
    append_closed_source_tail(&mut dynamic, grounding, FINAL_EXAM_GROUNDING_MAX_CHARS);
    (static_prefix, dynamic)
}

fn enum_snake<T: serde::Serialize>(val: &T) -> String {
    serde_json::to_string(val)
        .unwrap_or_default()
        .trim_matches('"')
        .to_owned()
}

const EXTRACTOR_PREFIX: &str = "\
You are Intersect's Memory & Belief Extractor. After a learner answers, infer the beliefs they \
actually hold about the subskill. Hard rules:
1. Output concrete, self-contained propositions the learner actually holds (e.g. \"A borrowed value \
can outlive its owner\"), never vague summaries like \"the learner is confused\".
2. Mark a belief status as \"active_misconception\" when the proposition is wrong, and \
\"verified_mental_model\" when the answer demonstrates a correct, well-reasoned model.
3. Always include a belief for each VERDICT_MISCONCEPTION line, as an active_misconception.
4. reasoning_pattern is one short sentence describing how the learner reasoned to the proposition.
5. In `resolves`, list ONLY ids copied verbatim from EXISTING_BELIEF lines whose misconception this \
answer shows is now resolved. Never invent ids. Use [] when none apply.
6. Output at most 3 beliefs. Do not assign ids; the system assigns them.
Return ONLY raw JSON with no surrounding commentary, matching this exact schema:
{
  \"beliefs\": [
    {
      \"proposition\": \"concrete claim the learner holds\",
      \"reasoning_pattern\": \"one short sentence\",
      \"status\": \"active_misconception\" | \"verified_mental_model\"
    }
  ],
  \"resolves\": [\"existing-belief-id\"]
}";

/// Builds the (static prefix, dynamic prompt) pair for the Memory & Belief Extractor.
pub fn assemble_extractor_prompt(
    subskill_id: &SubskillId,
    question: &str,
    scratchpad: &str,
    final_answer: &str,
    verdict_misconceptions: &[String],
    existing_beliefs: &[BeliefRecord],
) -> (String, String) {
    assemble_extractor_prompt_with_language(
        subskill_id,
        question,
        scratchpad,
        final_answer,
        verdict_misconceptions,
        existing_beliefs,
        StudyLanguage::English,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn assemble_extractor_prompt_with_language(
    subskill_id: &SubskillId,
    question: &str,
    scratchpad: &str,
    final_answer: &str,
    verdict_misconceptions: &[String],
    existing_beliefs: &[BeliefRecord],
    language: StudyLanguage,
) -> (String, String) {
    let mut dynamic = format!("ROLE=extractor\nLANGUAGE={}\n", language.display_name());
    dynamic.push_str(&format!("SUBSKILL={subskill_id}\n"));
    dynamic.push_str(&format!("QUESTION={}\n", one_line(question)));
    dynamic.push_str(&format!("SCRATCHPAD={}\n", one_line(scratchpad)));
    dynamic.push_str(&format!("FINAL_ANSWER={}\n", one_line(final_answer)));
    for m in verdict_misconceptions {
        dynamic.push_str(&format!("VERDICT_MISCONCEPTION={}\n", one_line(m)));
    }
    for b in existing_beliefs {
        dynamic.push_str(&format!(
            "EXISTING_BELIEF={} [{}] {}\n",
            b.id,
            enum_snake(&b.status),
            one_line(&b.proposition)
        ));
    }
    let static_prefix = format!("{EXTRACTOR_PREFIX}\n\n{LANGUAGE_RULE}");
    (static_prefix, dynamic)
}

/// Format of `FlawSpotterArtifact::numbered_artifact`: one line per source line, each written
/// `"{n}: code"` with `n` counting from 1 (a blank source line is `"{n}:"`), joined by `\n`.
const AUTHOR_PREFIX: &str = "\
You are Intersect's Exercise & Artifact Author, writing a FlawSpotter exercise: a short artifact \
(code or a worked argument) containing a deliberate, subtle flaw the learner must locate. Hard rules:
1. The artifact must be 5 to 25 lines and realistic, with 1 to 2 genuine flaws tied to the SUBSKILL.
2. numbered_artifact has exactly one line per source line, formatted `N: code` with N counting \
from 1 with no gaps (a blank source line is `N:`), joined by newline characters.
3. flaw_spans lists every flawed region as inclusive 1-based line ranges within the artifact.
4. prompt_question must NEVER hint at where the flaw is or what kind of flaw it is: no line \
numbers, no names of the faulty construct, no phrases like \"look closely at\". Use a neutral \
question such as \"What is wrong with this code, and where?\".
5. answer_explanation names the flaw, its line(s), and why it is wrong. It is shown only after the attempt.
6. Match DIFFICULTY: easier = obvious flaw; standard = subtle flaw; harder = flaw needing careful tracing.
Return ONLY raw JSON with no surrounding commentary, matching this exact schema:
{
  \"numbered_artifact\": \"1: first line\\n2: second line\",
  \"language_or_domain\": \"rust\",
  \"prompt_question\": \"neutral question without hints\",
  \"flaw_spans\": [{\"start_line\": 3, \"end_line\": 3}],
  \"answer_explanation\": \"what is wrong and why\"
}";

/// Builds the (static prefix, dynamic prompt) pair for the Exercise & Artifact Author.
pub fn assemble_author_prompt(
    dag: &SkillDag,
    subskill_id: &SubskillId,
    difficulty: DifficultyBias,
) -> (String, String) {
    assemble_author_prompt_with_feedback(dag, subskill_id, difficulty, None)
}

pub fn assemble_author_prompt_with_feedback(
    dag: &SkillDag,
    subskill_id: &SubskillId,
    difficulty: DifficultyBias,
    validation_feedback: Option<&str>,
) -> (String, String) {
    assemble_author_prompt_with_grounding_and_feedback(
        dag,
        subskill_id,
        difficulty,
        GroundingPolicy::Unsourced,
        validation_feedback,
    )
}

pub fn assemble_author_prompt_with_grounding(
    dag: &SkillDag,
    subskill_id: &SubskillId,
    difficulty: DifficultyBias,
    grounding: GroundingPolicy<'_>,
) -> (String, String) {
    assemble_author_prompt_with_grounding_and_feedback(
        dag,
        subskill_id,
        difficulty,
        grounding,
        None,
    )
}

pub fn assemble_author_prompt_with_grounding_and_feedback(
    dag: &SkillDag,
    subskill_id: &SubskillId,
    difficulty: DifficultyBias,
    grounding: GroundingPolicy<'_>,
    validation_feedback: Option<&str>,
) -> (String, String) {
    assemble_author_prompt_with_grounding_and_feedback_and_language(
        dag,
        subskill_id,
        difficulty,
        grounding,
        validation_feedback,
        StudyLanguage::English,
    )
}

pub fn assemble_author_prompt_with_grounding_and_feedback_and_language(
    dag: &SkillDag,
    subskill_id: &SubskillId,
    difficulty: DifficultyBias,
    grounding: GroundingPolicy<'_>,
    validation_feedback: Option<&str>,
    language: StudyLanguage,
) -> (String, String) {
    let mut dynamic = format!(
        "ROLE=author\nLANGUAGE={}\nSUBSKILL={subskill_id}\n",
        language.display_name()
    );
    if let Some(sub) = dag.subskills.get(subskill_id) {
        dynamic.push_str(&format!("SUBSKILL_TITLE={}\n", one_line(&sub.title)));
        let prereqs: Vec<&str> = sub.prerequisites.iter().map(|p| p.as_str()).collect();
        dynamic.push_str(&format!("PREREQUISITES={}\n", prereqs.join(",")));
    }
    dynamic.push_str(&format!("DIFFICULTY={}\n", enum_snake(&difficulty)));
    if let Some(feedback) = validation_feedback {
        dynamic.push_str(&format!("VALIDATION_FEEDBACK={}\n", one_line(feedback)));
    }
    append_closed_source_tail(&mut dynamic, grounding, TUTOR_GROUNDING_MAX_CHARS);
    let static_prefix = format!("{AUTHOR_PREFIX}\n\n{LANGUAGE_RULE}\n\n{MATH_RULE}");
    (static_prefix, dynamic)
}

const SANDBOX_AUTHOR_PREFIX: &str = "\
You are Intersect's Exercise & Artifact Author, writing a hands-on SandboxExercise for deterministic \
execution. Choose one language from `rust`, `python`, `sql`, or `math` that fits the SUBSKILL. Hard rules:
1. starter_artifact compiles/parses cleanly as a starting stub that fails the tests until completed.
2. exercise_prompt states the exact goal without giving away the solution.
3. test_specs lists 1 to 3 concise learner-visible test descriptions (`name`, `description`).
4. test_code holds the hidden verification payload:
   - For `sql`: JSON `{\"setup\":\"...\",\"expected\":[[...]],\"order_sensitive\":true}`.
   - For `math`: JSON `{\"expected\":\"...\",\"variables\":[\"x\"],\"tolerance\":1e-6}`.
   - For `python`: pytest/unittest assertions importing from `solution`.
   - For `rust`: `#[cfg(test)] mod tests { use super::*; ... }` compiled with `rustc --test`.
5. reference_solution is a complete solution that passes `test_code`.
Return ONLY raw JSON with no surrounding commentary, matching this exact schema:
{
  \"language\": \"sql\" | \"python\" | \"rust\" | \"math\",
  \"starter_artifact\": \"starter code\",
  \"exercise_prompt\": \"exercise instructions\",
  \"test_specs\": [{\"name\": \"check_name\", \"description\": \"what it verifies\"}],
  \"test_code\": \"hidden verification spec\",
  \"reference_solution\": \"working solution\"
}";

pub fn assemble_sandbox_author_prompt_with_feedback(
    dag: &SkillDag,
    subskill_id: &SubskillId,
    difficulty: DifficultyBias,
    validation_feedback: Option<&str>,
) -> (String, String) {
    assemble_sandbox_author_prompt_with_grounding_and_feedback(
        dag,
        subskill_id,
        difficulty,
        GroundingPolicy::Unsourced,
        validation_feedback,
    )
}

pub fn assemble_sandbox_author_prompt_with_grounding(
    dag: &SkillDag,
    subskill_id: &SubskillId,
    difficulty: DifficultyBias,
    grounding: GroundingPolicy<'_>,
) -> (String, String) {
    assemble_sandbox_author_prompt_with_grounding_and_feedback(
        dag,
        subskill_id,
        difficulty,
        grounding,
        None,
    )
}

pub fn assemble_sandbox_author_prompt_with_grounding_and_feedback(
    dag: &SkillDag,
    subskill_id: &SubskillId,
    difficulty: DifficultyBias,
    grounding: GroundingPolicy<'_>,
    validation_feedback: Option<&str>,
) -> (String, String) {
    assemble_sandbox_author_prompt_with_grounding_and_feedback_and_language(
        dag,
        subskill_id,
        difficulty,
        grounding,
        validation_feedback,
        StudyLanguage::English,
    )
}

pub fn assemble_sandbox_author_prompt_with_grounding_and_feedback_and_language(
    dag: &SkillDag,
    subskill_id: &SubskillId,
    difficulty: DifficultyBias,
    grounding: GroundingPolicy<'_>,
    validation_feedback: Option<&str>,
    language: StudyLanguage,
) -> (String, String) {
    let mut dynamic = format!(
        "ROLE=sandbox_author\nLANGUAGE={}\nSUBSKILL={subskill_id}\n",
        language.display_name()
    );
    if let Some(sub) = dag.subskills.get(subskill_id) {
        dynamic.push_str(&format!("SUBSKILL_TITLE={}\n", one_line(&sub.title)));
        let prereqs: Vec<&str> = sub.prerequisites.iter().map(|p| p.as_str()).collect();
        dynamic.push_str(&format!("PREREQUISITES={}\n", prereqs.join(",")));
    }
    dynamic.push_str(&format!("DIFFICULTY={}\n", enum_snake(&difficulty)));
    if let Some(feedback) = validation_feedback {
        dynamic.push_str(&format!("VALIDATION_FEEDBACK={}\n", one_line(feedback)));
    }
    append_closed_source_tail(&mut dynamic, grounding, TUTOR_GROUNDING_MAX_CHARS);
    let static_prefix = format!("{SANDBOX_AUTHOR_PREFIX}\n\n{LANGUAGE_RULE}\n\n{MATH_RULE}");
    (static_prefix, dynamic)
}

fn one_line(s: &str) -> String {
    s.replace(['\n', '\r'], " ")
}
