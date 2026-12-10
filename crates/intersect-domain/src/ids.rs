use std::fmt;

use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum DomainError {
    #[error(
        "invalid slug `{0}`: must be non-empty lowercase ascii [a-z0-9-] without leading, trailing, or consecutive hyphens"
    )]
    InvalidSlug(String),
    #[error("invalid mastery level {0}: must be in 0..=5")]
    InvalidMasteryLevel(u8),
    #[error("invalid confidence percentage {0}: must be in 0..=100")]
    InvalidConfidencePct(u8),
    #[error("invalid prerequisite weight {0}: must be finite and in 0.0..=1.0")]
    InvalidWeight(String),
    #[error("duplicate subskill slug `{0}` in curriculum proposal")]
    DuplicateSubskill(String),
    #[error("subskill `{subskill}` references missing prerequisite `{prerequisite}`")]
    MissingPrerequisite {
        subskill: String,
        prerequisite: String,
    },
    #[error("subskill `{0}` cannot depend on itself")]
    SelfLoop(String),
    #[error("cycle detected in prerequisite DAG involving `{0}`")]
    CycleDetected(String),
    #[error("curriculum must contain 4 to 10 concrete subskills, got {0}")]
    InvalidCurriculumSize(usize),
}

pub fn validate_slug(raw: &str) -> Result<(), DomainError> {
    if raw.is_empty() || raw.starts_with('-') || raw.ends_with('-') || raw.contains("--") {
        return Err(DomainError::InvalidSlug(raw.to_owned()));
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(DomainError::InvalidSlug(raw.to_owned()));
    }
    Ok(())
}

/// Transliterates one lowercase Latin character carrying a diacritic to its ASCII form. Some
/// mappings expand to two letters (`ß` -> `ss`, `æ` -> `ae`).
fn transliterate(ch: char) -> Option<&'static str> {
    Some(match ch {
        'å' | 'á' | 'à' | 'â' | 'ã' | 'ä' | 'ā' | 'ă' | 'ą' => "a",
        'æ' => "ae",
        'ç' | 'ć' | 'č' => "c",
        'ð' | 'ď' => "d",
        'é' | 'è' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => "e",
        'ğ' => "g",
        'í' | 'ì' | 'î' | 'ï' | 'ī' | 'į' => "i",
        'ł' | 'ĺ' | 'ľ' => "l",
        'ñ' | 'ń' | 'ň' => "n",
        'ó' | 'ò' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ő' | 'œ' => {
            if ch == 'œ' {
                "oe"
            } else {
                "o"
            }
        }
        'ř' => "r",
        'ß' => "ss",
        'š' | 'ś' | 'ş' => "s",
        'ť' | 'ţ' => "t",
        'ú' | 'ù' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' | 'ų' => "u",
        'ý' | 'ÿ' => "y",
        'ž' | 'ź' | 'ż' => "z",
        'þ' => "th",
        _ => return None,
    })
}

pub fn slugify(input: &str) -> Result<String, DomainError> {
    let mut out = String::with_capacity(input.len());
    let mut prev_hyphen = true;
    for ch in input.chars() {
        let lower = ch.to_lowercase().next().unwrap_or(ch);
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            out.push(lower);
            prev_hyphen = false;
        } else if let Some(ascii) = transliterate(lower) {
            out.push_str(ascii);
            prev_hyphen = false;
        } else if !prev_hyphen {
            out.push('-');
            prev_hyphen = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    validate_slug(&out)?;
    Ok(out)
}

macro_rules! define_slug_id {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn new(raw: impl Into<String>) -> Result<Self, DomainError> {
                let s = raw.into();
                validate_slug(&s)?;
                Ok(Self(s))
            }

            pub fn from_title(title: &str) -> Result<Self, DomainError> {
                Self::new(slugify(title)?)
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = DomainError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                Self::new(value)
            }
        }

        impl TryFrom<&str> for $name {
            type Error = DomainError;

            fn try_from(value: &str) -> Result<Self, Self::Error> {
                Self::new(value)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                let raw = String::deserialize(deserializer)?;
                Self::new(raw).map_err(serde::de::Error::custom)
            }
        }
    };
}

define_slug_id!(TopicId);
define_slug_id!(SubskillId);
define_slug_id!(SessionId);
define_slug_id!(BeliefId);
define_slug_id!(SourceId);
define_slug_id!(CaptureId);

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct TurnNumber(u32);

impl TurnNumber {
    pub const ZERO: Self = Self(0);

    pub const fn new(value: u32) -> Self {
        Self(value)
    }

    pub const fn as_u32(self) -> u32 {
        self.0
    }

    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

impl fmt::Display for TurnNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct EventSeq(u64);

impl EventSeq {
    pub const ZERO: Self = Self(0);

    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn as_u64(self) -> u64 {
        self.0
    }

    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

impl fmt::Display for EventSeq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}
