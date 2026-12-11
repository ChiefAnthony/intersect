use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};

use crate::ids::{DomainError, EventSeq, SessionId, SourceId, SubskillId, TopicId, TurnNumber};
use crate::language::StudyLanguage;
use crate::source::{SourceChunkRef, SourceScope};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize)]
#[serde(transparent)]
pub struct MasteryLevel(u8);

impl MasteryLevel {
    pub const UNSEEN: Self = Self(0);
    pub const NOVICE: Self = Self(1);
    pub const GUIDED: Self = Self(2);
    pub const DEVELOPING: Self = Self(3);
    pub const INDEPENDENT: Self = Self(4);
    pub const CAN_TEACH: Self = Self(5);

    pub fn new(level: u8) -> Result<Self, DomainError> {
        if level > 5 {
            return Err(DomainError::InvalidMasteryLevel(level));
        }
        Ok(Self(level))
    }

    pub const fn as_u8(self) -> u8 {
        self.0
    }

    pub const fn label(self) -> &'static str {
        match self.0 {
            0 => "Unseen",
            1 => "Novice",
            2 => "Guided",
            3 => "Developing",
            4 => "Independent",
            5 => "CanTeach",
            _ => "Unknown",
        }
    }

    pub const fn promote(self) -> Self {
        if self.0 < 5 { Self(self.0 + 1) } else { self }
    }

    pub const fn demote(self) -> Self {
        Self(self.0.saturating_sub(1))
    }
}

impl<'de> Deserialize<'de> for MasteryLevel {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = u8::deserialize(deserializer)?;
        Self::new(raw).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct ConfidencePct(u8);

impl ConfidencePct {
    pub fn new(value: u8) -> Result<Self, DomainError> {
        if value > 100 {
            return Err(DomainError::InvalidConfidencePct(value));
        }
        Ok(Self(value))
    }

    pub const fn as_u8(self) -> u8 {
        self.0
    }
}

impl<'de> Deserialize<'de> for ConfidencePct {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = u8::deserialize(deserializer)?;
        Self::new(raw).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(transparent)]
pub struct PrerequisiteWeight(f32);

impl PrerequisiteWeight {
    pub fn new(value: f32) -> Result<Self, DomainError> {
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return Err(DomainError::InvalidWeight(value.to_string()));
        }
        Ok(Self(value))
    }

    pub const fn as_f32(self) -> f32 {
        self.0
    }
}

