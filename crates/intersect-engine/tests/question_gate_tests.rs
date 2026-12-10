use intersect_engine::validation::{ValidationError, validate_single_question};

#[test]
fn allows_single_question() {
    assert_eq!(validate_single_question("What is a term?"), Ok(()));
}

#[test]
fn allows_zero_question_imperative() {
    assert_eq!(
        validate_single_question("Explain how a commit works."),
        Ok(())
    );
}

#[test]
fn allows_quoted_question_mark_alongside_one_question() {
    assert_eq!(
        validate_single_question(r#"Why does "is it safe?" matter?"#),
        Ok(())
    );
}

#[test]
fn allows_inline_code_question_mark_alongside_one_question() {
    assert_eq!(
        validate_single_question("What does `foo()?` do in Rust?"),
        Ok(())
    );
}

#[test]
fn allows_fenced_code_question_mark_alongside_one_question() {
    assert_eq!(
        validate_single_question("What does this do?\n```rust\nlet x = f()?;\n```"),
        Ok(())
    );
}

#[test]
fn rejects_unclosed_double_quote_hiding_questions() {
    assert_eq!(
        validate_single_question(r#"What is a term? Why does "it matter? And how?"#),
        Err(ValidationError::MultipleQuestions(3))
    );
}

#[test]
fn rejects_unclosed_backtick_hiding_questions() {
    assert_eq!(
        validate_single_question("What is a term? Why does `it matter? And how?"),
        Err(ValidationError::MultipleQuestions(3))
    );
}

#[test]
fn rejects_unclosed_fence_hiding_questions() {
    assert_eq!(
        validate_single_question("What is a term? Why?\n```\nAnd how?"),
        Err(ValidationError::MultipleQuestions(3))
    );
}

#[test]
fn allows_curly_quoted_literals() {
    assert_eq!(
        validate_single_question(
            "Is \u{201c}commit?\u{201d} the same as \u{201c}safe commit?\u{201d}"
        ),
        Ok(())
    );
}

#[test]
fn rejects_two_real_questions_beside_curly_quotes() {
    assert_eq!(
        validate_single_question("What is \u{201c}a term?\u{201d} Why does it matter? And how?"),
        Err(ValidationError::MultipleQuestions(2))
    );
}

#[test]
fn rejects_real_world_compound_questions_from_review() {
    assert_eq!(
        validate_single_question(
            "Given the leader appends \"x=1\", what do you predict happens to the follower's log, \
             and how would that outcome change if the leader crashed?"
        ),
        Err(ValidationError::CompoundQuestion)
    );
    assert_eq!(
        validate_single_question(
            "What do you predict the user will see, and what would you change to prevent that \
             experience?"
        ),
        Err(ValidationError::CompoundQuestion)
    );
}

#[test]
fn allows_short_single_target_tags_after_and() {
    assert_eq!(
        validate_single_question("What is wrong with this code, and where?"),
        Ok(())
    );
    assert_eq!(
        validate_single_question("Predict what breaks, and why?"),
        Ok(())
    );
    assert_eq!(
        validate_single_question("Which node wins, and why?"),
        Ok(())
    );
    assert_eq!(
        validate_single_question(
            "Predict what happens when two leaders accept writes concurrently."
        ),
        Ok(())
    );
}

#[test]
fn rejects_second_interrogative_clause_without_a_comma() {
    assert_eq!(
        validate_single_question(
            "What happens to the follower log and how would a leader crash change it?"
        ),
        Err(ValidationError::CompoundQuestion)
    );
}

#[test]
fn allows_a_single_question_whose_first_clause_ends_in_and() {
    assert_eq!(
        validate_single_question("Why do a leader and a follower diverge on commit index?"),
        Ok(())
    );
}

#[test]
fn allows_temporal_and_when_setup_clause_before_the_only_question() {
    assert_eq!(
        validate_single_question(
            "Suppose a leader crashes before flushing the WAL and when it recovers its log is empty, what invariant breaks?"
        ),
        Ok(())
    );
    assert_eq!(
        validate_single_question(
            "What does the follower do when the leader crashes and when a new leader is elected?"
        ),
        Ok(())
    );
    assert_eq!(
        validate_single_question(
            "When a node restarts and when its log lags, what must the leader send?"
        ),
        Ok(())
    );
    assert_eq!(
        validate_single_question(
            "What is the invariant which must hold and which breaks under partition?"
        ),
        Ok(())
    );
    assert_eq!(
        validate_single_question("Does this violate linearizability, or not?"),
        Ok(())
    );
}

#[test]
fn rejects_auxiliary_led_compound_questions() {
    assert_eq!(
        validate_single_question(
            "Is the log append-only, and would a follower accept a stale read?"
        ),
        Err(ValidationError::CompoundQuestion)
    );
    assert_eq!(
        validate_single_question(
            "Does the snapshot isolate reads, and can a stale read be visible?"
        ),
        Err(ValidationError::CompoundQuestion)
    );
    assert_eq!(
        validate_single_question(
            "Can a leader commit without a quorum, and should the follower reject?"
        ),
        Err(ValidationError::CompoundQuestion)
    );
}

#[test]
fn swedish_compound_questions_are_rejected_in_swedish_topics() {
    use intersect_domain::StudyLanguage;
    use intersect_engine::validate_single_question_with_language;

    for question in [
        "Vad är en invariant, och varför gäller den?",
        "Vad är en invariant och hur bevisar vi den?",
        "Vilken roll har loggen, samt hur påverkar den läsning?",
    ] {
        assert_eq!(
            validate_single_question_with_language(question, StudyLanguage::Swedish),
            Err(ValidationError::CompoundQuestion),
            "expected a compound rejection for: {question}"
        );
    }

    assert_eq!(
        validate_single_question_with_language(
            "Vad är en invariant, och varför?",
            StudyLanguage::Swedish
        ),
        Ok(()),
        "short coordinated tags stay allowed"
    );
}
