use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The natural language a topic is studied in. It controls the language the tutor, architect,
/// author, extractor, and final-exam prompts write their prose in. JSON keys and enum values
/// stay English regardless of this value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StudyLanguage {
    #[default]
    English,
    Swedish,
}

impl StudyLanguage {
    /// Stable two-letter code persisted in the vault and config.
    pub const fn code(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::Swedish => "sv",
        }
    }

    /// Name rendered in the `LANGUAGE=` prompt line and the static language rule.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::Swedish => "Swedish",
        }
    }

    /// Accepts a two-letter code, an English name, or the language's own name.
    pub fn from_code(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "en" | "eng" | "english" => Some(Self::English),
            "sv" | "swe" | "swedish" | "svenska" => Some(Self::Swedish),
            _ => None,
        }
    }

    /// `true` for English so serde can skip the field and keep old fixtures byte-identical.
    pub fn is_english(&self) -> bool {
        *self == Self::English
    }

    /// Small stopword-ratio heuristic. It needs no external dependency and is deterministic.
    ///
    /// The text is tokenized on non-letters and lowercased. A language wins when it matches
    /// enough of its high-frequency function words and has a strictly higher share than the
    /// other language. Ties fall back to English.
    pub fn detect(text: &str) -> Self {
        let mut total = 0usize;
        let mut english = 0usize;
        let mut swedish = 0usize;
        for raw in text.split(|c: char| !c.is_alphabetic()) {
            if raw.is_empty() {
                continue;
            }
            let token = raw.to_lowercase();
            total += 1;
            if ENGLISH_STOPWORDS.contains(&token.as_str()) {
                english += 1;
            }
            if SWEDISH_STOPWORDS.contains(&token.as_str()) {
                swedish += 1;
            }
        }

        // Short headings and titles carry too few function words to classify reliably.
        if total < MIN_TOKENS {
            return Self::English;
        }
        if swedish >= MIN_SWEDISH_HITS && swedish > english {
            Self::Swedish
        } else {
            Self::English
        }
    }
}

impl Serialize for StudyLanguage {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.code())
    }
}

impl<'de> Deserialize<'de> for StudyLanguage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::from_code(&raw).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "unknown study language `{raw}`; expected one of: en, sv"
            ))
        })
    }
}

const MIN_TOKENS: usize = 20;
const MIN_SWEDISH_HITS: usize = 3;

const ENGLISH_STOPWORDS: &[&str] = &[
    "the", "and", "of", "to", "in", "a", "is", "that", "for", "it", "as", "with", "was", "on",
    "be", "by", "this", "are", "or", "from", "at", "an", "not", "have", "has", "can", "will",
    "what", "how", "why", "when", "we", "you", "they", "their", "its", "if", "then", "there",
    "which", "these", "those", "but", "so", "do", "does", "did", "would", "should", "could",
];

const SWEDISH_STOPWORDS: &[&str] = &[
    "och", "att", "det", "som", "en", "ett", "på", "är", "av", "för", "med", "till", "den", "har",
    "inte", "om", "men", "var", "jag", "du", "vi", "de", "kan", "ska", "från", "eller", "också",
    "när", "så", "vad", "hur", "varför", "detta", "dessa", "denna", "sig", "sin", "sitt", "blir",
    "blev", "vara", "varit", "utan", "inom", "under", "över", "mot", "vid", "efter",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_swedish_from_function_words() {
        let text = "Det här är en bok om matematik. Vi har en ekvation och vi kan lösa den med \
                    en metod som är enkel. Om vi inte förstår den, så måste vi öva mer.";
        assert_eq!(StudyLanguage::detect(text), StudyLanguage::Swedish);
    }

    #[test]
    fn detects_english_from_function_words() {
        let text = "This is a book about mathematics. We have an equation and we can solve it \
                    with a method that is simple. If we do not understand it, then we must practice.";
        assert_eq!(StudyLanguage::detect(text), StudyLanguage::English);
    }

    #[test]
    fn short_text_falls_back_to_english() {
        assert_eq!(StudyLanguage::detect("Kapitel 1"), StudyLanguage::English);
        assert_eq!(StudyLanguage::detect(""), StudyLanguage::English);
    }

    #[test]
    fn codes_and_names_round_trip() {
        for (raw, expected) in [
            ("en", StudyLanguage::English),
            ("English", StudyLanguage::English),
            ("sv", StudyLanguage::Swedish),
            ("svenska", StudyLanguage::Swedish),
        ] {
            assert_eq!(StudyLanguage::from_code(raw), Some(expected));
        }
        assert_eq!(StudyLanguage::from_code("fr"), None);
    }
}
