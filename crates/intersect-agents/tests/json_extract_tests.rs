use intersect_agents::strip_json_fence;

fn parses_to_ok_true(raw: &str) {
    let cleaned = strip_json_fence(raw);
    let v: serde_json::Value = serde_json::from_str(cleaned)
        .unwrap_or_else(|e| panic!("failed to parse {cleaned:?} from {raw:?}: {e}"));
    assert_eq!(v, serde_json::json!({"ok": true}));
}

#[test]
fn fenced_block_followed_by_prose_with_braces() {
    parses_to_ok_true("```json\n{\"ok\": true}\n```\nHope that helps! Note {see above}.");
}

#[test]
fn unfenced_json_followed_by_note_with_braces() {
    parses_to_ok_true("{\"ok\": true}\n\nNote: {x} is optional.");
}

#[test]
fn uppercase_json_fence() {
    parses_to_ok_true("```JSON\n{\"ok\": true}\n```");
}

#[test]
fn prose_prefix_with_stray_braces_before_json() {
    parses_to_ok_true("Use {braces} like so: {\"ok\": true} done");
}

#[test]
fn braces_inside_strings_do_not_confuse_extraction() {
    let raw = "Here: {\"ok\": \"a } b { c\"} trailing }";
    let cleaned = strip_json_fence(raw);
    let v: serde_json::Value = serde_json::from_str(cleaned).unwrap();
    assert_eq!(v["ok"], "a } b { c");
}

#[test]
fn no_json_returns_trimmed_input() {
    assert_eq!(strip_json_fence("  not json  "), "not json");
}
