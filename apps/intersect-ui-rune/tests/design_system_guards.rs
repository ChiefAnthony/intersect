//! Mechanical architecture and design-system guards for `intersect-ui-rune`.
//!
//! Enforces:
//! - Zero pedagogical logic: crate deps are limited to `intersect-domain` and `intersect-protocol`.
//! - `#![forbid(unsafe_code)]` on both library and binary roots.
//! - Tokens-only styling: no raw colour literals or raw spacing/radius numbers outside `theme.rs`.
//! - `success_color` reserved strictly for the sidebar connection dot.
//! - Exhaustive `ActionContext` -> `PrimaryActionRow` table coverage.
//! - Every registered headless scene builds cleanly without panicking.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use intersect_ui_rune::shortcuts::{ActionContext, PRIMARY_ACTIONS, primary_action_row_for};
use intersect_ui_rune::transport::fixture::FixtureTransport;
use intersect_ui_rune::{UiAppState, app_spec};

fn crate_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

/// Strips `//` line comments and string literals from a single line of Rust source so
/// identifier/call scans do not trip on doc comments or prose copy.
fn strip_comments_and_strings(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut in_string = false;
    while i < bytes.len() {
        if !in_string && i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            break;
        }
        if bytes[i] == b'"' {
            if in_string && i > 0 && bytes[i - 1] == b'\\' {
                i += 1;
                continue;
            }
            in_string = !in_string;
            out.push(' ');
            i += 1;
            continue;
        }
        if !in_string {
            out.push(bytes[i] as char);
        }
        i += 1;
    }
    out
}

/// Returns the non-test portion of a Rust source file (everything before `#[cfg(test)]`).
fn production_source(source: &str) -> &str {
    source.split("#[cfg(test)]").next().unwrap_or(source)
}

#[test]
fn rune_crate_depends_only_on_domain_and_protocol() {
    let cargo_toml = fs::read_to_string(crate_root().join("Cargo.toml")).unwrap();
    let allowed: BTreeSet<&str> = ["intersect-domain", "intersect-protocol"]
        .into_iter()
        .collect();
    let mut found_internal = BTreeSet::new();

    for line in cargo_toml.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') || trimmed.starts_with("name") {
            continue;
        }
        if let Some((key, _)) = trimmed.split_once('=') {
            let dep = key.trim();
            if dep.starts_with("intersect-") {
                found_internal.insert(dep.to_owned());
                assert!(
                    allowed.contains(dep),
                    "apps/intersect-ui-rune/Cargo.toml must not depend on `{dep}` \
                     (allowed internal crates: {allowed:?})"
                );
            }
        }
    }
    assert!(
        found_internal.contains("intersect-domain")
            && found_internal.contains("intersect-protocol"),
        "expected intersect-domain and intersect-protocol in Cargo.toml, saw {found_internal:?}"
    );
}

#[test]
fn ui_roots_forbid_unsafe_code() {
    for rel in ["src/lib.rs", "src/main.rs"] {
        let content = fs::read_to_string(crate_root().join(rel)).unwrap();
        assert!(
            content
                .lines()
                .any(|l| l.trim() == "#![forbid(unsafe_code)]"),
            "{rel} must keep `#![forbid(unsafe_code)]`"
        );
    }
}

#[test]
fn design_tokens_only_no_raw_colours_or_spacing_outside_theme() {
    let src_dir = crate_root().join("src");
    let mut files = Vec::new();
    collect_rs_files(&src_dir, &mut files);

    let forbidden_colour_calls = ["hex(", "oklch(", "oklcha(", "rgb(", "rgba("];
    let spacing_methods = [
        ".p(", ".px(", ".py(", ".pt(", ".pb(", ".pl(", ".pr(", ".gap(", ".radius(",
    ];

    let mut violations = Vec::new();

    for path in files {
        let rel = path
            .strip_prefix(&src_dir)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if rel == "theme.rs" {
            continue;
        }
        let raw = fs::read_to_string(&path).unwrap();
        let prod = production_source(&raw);

        for (idx, line) in prod.lines().enumerate() {
            let code = strip_comments_and_strings(line);
            let line_no = idx + 1;

            for token in forbidden_colour_calls {
                if let Some(pos) = code.find(token) {
                    let prev = pos.checked_sub(1).and_then(|p| code.as_bytes().get(p));
                    let is_ident_boundary = prev
                        .map(|&b| !(b.is_ascii_alphanumeric() || b == b'_'))
                        .unwrap_or(true);
                    if is_ident_boundary {
                        violations.push(format!(
                            "src/{rel}:{line_no}: raw colour call `{token}` outside src/theme.rs"
                        ));
                    }
                }
            }

            if rel != "components/sidebar.rs" && code.contains("success_color") {
                violations.push(format!(
                    "src/{rel}:{line_no}: `success_color` is reserved for the sidebar connection dot"
                ));
            }

            for method in spacing_methods {
                let mut search_from = 0;
                while let Some(offset) = code[search_from..].find(method) {
                    let arg_start = search_from + offset + method.len();
                    let arg_rest = code[arg_start..].trim_start();
                    if arg_rest
                        .as_bytes()
                        .first()
                        .is_some_and(|b| b.is_ascii_digit())
                    {
                        violations.push(format!(
                            "src/{rel}:{line_no}: raw numeric `{method}...)` outside src/theme.rs; use theme::layout::*"
                        ));
                    }
                    search_from = arg_start;
                }
            }
        }
    }

    assert!(
        violations.is_empty(),
        "design-system token violations:\n{}",
        violations.join("\n")
    );
}

#[test]
fn primary_action_table_matches_exhaustive_lookup() {
    let all_contexts = [
        ActionContext::Launcher,
        ActionContext::IntentGuard,
        ActionContext::Answering,
        ActionContext::SandboxExercise,
        ActionContext::PlacementReview,
        ActionContext::SkillMap,
        ActionContext::BlockDebrief,
        ActionContext::TrackDebrief,
        ActionContext::CompletedReview,
    ];
    assert_eq!(PRIMARY_ACTIONS.len(), all_contexts.len());
    for ctx in all_contexts {
        let row = primary_action_row_for(ctx);
        assert_eq!(row.context, ctx);
    }
}

#[test]
fn every_registered_scene_initialises_without_panicking() {
    let spec = app_spec();
    assert!(
        spec.scenes.len() >= 40,
        "expected full scene catalog, found {}",
        spec.scenes.len()
    );
    let mut seen = BTreeSet::new();
    for (name, setup) in spec.scenes {
        assert!(
            seen.insert(*name),
            "duplicate scene name registered in app_spec: {name}"
        );
        let mut state = UiAppState::new(Arc::new(FixtureTransport::new("launcher")));
        setup(&mut state);
    }
}
