use std::collections::VecDeque;

use intersect_domain::{
    BeliefRecord, DifficultyBias, MasteryLevel, SkillDag, SubskillId, TopicId, TrackPhase,
    TurnExchange, TurnMode, UserSubmission,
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
Set verdict to null when HAS_SUBMISSION=false.";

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
        dynamic.push_str(&format!("CONFIDENCE_PCT={}\n", sub.confidence_pct().as_u8()));
    } else {
        dynamic.push_str("\nHAS_SUBMISSION=false\n");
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
    let dynamic = format!("ROLE=final_exam\nTOPIC_ID={}\nSUBSKILLS={}\n", topic_id, joined);
    (static_prefix, dynamic)
}

fn enum_snake<T: serde::Serialize>(val: &T) -> String {
    serde_json::to_string(val)
        .unwrap_or_default()
        .trim_matches('"')
        .to_owned()
}
