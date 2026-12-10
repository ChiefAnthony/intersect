use std::collections::VecDeque;

use intersect_domain::{
    BeliefRecord, CodeSpan, DifficultyBias, FlawSpotterArtifact, MasteryLevel, SandboxRunResult,
    SessionStage, SkillDag, SubskillId, TopicId, TrackPhase, TurnExchange, TurnMode,
    UserSubmission,
};

const SOCRATIC_RULES_PREFIX: &str = "\
You are Intersect's Live Socratic Tutor. Follow these hard rules:
1. Ask strictly one focused question per turn (at most one `?` mark). Never ask multi-part lists.
2. Never flatter or wave through vague answers.
3. Never assign mastery_level directly; emit only structured AssessmentVerdict JSON.
4. During Diagnostic or FinalAssessment, emit zero hints, zero scaffolds, and zero explanations (set scaffold_markdown and explanation_markdown to null).
5. Do not populate explanation_markdown unless MODE=just_tell_me or FAILED_ATTEMPTS >= REVEAL_THRESHOLD.
6. Populate scaffold_markdown only when MODE=micro_scaffold and SCAFFOLDS_USED=0.
7. Return ONLY raw JSON with no markdown prose outside the JSON object, matching this exact schema:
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
8. Obey every STAGE_RULE line in the dynamic tail. When FLAW_KEY is present, it is the answer key \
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
        _ => {}
    }
    rules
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

pub fn assemble_tutor_prompt(
    dag: &SkillDag,
    beliefs: &[BeliefRecord],
    exchanges: &VecDeque<TurnExchange>,
    params: &TutorPromptParams<'_>,
) -> (String, String) {
    // 1. Static cacheable prefix: Socratic rules + compact DAG + neighborhood misconceptions.
    let mut static_prefix = String::from(SOCRATIC_RULES_PREFIX);
    static_prefix.push_str("\n\n## Active Topic DAG\n");
    for sub in dag.topic_subskills(params.topic_id) {
        let prereqs: Vec<&str> = sub.prerequisites.iter().map(|p| p.as_str()).collect();
        static_prefix.push_str(&format!(
            "- {} (level {}/{}, prereqs: [{}])\n",
            sub.id,
            sub.mastery_level.as_u8(),
            sub.target_level.as_u8(),
            prereqs.join(", ")
        ));
    }

    if let Some(sub_id) = params.subskill_id {
        let relevant: Vec<&BeliefRecord> = beliefs
            .iter()
            .filter(|b| b.subskills.contains(sub_id))
            .collect();
        if !relevant.is_empty() {
            static_prefix.push_str("\n## Neighborhood Beliefs & Misconceptions\n");
            for b in relevant {
                static_prefix.push_str(&format!(
                    "- [{:?}] {} (pattern: {})\n",
                    b.status, b.proposition, b.reasoning_pattern
                ));
            }
        }
    }

    // 2. Dynamic tail: bounded exchange window + active TurnMode constraints + latest submission.
    let mut dynamic = String::new();
    dynamic.push_str("ROLE=tutor\n");
    dynamic.push_str(&format!("PHASE={}\n", enum_snake(&params.phase)));
    dynamic.push_str(&format!("MODE={}\n", enum_snake(&params.turn_mode)));
    dynamic.push_str(&format!("DIFFICULTY={}\n", enum_snake(&params.difficulty)));
    dynamic.push_str(&format!("FAILED_ATTEMPTS={}\n", params.failed_attempts));
    dynamic.push_str(&format!("REVEAL_THRESHOLD={}\n", params.reveal_threshold));
    dynamic.push_str(&format!("SCAFFOLDS_USED={}\n", params.scaffolds_used));
    if let Some(sub_id) = params.subskill_id {
        dynamic.push_str(&format!("SUBSKILL={}\n", sub_id));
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

    if let Some(feedback) = params.validation_feedback {
        dynamic.push_str(&format!(
            "\nVALIDATION_RETRY_FEEDBACK: Your previous output violated a hard rule: {}. Fix it and return valid JSON.\n",
            feedback
        ));
    }

    (static_prefix, dynamic)
}

pub fn assemble_architect_prompt(
    topic_id: &TopicId,
    topic_prompt: &str,
    target_level: MasteryLevel,
    validation_feedback: Option<&str>,
) -> (String, String) {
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
    let mut dynamic = format!(
        "ROLE=architect\nTOPIC_ID={}\nTOPIC_TITLE={}\nTARGET_LEVEL={}\n",
        topic_id,
        topic_prompt,
        target_level.as_u8()
    );
    if let Some(feedback) = validation_feedback {
        dynamic.push_str(&format!(
            "\nVALIDATION_RETRY_FEEDBACK: Previous curriculum output was rejected: {}. Fix it and return valid JSON.\n",
            feedback
        ));
    }
    (static_prefix, dynamic)
}

pub fn assemble_final_exam_prompt(
    topic_id: &TopicId,
    subskills: &[SubskillId],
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
    let joined = subskills
        .iter()
        .map(|s| s.as_str())
        .collect::<Vec<_>>()
        .join(",");
    let dynamic = format!(
        "ROLE=final_exam\nTOPIC_ID={}\nSUBSKILLS={}\n",
        topic_id, joined
    );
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
    let mut dynamic = String::from("ROLE=extractor\n");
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
    (EXTRACTOR_PREFIX.to_owned(), dynamic)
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
    let mut dynamic = format!("ROLE=author\nSUBSKILL={subskill_id}\n");
    if let Some(sub) = dag.subskills.get(subskill_id) {
        dynamic.push_str(&format!("SUBSKILL_TITLE={}\n", one_line(&sub.title)));
        let prereqs: Vec<&str> = sub.prerequisites.iter().map(|p| p.as_str()).collect();
        dynamic.push_str(&format!("PREREQUISITES={}\n", prereqs.join(",")));
    }
    dynamic.push_str(&format!("DIFFICULTY={}\n", enum_snake(&difficulty)));
    if let Some(feedback) = validation_feedback {
        dynamic.push_str(&format!("VALIDATION_FEEDBACK={}\n", one_line(feedback)));
    }
    (AUTHOR_PREFIX.to_owned(), dynamic)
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
    let mut dynamic = format!("ROLE=sandbox_author\nSUBSKILL={subskill_id}\n");
    if let Some(sub) = dag.subskills.get(subskill_id) {
        dynamic.push_str(&format!("SUBSKILL_TITLE={}\n", one_line(&sub.title)));
        let prereqs: Vec<&str> = sub.prerequisites.iter().map(|p| p.as_str()).collect();
        dynamic.push_str(&format!("PREREQUISITES={}\n", prereqs.join(",")));
    }
    dynamic.push_str(&format!("DIFFICULTY={}\n", enum_snake(&difficulty)));
    if let Some(feedback) = validation_feedback {
        dynamic.push_str(&format!("VALIDATION_FEEDBACK={}\n", one_line(feedback)));
    }
    (SANDBOX_AUTHOR_PREFIX.to_owned(), dynamic)
}

fn one_line(s: &str) -> String {
    s.replace(['\n', '\r'], " ")
}
