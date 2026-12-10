//! `intersect delete ...` and `intersect reset ...`: they preview, ask, and run through the
//! same daemon implementation the desktop app uses.

use std::fs;
use std::path::Path;
use std::process::{Command as Process, Output, Stdio};

use serde_json::Value;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_intersect");

fn run(vault: &Path, args: &[&str]) -> Output {
    Process::new(BIN)
        .arg("--vault")
        .arg(vault)
        .args(["--embedded", "--mock"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn ok(vault: &Path, args: &[&str]) -> String {
    let out = run(vault, args);
    assert!(
        out.status.success(),
        "`intersect {}` failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn book_world() -> (TempDir, std::path::PathBuf, String) {
    let tmp = TempDir::new().unwrap();
    let vault = tmp.path().join("vault");
    let original = tmp.path().join("notes.md");
    fs::write(
        &original,
        "# Replication\n\nLeaders replicate.\n\n# Consensus\n\nMajorities agree.\n",
    )
    .unwrap();
    let ingested: Value = serde_json::from_str(&ok(
        &vault,
        &[
            "--json",
            "ingest",
            original.to_str().unwrap(),
            "--id",
            "notes",
        ],
    ))
    .unwrap();
    let _ = ingested;
    ok(
        &vault,
        &["--json", "book", "plan", "notes", "--title", "Notes Book"],
    );
    (tmp, vault, "notes-book".into())
}

#[test]
fn without_yes_it_previews_and_changes_nothing() {
    let (_tmp, vault, book) = book_world();
    let out = run(&vault, &["delete", "topic", &book]);
    assert!(!out.status.success(), "piped input is never agreement");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Delete book \"Notes Book\""), "{stdout}");
    assert!(stdout.contains("2 chapters"), "{stdout}");
    assert!(
        stdout.contains("original files are not touched"),
        "{stdout}"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--yes"), "{stderr}");
    assert!(vault.join("topics").join(format!("{book}.md")).exists());
    assert!(!vault.join(".trash").exists());
}

#[test]
fn reset_then_delete_with_yes_moves_files_to_trash_and_leaves_the_original() {
    let (tmp, vault, book) = book_world();
    let original = tmp.path().join("notes.md");
    let before = fs::read(&original).unwrap();

    let reset = ok(&vault, &["reset", &book, "--yes"]);
    assert!(reset.contains("Started over"), "{reset}");
    assert!(vault.join("topics").join(format!("{book}.md")).exists());

    let json: Value = serde_json::from_str(
        ok(
            &vault,
            &["--json", "delete", "topic", &book, "--sources", "--yes"],
        )
        .lines()
        .last()
        .unwrap(),
    )
    .unwrap();
    let trash = Path::new(json["trash_path"].as_str().unwrap());
    assert!(trash.join("manifest.json").exists());
    assert!(trash.join("sources/notes.md").exists());
    assert!(!vault.join("topics").join(format!("{book}.md")).exists());
    assert_eq!(
        fs::read(&original).unwrap(),
        before,
        "the learner's file is untouched"
    );
    let topics = ok(&vault, &["topics"]);
    assert!(!topics.contains("Notes Book"), "{topics}");
    let sources: Value = serde_json::from_str(&ok(&vault, &["--json", "sources"])).unwrap();
    assert!(
        sources["sources"].as_array().unwrap().is_empty(),
        "{sources}"
    );
}

#[test]
fn deleting_a_source_still_in_use_is_refused_and_names_the_book() {
    let (_tmp, vault, book) = book_world();
    let out = run(&vault, &["delete", "source", "notes", "--yes"]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Notes Book"), "{stderr}");
    assert!(vault.join("sources/notes.md").exists());
    assert!(vault.join("topics").join(format!("{book}.md")).exists());
}

#[test]
fn deleting_an_unknown_capture_says_so() {
    let (_tmp, vault, _book) = book_world();
    let out = run(&vault, &["delete", "capture", "nope", "--yes"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .to_lowercase()
            .contains("not found")
    );
}
