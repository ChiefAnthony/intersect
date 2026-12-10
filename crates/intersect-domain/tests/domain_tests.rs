use std::collections::BTreeMap;

use intersect_domain::{
    ConfidencePct, DomainError, EventSeq, FsrsState, MasteryLevel, PrerequisiteWeight, SkillDag,
    Subskill, SubskillId, Topic, TopicId, TurnNumber, slugify,
};

fn make_subskill(id: &str, topics: &[&str], mastery: u8, target: u8, prereqs: &[&str]) -> Subskill {
    let prereq_ids: Vec<SubskillId> = prereqs
        .iter()
        .map(|p| SubskillId::new(*p).unwrap())
        .collect();
    let weights = prereq_ids
        .iter()
        .map(|p| (p.clone(), PrerequisiteWeight::new(0.6).unwrap()))
        .collect();
    Subskill {
        id: SubskillId::new(id).unwrap(),
        title: id.to_owned(),
        topics: topics.iter().map(|t| TopicId::new(*t).unwrap()).collect(),
        mastery_level: MasteryLevel::new(mastery).unwrap(),
        target_level: MasteryLevel::new(target).unwrap(),
        prerequisites: prereq_ids,
        prerequisite_weights: weights,
        fsrs: FsrsState::default(),
        evidence_at_current_level: Vec::new(),
        last_applied_events: BTreeMap::new(),
        notes_markdown: String::new(),
        source_anchors: Vec::new(),
    }
}

#[test]
fn validates_slug_and_numeric_ids() {
    assert!(SubskillId::new("raft-leader-election").is_ok());
    assert!(SubskillId::new("Raft").is_err());
    assert!(SubskillId::new("-leading").is_err());
    assert!(SubskillId::new("double--dash").is_err());
    assert!(SubskillId::new("").is_err());

    assert_eq!(
        slugify("Raft Leader Election!").unwrap(),
        "raft-leader-election"
    );
    assert_eq!(TurnNumber::ZERO.next(), TurnNumber::new(1));
    assert_eq!(EventSeq::ZERO.next(), EventSeq::new(1));
}

#[test]
fn validates_bounded_value_types_at_serde_boundary() {
    assert!(MasteryLevel::new(5).is_ok());
    assert!(MasteryLevel::new(6).is_err());
    assert!(serde_json::from_str::<MasteryLevel>("6").is_err());

    assert!(ConfidencePct::new(100).is_ok());
    assert!(ConfidencePct::new(101).is_err());
    assert!(serde_json::from_str::<ConfidencePct>("101").is_err());

    assert!(PrerequisiteWeight::new(0.5).is_ok());
    assert!(PrerequisiteWeight::new(1.1).is_err());
    assert!(PrerequisiteWeight::new(f32::NAN).is_err());
}

#[test]
fn rejects_cycles_self_loops_and_missing_prerequisites_globally() {
    let mut dag = SkillDag::new();
    dag.subskills.insert(
        SubskillId::new("a").unwrap(),
        make_subskill("a", &["t1"], 0, 4, &[]),
    );
    dag.subskills.insert(
        SubskillId::new("b").unwrap(),
        make_subskill("b", &["t1"], 0, 4, &["a"]),
    );
    assert!(dag.validate_acyclic().is_ok());

    // Union introducing cycle a -> b -> a across topics must fail.
    let mut proposed = BTreeMap::new();
    proposed.insert(
        SubskillId::new("a").unwrap(),
        vec![SubskillId::new("b").unwrap()],
    );
    assert!(matches!(
        dag.validate_acyclic_union(&proposed),
        Err(DomainError::CycleDetected(_))
    ));

    // Self-loop must fail.
    let mut self_loop = BTreeMap::new();
    self_loop.insert(
        SubskillId::new("c").unwrap(),
        vec![SubskillId::new("c").unwrap()],
    );
    assert!(matches!(
        dag.validate_acyclic_union(&self_loop),
        Err(DomainError::SelfLoop(_))
    ));

    // Missing prerequisite must fail.
    let mut missing = BTreeMap::new();
    missing.insert(
        SubskillId::new("c").unwrap(),
        vec![SubskillId::new("does-not-exist").unwrap()],
    );
    assert!(matches!(
        dag.validate_acyclic_union(&missing),
        Err(DomainError::MissingPrerequisite { .. })
    ));
}

#[test]
fn computes_knowledge_frontier_with_shared_multi_topic_subskills() {
    let mut dag = SkillDag::new();
    let t1 = TopicId::new("distributed-systems").unwrap();
    let t2 = TopicId::new("databases").unwrap();

    dag.topics.insert(
        t1.clone(),
        Topic {
            id: t1.clone(),
            title: "Distributed Systems".into(),
            target_level: MasteryLevel::INDEPENDENT,
            subskills: vec![
                SubskillId::new("quorum-consensus").unwrap(),
                SubskillId::new("raft-leader-election").unwrap(),
                SubskillId::new("log-replication").unwrap(),
            ],
            parent_topic: None,
            overview_markdown: String::new(),
            sources: Vec::new(),
            source_scopes: Vec::new(),
            placement_completed: false,
        },
    );
    dag.topics.insert(
        t2.clone(),
        Topic {
            id: t2.clone(),
            title: "Databases".into(),
            target_level: MasteryLevel::INDEPENDENT,
            subskills: vec![
                SubskillId::new("quorum-consensus").unwrap(),
                SubskillId::new("wal-recovery").unwrap(),
            ],
            parent_topic: None,
            overview_markdown: String::new(),
            sources: Vec::new(),
            source_scopes: Vec::new(),
            placement_completed: false,
        },
    );

    // quorum-consensus is shared across both topics and already mastered at Level 4.
    dag.subskills.insert(
        SubskillId::new("quorum-consensus").unwrap(),
        make_subskill(
            "quorum-consensus",
            &["distributed-systems", "databases"],
            4,
            4,
            &[],
        ),
    );
    dag.subskills.insert(
        SubskillId::new("raft-leader-election").unwrap(),
        make_subskill(
            "raft-leader-election",
            &["distributed-systems"],
            1,
            4,
            &["quorum-consensus"],
        ),
    );
    dag.subskills.insert(
        SubskillId::new("log-replication").unwrap(),
        make_subskill(
            "log-replication",
            &["distributed-systems"],
            0,
            4,
            &["raft-leader-election"],
        ),
    );
    dag.subskills.insert(
        SubskillId::new("wal-recovery").unwrap(),
        make_subskill("wal-recovery", &["databases"], 0, 4, &["quorum-consensus"]),
    );

    assert_eq!(
        dag.knowledge_frontier(&t1),
        vec![SubskillId::new("raft-leader-election").unwrap()]
    );
    assert_eq!(
        dag.knowledge_frontier(&t2),
        vec![SubskillId::new("wal-recovery").unwrap()]
    );
}
