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
        validate_single_question(
            "What is \u{201c}a term?\u{201d} Why does it matter? And how?"
        ),
        Err(ValidationError::MultipleQuestions(2))
    );
}
