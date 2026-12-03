use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{BeliefId, SubskillId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BeliefStatus {
    ActiveMisconception,
    VerifiedMentalModel,
    Resolved,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeliefRecord {
    pub id: BeliefId,
    pub subskills: Vec<SubskillId>,
    pub proposition: String,
    pub reasoning_pattern: String,
    pub status: BeliefStatus,
    pub updated_at: DateTime<Utc>,
}