impl<'de> Deserialize<'de> for PrerequisiteWeight {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = f32::deserialize(deserializer)?;
        Self::new(raw).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FsrsState {
    pub stability: f64,
    pub difficulty: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reviewed: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<DateTime<Utc>>,
}

impl Default for FsrsState {
    fn default() -> Self {
        Self {
            stability: 0.0,
            difficulty: 5.0,
            last_reviewed: None,
            due: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FsrsRating {
    Again = 1,
    Hard = 2,
    Good = 3,
    Easy = 4,
}

/// FSRS-5 default weights (open-spaced-repetition, 19 parameters).
pub const FSRS5_DEFAULT_WEIGHTS: [f64; 19] = [
    0.40255, 1.18385, 3.173, 15.69105, 7.1949, 0.5345, 1.4604, 0.0046, 1.54575, 0.1192, 1.01925,
    1.9395, 0.11, 0.29605, 2.2698, 0.2315, 2.9898, 0.51655, 0.6621,
];

/// Scheduler knobs pinned per session in `SessionStarted`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SchedulerConfig {
    pub desired_retention: f64,
    pub fsrs_weights: [f64; 19],
    /// Path credit cutoff for FIRe propagation.
    pub fire_min_credit: f64,
    pub fire_max_depth: u8,
    pub frontier_turn_budget: u8,
    pub cold_recall_max: u8,
    /// 1..=2.
    pub synthesis_items: u8,
    /// Adaptive surprise-review interval in turns, inclusive bounds.
    pub surprise_interval_min: u8,
    pub surprise_interval_max: u8,
}

impl SchedulerConfig {
    /// Lets logs omit an all-default config, so M1-era `SessionStarted` lines round-trip byte for byte.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            desired_retention: 0.9,
            fsrs_weights: FSRS5_DEFAULT_WEIGHTS,
            fire_min_credit: 0.1,
            fire_max_depth: 4,
            frontier_turn_budget: 12,
            cold_recall_max: 3,
            synthesis_items: 2,
            surprise_interval_min: 3,
            surprise_interval_max: 8,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewCredit {
    Explicit {
        rating: FsrsRating,
    },
    /// FIRe implicit credit propagated from a reviewed descendant.
    Implicit {
        source: SubskillId,
        fraction: f64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckKind {
    Prediction,
    CausalExplanation,
    FlawDetection,
    TransferApplication,
    SandboxVerified,
    EdgeCase,
    TeachBack,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceRecord {
    pub level: MasteryLevel,
    pub turn: TurnNumber,
    pub kind: CheckKind,
    pub unprompted: bool,
    pub confidence_pct: ConfidencePct,
    pub recorded_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Subskill {
    pub id: SubskillId,
    pub title: String,
    pub topics: Vec<TopicId>,
    pub mastery_level: MasteryLevel,
    pub target_level: MasteryLevel,
    #[serde(default)]
    pub prerequisites: Vec<SubskillId>,
    #[serde(default)]
    pub prerequisite_weights: BTreeMap<SubskillId, PrerequisiteWeight>,
    #[serde(default)]
    pub fsrs: FsrsState,
    #[serde(default)]
    pub evidence_at_current_level: Vec<EvidenceRecord>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub last_applied_events: BTreeMap<SessionId, EventSeq>,
    #[serde(default)]
    pub notes_markdown: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_anchors: Vec<SourceChunkRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Topic {
    pub id: TopicId,
    pub title: String,
    pub target_level: MasteryLevel,
    pub subskills: Vec<SubskillId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_topic: Option<TopicId>,
    #[serde(default)]
    pub overview_markdown: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<SourceId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_scopes: Vec<SourceScope>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub placement_completed: bool,
    /// Language the tutoring loop writes prose in. Omitted while English so old topics and
    /// fixtures serialize byte-identically.
    #[serde(default, skip_serializing_if = "StudyLanguage::is_english")]
    pub study_language: StudyLanguage,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SkillDag {
    pub topics: BTreeMap<TopicId, Topic>,
    pub subskills: BTreeMap<SubskillId, Subskill>,
}

impl SkillDag {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn validate_acyclic_union(
        &self,
        proposed_edges: &BTreeMap<SubskillId, Vec<SubskillId>>,
    ) -> Result<(), DomainError> {
        let mut merged: BTreeMap<SubskillId, Vec<SubskillId>> = self
            .subskills
            .iter()
            .map(|(id, s)| (id.clone(), s.prerequisites.clone()))
            .collect();
        for (node, prereqs) in proposed_edges {
            let entry = merged.entry(node.clone()).or_default();
            for p in prereqs {
                if !entry.contains(p) {
                    entry.push(p.clone());
                }
            }
        }
        Self::validate_edges(&merged)
    }

    fn validate_edges(edges: &BTreeMap<SubskillId, Vec<SubskillId>>) -> Result<(), DomainError> {
        for (node, prereqs) in edges {
            for prereq in prereqs {
                if prereq == node {
                    return Err(DomainError::SelfLoop(node.to_string()));
                }
                if !edges.contains_key(prereq) {
                    return Err(DomainError::MissingPrerequisite {
                        subskill: node.to_string(),
                        prerequisite: prereq.to_string(),
                    });
                }
            }
        }

        // Three-color DFS cycle detection (0 = unvisited, 1 = visiting, 2 = visited).
        let mut color: BTreeMap<&SubskillId, u8> = BTreeMap::new();
        for node in edges.keys() {
            if color.get(node).copied().unwrap_or(0) == 0 {
                Self::dfs_cycle(node, edges, &mut color)?;
            }
        }
        Ok(())
    }

    fn dfs_cycle<'a>(
        node: &'a SubskillId,
        edges: &'a BTreeMap<SubskillId, Vec<SubskillId>>,
        color: &mut BTreeMap<&'a SubskillId, u8>,
    ) -> Result<(), DomainError> {
        color.insert(node, 1);
        if let Some(prereqs) = edges.get(node) {
            for prereq in prereqs {
                match color.get(prereq).copied().unwrap_or(0) {
                    1 => return Err(DomainError::CycleDetected(prereq.to_string())),
                    0 => Self::dfs_cycle(prereq, edges, color)?,
                    _ => {}
                }
            }
        }
        color.insert(node, 2);
        Ok(())
    }

    /// Clones only the slice of the DAG reachable from `topic_id` (the topic, its subskills,
    /// any `extra_subskills`, and their transitive prerequisites) so per-turn reducers avoid
    /// cloning unrelated topics and subskills.
    pub fn scoped_clone<'a>(
        &self,
        topic_id: &TopicId,
        extra_subskills: impl IntoIterator<Item = &'a SubskillId>,
    ) -> Self {
        let mut out = Self::new();
        let mut queue: Vec<SubskillId> = Vec::new();
        if let Some(topic) = self.topics.get(topic_id) {
            out.topics.insert(topic.id.clone(), topic.clone());
            queue.extend(topic.subskills.iter().cloned());
        }
        for sub in self.subskills.values() {
            if sub.topics.contains(topic_id) {
                queue.push(sub.id.clone());
            }
        }
        queue.extend(extra_subskills.into_iter().cloned());
        while let Some(id) = queue.pop() {
            if out.subskills.contains_key(&id) {
                continue;
            }
            if let Some(sub) = self.subskills.get(&id) {
                for prereq in &sub.prerequisites {
                    if !out.subskills.contains_key(prereq) {
                        queue.push(prereq.clone());
                    }
                }
                out.subskills.insert(id, sub.clone());
            }
        }
        out
    }

    pub fn topic_subskills(&self, topic_id: &TopicId) -> Vec<&Subskill> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        if let Some(topic) = self.topics.get(topic_id) {
            for id in &topic.subskills {
                if seen.insert(id)
                    && let Some(sub) = self.subskills.get(id)
                {
                    out.push(sub);
                }
            }
        }
        for sub in self.subskills.values() {
            if sub.topics.contains(topic_id) && seen.insert(&sub.id) {
                out.push(sub);
            }
        }
        out
    }

    pub fn knowledge_frontier(&self, topic_id: &TopicId) -> Vec<SubskillId> {
        let topic_nodes = self.topic_subskills(topic_id);
        let mut frontier = Vec::new();

        for sub in topic_nodes {
            if sub.mastery_level >= sub.target_level {
                continue;
            }
            let prereqs_mastered = sub.prerequisites.iter().all(|prereq_id| {
                self.subskills
                    .get(prereq_id)
                    .is_some_and(|p| p.mastery_level >= p.target_level)
            });
            if prereqs_mastered {
                frontier.push(sub.id.clone());
            }
        }

        // Deterministic ordering: lowest mastery first, then slug order.
        frontier.sort_by(|a, b| {
            let ma = self.subskills.get(a).map(|s| s.mastery_level);
            let mb = self.subskills.get(b).map(|s| s.mastery_level);
            ma.cmp(&mb).then_with(|| a.cmp(b))
        });
        frontier
    }

    pub fn all_topic_subskills_mastered(&self, topic_id: &TopicId) -> bool {
        let nodes = self.topic_subskills(topic_id);
        !nodes.is_empty() && nodes.iter().all(|s| s.mastery_level >= s.target_level)
    }
}

/// Whether a topic has been placed: explicitly marked, or carrying mastery above `UNSEEN` from
/// a legacy placement before `placement_completed` existed. A mapped topic the learner quit
/// mid-diagnostic stays unplaced even if diagnostic turns already seeded FSRS stability.
pub fn is_topic_placed(dag: &SkillDag, topic_id: &TopicId) -> bool {
    let Some(topic) = dag.topics.get(topic_id) else {
        return false;
    };
    if topic.subskills.is_empty() {
        return false;
    }
    let nodes = dag.topic_subskills(topic_id);
    if nodes.is_empty() {
        return false;
    }
    topic.placement_completed || nodes.iter().any(|s| s.mastery_level > MasteryLevel::UNSEEN)
}
