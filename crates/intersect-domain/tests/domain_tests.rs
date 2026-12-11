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
    assert!(dag.validate_acyclic_union(&BTreeMap::new()).is_ok());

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
            study_language: Default::default(),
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
            study_language: Default::default(),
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

fn make_section(
    source_id: &intersect_domain::SourceId,
    section_index: u32,
    level: u8,
    title: &str,
    page_start: u32,
    page_end: u32,
) -> intersect_domain::SourceSection {
    intersect_domain::SourceSection {
        source_id: source_id.clone(),
        section_index,
        title: title.to_owned(),
        level,
        page_start: Some(page_start),
        page_end: Some(page_end),
        chunk_start: section_index * 2,
        chunk_end: section_index * 2 + 1,
    }
}

#[test]
fn plan_book_chapters_folds_ddia_shaped_outline_into_fourteen_chapters() {
    let source = intersect_domain::SourceId::new("ddia").unwrap();
    let mut sections = Vec::new();
    let mut next_idx = 0u32;
    let mut push = |level: u8, title: &str, ps: u32, pe: u32| -> u32 {
        let idx = next_idx;
        next_idx += 1;
        sections.push(make_section(&source, idx, level, title, ps, pe));
        idx
    };

    // Front matter (should be excluded from default chapters).
    push(1, "Cover", 1, 5);
    push(1, "Copyright", 6, 10);
    push(1, "Table of Contents", 11, 18);
    let preface_idx = push(1, "Preface", 19, 24);
    push(2, "Who Should Read This Book?", 20, 20);
    push(2, "Conventions Used in This Book", 22, 22);
    push(2, "Acknowledgments", 23, 24);

    // 14 chapters with nested level-2 and level-3 subsections.
    let chapter_titles = [
        "Chapter 1. Trade-Offs in Data Systems Architecture",
        "Chapter 2. Defining Nonfunctional Requirements",
        "Chapter 3. Data Models and Query Languages",
        "Chapter 4. Storage and Retrieval",
        "Chapter 5. Encoding and Evolution",
        "Chapter 6. Replication",
        "Chapter 7. Sharding",
        "Chapter 8. Transactions",
        "Chapter 9. The Trouble with Distributed Systems",
        "Chapter 10. Consistency and Consensus",
        "Chapter 11. Batch Processing",
        "Chapter 12. Stream Processing",
        "Chapter 13. A Philosophy of Streaming Systems",
        "Chapter 14. Doing the Right Thing",
    ];
    let mut expected_spans = Vec::new();
    let mut page = 25u32;
    for title in chapter_titles {
        let ch_start = page;
        let root_idx = push(1, title, ch_start, ch_start + 2);
        let sub1 = push(2, "Core Concepts", ch_start + 3, ch_start + 12);
        let sub1_detail = push(3, "Failure Modes", ch_start + 8, ch_start + 12);
        let summary = push(2, "Summary", ch_start + 13, ch_start + 20);
        expected_spans.push((
            root_idx,
            vec![root_idx, sub1, sub1_detail, summary],
            ch_start,
            ch_start + 20,
        ));
        page += 21;
    }

    // Back matter (should be excluded from default chapters).
    let glossary_idx = push(1, "Glossary", page, page + 5);
    push(1, "Index", page + 6, page + 40);
    push(1, "About the Authors", page + 41, page + 41);
    push(1, "Colophon", page + 41, page + 42);

    let planned = intersect_domain::plan_book_chapters(&sections, &[]);
    assert_eq!(
        planned.len(),
        14,
        "expected 14 chapters, got {}",
        planned.len()
    );
    for (i, chapter) in planned.iter().enumerate() {
        let (root_idx, ref expected_indices, ps, pe) = expected_spans[i];
        assert_eq!(chapter.ordinal, i + 1);
        assert_eq!(chapter.root_section.section_index, root_idx);
        assert_eq!(chapter.root_section.title, chapter_titles[i]);
        assert_eq!(chapter.section_indices, *expected_indices);
        assert_eq!(chapter.page_start, Some(ps));
        assert_eq!(chapter.page_end, Some(pe));
        assert!(!intersect_domain::is_front_or_back_matter(
            &chapter.root_section.title
        ));
    }

    // Explicit requests still keep front/back matter available as optional topics, and keep
    // default chapter ordinals stable when subset-replanning a chapter.
    let optional = intersect_domain::plan_book_chapters(
        &sections,
        &[preface_idx, expected_spans[5].0, glossary_idx],
    );
    assert_eq!(optional.len(), 3);
    assert_eq!(optional[0].root_section.title, "Preface");
    assert_eq!(optional[0].section_indices.len(), 4); // Preface + 3 subsections
    assert_eq!(optional[1].root_section.title, "Chapter 6. Replication");
    assert_eq!(optional[1].ordinal, 6);
    assert_eq!(optional[1].section_indices, expected_spans[5].1);
    assert_eq!(optional[2].root_section.title, "Glossary");
}

