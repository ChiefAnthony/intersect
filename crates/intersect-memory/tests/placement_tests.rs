//! Topic placement round-trips through the vault and survives re-mapping.

use std::collections::BTreeMap;

use intersect_domain::{
    MappedCurriculum, MasteryLevel, ProposedSubskill, SubskillId, Topic, TopicId, VaultMutation,
};
use intersect_memory::VaultStore;
use tempfile::TempDir;

fn topic(id: &TopicId, placement_completed: bool) -> Topic {
    Topic {
        id: id.clone(),
        title: "Designing Data-Intensive Applications".into(),
        target_level: MasteryLevel::INDEPENDENT,
        subskills: vec![SubskillId::new("reliability").unwrap()],
        parent_topic: None,
        overview_markdown: String::new(),
        sources: Vec::new(),
        source_scopes: Vec::new(),
        placement_completed,
        study_language: Default::default(),
    }
}

#[test]
fn placement_flag_round_trips_and_is_omitted_when_false() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let id = TopicId::new("ddia").unwrap();

    vault.save_topic(&topic(&id, false)).unwrap();
    assert!(!vault.load_topic(&id).unwrap().placement_completed);
    let raw = std::fs::read_to_string(vault.topic_path(&id)).unwrap();
    assert!(!raw.contains("placement_completed"));

    vault.save_topic(&topic(&id, true)).unwrap();
    assert!(vault.load_topic(&id).unwrap().placement_completed);

    // Re-saving an unplaced topic is a no-op, so the marker survives.
    vault
        .apply_vault_mutation(
            &VaultMutation::MarkTopicPlaced {
                topic_id: id.clone(),
            },
            MasteryLevel::INDEPENDENT,
        )
        .unwrap();
    vault
        .apply_vault_mutation(
            &VaultMutation::MarkTopicPlaced {
                topic_id: id.clone(),
            },
            MasteryLevel::INDEPENDENT,
        )
        .unwrap();
    assert!(vault.load_topic(&id).unwrap().placement_completed);
}

#[test]
fn mark_topic_placed_sets_the_flag_under_the_vault_lock() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let id = TopicId::new("ddia").unwrap();
    vault.save_topic(&topic(&id, false)).unwrap();

    vault
        .apply_vault_mutation(
            &VaultMutation::MarkTopicPlaced {
                topic_id: id.clone(),
            },
            MasteryLevel::INDEPENDENT,
        )
        .unwrap();
    assert!(vault.load_topic(&id).unwrap().placement_completed);
}

#[test]
fn merge_curriculum_preserves_an_existing_placement() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let id = TopicId::new("ddia").unwrap();
    vault.save_topic(&topic(&id, true)).unwrap();

    let curriculum = MappedCurriculum {
        topic_id: id.clone(),
        title: "Designing Data-Intensive Applications".into(),
        subskills: vec![ProposedSubskill {
            id: SubskillId::new("scalability").unwrap(),
            title: "Scalability".into(),
            prerequisites: Vec::new(),
            prerequisite_weights: BTreeMap::new(),
            initial_notes: String::new(),
            source_anchors: Vec::new(),
            resolved_anchors: Vec::new(),
        }],
        overview_markdown: String::new(),
        sources: Vec::new(),
        source_scopes: Vec::new(),
        parent_topic: None,
    };
    vault
        .apply_vault_mutation(
            &VaultMutation::MergeCurriculum(curriculum),
            MasteryLevel::INDEPENDENT,
        )
        .unwrap();

    let merged = vault.load_topic(&id).unwrap();
    assert!(merged.placement_completed);
    assert!(
        merged
            .subskills
            .contains(&SubskillId::new("scalability").unwrap())
    );
}
