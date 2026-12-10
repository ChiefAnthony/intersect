use std::collections::BTreeMap;
use std::fs;

use intersect_domain::{FsrsState, MasteryLevel, Subskill, SubskillId};
use intersect_memory::{SqliteIndex, VaultStore};
use tempfile::TempDir;

fn subskill(id: &str) -> Subskill {
    Subskill {
        id: SubskillId::new(id).unwrap(),
        title: id.into(),
        topics: vec![],
        mastery_level: MasteryLevel::DEVELOPING,
        target_level: MasteryLevel::INDEPENDENT,
        prerequisites: vec![],
        prerequisite_weights: BTreeMap::new(),
        fsrs: FsrsState::default(),
        evidence_at_current_level: vec![],
        last_applied_events: BTreeMap::new(),
        notes_markdown: "notes\n".into(),
        source_anchors: Vec::new(),
    }
}

fn leftover_temp_files(dir: &std::path::Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".tmp."))
        .collect()
}

// The parent-directory fsync after rename is not observable from a unit test; it is verified by
// reading `atomic_write` and `append_events`. This covers the observable half: a failed write
// must not leave its temp file behind.
#[test]
fn failed_atomic_write_removes_its_temp_file() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let sub = subskill("blocked");
    // A directory at the target path makes the final rename fail.
    fs::create_dir_all(vault.subskill_path(&sub.id)).unwrap();

    assert!(vault.save_subskill(&sub).is_err());
    assert_eq!(
        leftover_temp_files(&vault.subskills_dir()),
        Vec::<String>::new()
    );
}

#[test]
fn bad_notes_are_skipped_and_reported_without_blocking_the_vault() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    vault.save_subskill(&subskill("alpha")).unwrap();
    vault.save_subskill(&subskill("beta")).unwrap();
    let no_frontmatter = vault.subskills_dir().join("stray-note.md");
    let empty_frontmatter = vault.subskills_dir().join("empty-note.md");
    let bad_topic = vault.topics_dir().join("stray-topic.md");
    fs::write(&no_frontmatter, "# Just an Obsidian note\n").unwrap();
    fs::write(&empty_frontmatter, "---\n---\nbody\n").unwrap();
    fs::write(&bad_topic, "no frontmatter here\n").unwrap();

    let loaded = vault.load_dag_report().unwrap();
    let ids: Vec<&str> = loaded.dag.subskills.keys().map(|k| k.as_str()).collect();
    assert_eq!(ids, ["alpha", "beta"]);
    let mut skipped: Vec<_> = loaded.skipped.iter().map(|s| s.path.clone()).collect();
    skipped.sort();
    let mut expected = vec![no_frontmatter, empty_frontmatter, bad_topic];
    expected.sort();
    assert_eq!(skipped, expected);
    assert!(loaded.skipped.iter().all(|s| !s.reason.is_empty()));

    // Existing callers keep working instead of failing on the stray notes.
    assert_eq!(vault.load_dag().unwrap().subskills.len(), 2);
    let idx = SqliteIndex::open_or_rebuild(&vault).unwrap();
    assert_eq!(
        idx.subskill_mastery(&SubskillId::new("alpha").unwrap())
            .unwrap(),
        Some(MasteryLevel::DEVELOPING.as_u8())
    );
}

#[test]
fn colliding_ids_are_an_error_not_a_skip() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    vault.save_subskill(&subskill("alpha")).unwrap();
    // A second, valid file whose frontmatter id duplicates "alpha".
    let raw = fs::read_to_string(vault.subskill_path(&SubskillId::new("alpha").unwrap())).unwrap();
    fs::write(vault.subskills_dir().join("alpha-copy.md"), raw).unwrap();
    assert!(vault.load_dag_report().is_err());
}
