//! Learner-facing text for a model call or cascade that failed.
//!
//! The text crosses the wire in `session_status.error`, so it obeys the no-leak rule: a reply
//! that did not parse or validate may hold an answer key and is never quoted. The daemon log
//! keeps the full error.

use std::path::Path;

use intersect_agents::AgentError;

use crate::runtime::RuntimeError;

const MAX_DETAIL_CHARS: usize = 240;

pub(crate) fn learner_message(error: &RuntimeError) -> String {
    match error {
        RuntimeError::Agent(error) => agent_message(error),
        RuntimeError::Engine(_) | RuntimeError::Domain(_) => unusable_reply(),
        RuntimeError::GroundingUnavailable(_) => {
            "The passages this step needs could not be found in your sources.".to_owned()
        }
        RuntimeError::Vault(_)
        | RuntimeError::Index(_)
        | RuntimeError::NoSessionsFound
        | RuntimeError::EffectLoopLimit => {
            "Intersect hit an internal problem. The daemon log has the details.".to_owned()
        }
    }
}

fn agent_message(error: &AgentError) -> String {
    match error {
        AgentError::HarnessFailed {
            binary,
            status,
            stderr,
        } => {
            let detail = detail(stderr);
            match (detail.is_empty(), status) {
                (false, _) => format!("{} failed: {detail}", tool(binary)),
                (true, Some(code)) => format!("{} failed with status {code}.", tool(binary)),
                (true, None) => format!("{} was stopped before it answered.", tool(binary)),
            }
        }
        AgentError::HarnessIo { binary, source } => {
            format!("{} could not be run: {source}.", tool(binary))
        }
        AgentError::HarnessTimeout { binary, secs } => format!(
            "{} did not answer within {secs} seconds. Check that it is signed in.",
            tool(binary)
        ),
        AgentError::HarnessReported(reason) => {
            format!("The model reported an error: {}", detail(reason))
        }
        AgentError::Http(error) if error.is_timeout() => {
            "The model provider did not answer in time.".to_owned()
        }
        AgentError::Http(_) => "The model provider could not be reached.".to_owned(),
        AgentError::ProviderHttp { status, body } => {
            let detail = detail(body);
            if detail.is_empty() {
                format!("The model provider returned HTTP {status}.")
            } else {
                format!("The model provider returned HTTP {status}: {detail}")
            }
        }
        AgentError::Parse(_) | AgentError::Json(_) => unusable_reply(),
        AgentError::UnknownProvider(_)
        | AgentError::MissingApiKey(_)
        | AgentError::MissingModel(_)
        | AgentError::MissingHarnessKind(_)
        | AgentError::Config(_)
        | AgentError::ProviderUnavailable(_) => detail(&error.to_string()),
    }
}

fn unusable_reply() -> String {
    "The model's reply could not be used.".to_owned()
}

fn tool(binary: &str) -> &str {
    Path::new(binary)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(binary)
}

/// The first line with words in it, without a leading "Error:" and bounded in length.
fn detail(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| line.chars().any(char::is_alphanumeric))
        .unwrap_or_default();
    let line = match line.get(..6) {
        Some(prefix) if prefix.eq_ignore_ascii_case("error:") => line[6..].trim_start(),
        _ => line,
    };
    if line.chars().count() <= MAX_DETAIL_CHARS {
        return line.to_owned();
    }
    let mut short: String = line.chars().take(MAX_DETAIL_CHARS).collect();
    short.push('…');
    short
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_harness_names_the_tool_and_its_first_error_line() {
        let error = RuntimeError::Agent(AgentError::HarnessFailed {
            binary: "/Users/learner/.local/bin/agy".into(),
            status: Some(1),
            stderr: "\nError: not signed in\nusage: agy".into(),
        });
        assert_eq!(learner_message(&error), "agy failed: not signed in");
    }

    #[test]
    fn an_unusable_reply_is_never_quoted() {
        let error = RuntimeError::Agent(AgentError::Parse("raw: {\"flaw_spans\":[3]}".into()));
        assert_eq!(
            learner_message(&error),
            "The model's reply could not be used."
        );
    }

    #[test]
    fn a_long_detail_is_cut_on_a_character_boundary() {
        assert_eq!(
            detail(&"å".repeat(500)).chars().count(),
            MAX_DETAIL_CHARS + 1
        );
        assert_eq!(detail("ååååå"), "ååååå");
    }
}
