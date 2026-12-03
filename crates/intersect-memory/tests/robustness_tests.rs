use std::collections::BTreeMap;
use std::fs;

use intersect_domain::{FsrsState, MasteryLevel, Subskill, SubskillId};
use intersect_memory::VaultStore;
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