#[test]
fn plan_book_chapters_promotes_chapters_beneath_part_containers() {
    let source = intersect_domain::SourceId::new("parts-book").unwrap();
    let sections = vec![
        make_section(&source, 0, 1, "Cover", 1, 2),
        make_section(&source, 1, 1, "Part I. Foundations", 3, 4),
        make_section(&source, 2, 2, "Chapter 1. Reliable Systems", 5, 10),
        make_section(&source, 3, 3, "Faults and Failures", 11, 20),
        make_section(&source, 4, 2, "Chapter 2. Data Models", 21, 30),
        make_section(&source, 5, 3, "Document vs Relational", 31, 45),
        make_section(&source, 6, 1, "Index", 46, 55),
    ];
    let planned = intersect_domain::plan_book_chapters(&sections, &[]);
    assert_eq!(planned.len(), 2);
    assert_eq!(planned[0].root_section.title, "Chapter 1. Reliable Systems");
    assert_eq!(planned[0].section_indices, vec![2, 3]);
    assert_eq!(planned[0].page_start, Some(5));
    assert_eq!(planned[0].page_end, Some(20));
    assert_eq!(planned[1].root_section.title, "Chapter 2. Data Models");
    assert_eq!(planned[1].section_indices, vec![4, 5]);
    assert_eq!(planned[1].page_start, Some(21));
    assert_eq!(planned[1].page_end, Some(45));
}

#[test]
fn swedish_book_headings_plan_only_real_chapters() {
    let source = intersect_domain::SourceId::new("svensk-matematik").unwrap();
    let sections = vec![
        make_section(&source, 0, 1, "Förord", 1, 2),
        make_section(&source, 1, 1, "Innehållsförteckning", 3, 5),
        make_section(&source, 2, 1, "Kapitel 1. Ekvationer", 6, 20),
        make_section(&source, 3, 2, "1.1 Variabler", 7, 12),
        make_section(&source, 4, 2, "1.2 Lösningar", 13, 20),
        make_section(&source, 5, 1, "Kapitel 2. Funktioner", 21, 35),
        make_section(&source, 6, 2, "2.1 Linjära funktioner", 22, 35),
        make_section(&source, 7, 1, "Facit", 36, 45),
        make_section(&source, 8, 1, "Register", 46, 50),
    ];

    let planned = intersect_domain::plan_book_chapters(&sections, &[]);
    assert_eq!(planned.len(), 2, "got {:?}", planned);
    assert_eq!(planned[0].root_section.title, "Kapitel 1. Ekvationer");
    assert_eq!(planned[0].ordinal, 1);
    assert_eq!(planned[0].section_indices, vec![2, 3, 4]);
    assert_eq!(planned[1].root_section.title, "Kapitel 2. Funktioner");
    assert_eq!(planned[1].ordinal, 2);
    assert_eq!(planned[1].section_indices, vec![5, 6]);
}

#[test]
fn slugify_transliterates_latin_diacritics_without_holes() {
    let cases = [
        ("Förändringsfaktor", "forandringsfaktor"),
        ("Kapitel 1. Ekvationer", "kapitel-1-ekvationer"),
        ("Café über Straße", "cafe-uber-strasse"),
        ("Ångström & Öre", "angstrom-ore"),
    ];
    for (input, expected) in cases {
        let slug = intersect_domain::slugify(input).unwrap();
        assert_eq!(slug, expected, "input: {input}");
        assert!(!slug.contains("-r-"), "diacritic left a hole in {slug}");
    }
}
