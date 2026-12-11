//! Milestone 7 book-first end-to-end verification against the real `intersect` binary.

use std::collections::BTreeMap;
use std::fs;

use intersect_domain::{SemanticSurface, SourceId, TopicId, TrackPhase};
use intersect_memory::{SqliteIndex, VaultStore};
use pdf_extract::{Object, ObjectId, dictionary};
use tempfile::TempDir;

mod common;
use common::{
    JsonSession, base_pdf_document as base_document, build_pdf, delete_index, good_answer,
    next_command, run_cli, run_cli_ok,
};

fn dest_array(page: ObjectId) -> Object {
    Object::Array(vec![
        page.into(),
        Object::Name(b"XYZ".to_vec()),
        0.into(),
        792.into(),
        0.into(),
    ])
}

fn build_book_pdf() -> Vec<u8> {
    let (mut doc, pages_id, page_ids) = base_document(&[
        "Alpha marker: quorum intersection keeps committed entries safe.",
        "Beta marker: randomized election timeouts break split votes.",
        "Gamma marker: log matching guarantees replicated state.",
    ]);
    let root = doc.new_object_id();
    let mut items = Vec::new();
    for (index, title) in ["Chapter 1: Alpha", "Chapter 2: Beta", "Chapter 3: Gamma"]
        .iter()
        .enumerate()
    {
        let item = doc.new_object_id();
        doc.objects.insert(
            item,
            Object::Dictionary(dictionary! {
                "Title" => Object::string_literal(title.as_bytes().to_vec()),
                "Parent" => root,
                "Dest" => dest_array(page_ids[index]),
            }),
        );
        items.push(item);
    }
    for (index, item) in items.iter().enumerate() {
        if let Some(next) = items.get(index + 1) {
            doc.get_dictionary_mut(*item)
                .unwrap()
                .set("Next", Object::from(*next));
        }
        if index > 0 {
            doc.get_dictionary_mut(*item)
                .unwrap()
                .set("Prev", Object::from(items[index - 1]));
        }
    }
    doc.objects.insert(
        root,
        Object::Dictionary(dictionary! {
            "Type" => "Outlines",
            "First" => items[0],
            "Last" => items[2],
            "Count" => 3,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "Outlines" => root,
    });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

fn topic_id(raw: &str) -> TopicId {
    TopicId::new(raw).unwrap()
}

fn drive_grounded_turn(session: &mut JsonSession) {
    let mut frame = session.first.clone();
    for _ in 0..40 {
        if frame.view.header.phase == TrackPhase::Diagnostic {
            let command = next_command(&frame.view);
            frame = session.send(&command);
            continue;
        }
        if matches!(
            frame.view.surface,
            SemanticSurface::PromptAndReasonSurface { .. }
        ) {
            session.send(&good_answer());
            return;
        }
        let command = next_command(&frame.view);
        frame = session.send(&command);
    }
    panic!("session never reached a grounded prompt turn");
}

fn chapter_section<'a>(
    sections: &'a [intersect_domain::SourceSection],
    title: &str,
) -> &'a intersect_domain::SourceSection {
    sections
        .iter()
        .find(|section| section.title == title)
        .unwrap_or_else(|| panic!("missing section {title}: {sections:#?}"))
}

#[test]
fn book_outline_plan_and_chapter_start_e2e() {
    let tmp = TempDir::new().unwrap();
    let pdf = tmp.path().join("book.pdf");
    fs::write(&pdf, build_book_pdf()).unwrap();
    let pdf_arg = pdf.to_string_lossy().into_owned();

    let ingested = run_cli_ok(
        tmp.path(),
        &[
            "--embedded",
            "--json",
            "ingest",
            &pdf_arg,
            "--embedder",
            "hash",
        ],
    );
    let source_id = SourceId::new(ingested["source"]["source_id"].as_str().unwrap()).unwrap();
    assert_eq!(ingested["chunk_count"].as_u64().unwrap(), 3);

    let outline = run_cli_ok(
        tmp.path(),
        &[
            "--embedded",
            "--json",
            "sources",
            "outline",
            source_id.as_str(),
        ],
    );
    let sections = outline["sections"].as_array().unwrap();
    assert_eq!(sections.len(), 3);
    let titles: Vec<&str> = sections
        .iter()
        .map(|section| section["title"].as_str().unwrap())
        .collect();
    assert_eq!(
        titles,
        vec!["Chapter 1: Alpha", "Chapter 2: Beta", "Chapter 3: Gamma"]
    );
    for (index, section) in sections.iter().enumerate() {
        assert_eq!(section["page_start"].as_u64(), Some(index as u64 + 1));
        assert_eq!(section["page_end"].as_u64(), Some(index as u64 + 1));
        assert!(section["chunk_start"].as_u64().is_some());
        assert!(section["chunk_end"].as_u64().is_some());
    }

    let plain_outline = run_cli(
        tmp.path(),
        &["--embedded", "sources", "outline", source_id.as_str()],
    );
    assert!(plain_outline.status.success());
    let plain = String::from_utf8_lossy(&plain_outline.stdout);
    let alpha = plain.find("Chapter 1: Alpha").unwrap();
    let beta = plain.find("Chapter 2: Beta").unwrap();
    let gamma = plain.find("Chapter 3: Gamma").unwrap();
    assert!(
        alpha < beta && beta < gamma,
        "outline order changed: {plain}"
    );
    assert!(plain.contains("p. 1") && plain.contains("p. 2") && plain.contains("p. 3"));

    let plan = run_cli_ok(
        tmp.path(),
        &[
            "--embedded",
            "--json",
            "book",
            "plan",
            source_id.as_str(),
            "--title",
            "M7 Book",
        ],
    );
    assert_eq!(plan["parent_topic"]["is_book_container"], true);
    let parent_id = plan["parent_topic"]["topic_id"].as_str().unwrap();
    assert_eq!(parent_id, "m7-book");
    let chapters = plan["chapter_topics"].as_array().unwrap();
    assert_eq!(chapters.len(), 3);
    let mut chapter_ids = Vec::new();
    for chapter in chapters {
        let id = chapter["topic_id"].as_str().unwrap();
        assert_ne!(id, parent_id);
        assert!(id.starts_with("m7-book-ch"));
        assert_eq!(chapter["parent_topic"], parent_id);
        assert!(!chapter["is_book_container"].as_bool().unwrap_or(false));
        chapter_ids.push(id.to_owned());
    }
    assert_eq!(
        chapter_ids.len(),
        chapter_ids
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    );

    let topics = run_cli(tmp.path(), &["--embedded", "topics"]);
    assert!(topics.status.success());
    let topics_text = String::from_utf8_lossy(&topics.stdout);
    assert!(topics_text.contains("[book, 3 chapters]"), "{topics_text}");
    assert!(topics_text.contains("Not started"), "{topics_text}");
    assert!(!topics_text.contains("0 skills"), "{topics_text}");

    let container_start = run_cli(tmp.path(), &["--embedded", "--mock", "start", "M7 Book"]);
    assert!(
        !container_start.status.success(),
        "starting the book container must fail"
    );
    let stderr = String::from_utf8_lossy(&container_start.stderr);
    assert!(
        stderr.contains("book container"),
        "unexpected error: {stderr}"
    );
    assert!(
        stderr.contains("Chapter 2: Beta"),
        "error must list child chapters: {stderr}"
    );

    let chapter_two = chapter_ids[1].clone();
    let mut session =
        JsonSession::spawn(tmp.path(), &["start", "--topic-id", chapter_two.as_str()]);
    assert_eq!(
        session
            .first
            .view
            .header
            .topic_id
            .as_ref()
            .map(TopicId::as_str),
        Some(chapter_two.as_str()),
        "session must bind the exact child topic id"
    );
    drive_grounded_turn(&mut session);
    session.finish();

    let vault = VaultStore::open(tmp.path()).unwrap();
    let topic = vault.load_topic(&topic_id(&chapter_two)).unwrap();
    assert_eq!(
        topic.parent_topic.as_ref().map(TopicId::as_str),
        Some("m7-book")
    );
    assert_eq!(topic.sources, vec![source_id.clone()]);
    assert!(!topic.subskills.is_empty(), "chapter must map subskills");
    let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    let sections = index.list_source_sections(&source_id).unwrap();
    let chapter = chapter_section(&sections, "Chapter 2: Beta");
    for subskill_id in &topic.subskills {
        let subskill = vault.load_subskill(subskill_id).unwrap();
        assert!(
            !subskill.source_anchors.is_empty(),
            "subskill {subskill_id} has no verified anchors"
        );
        let loaded = index
            .load_verified_chunks(&subskill.source_anchors)
            .unwrap();
        assert_eq!(loaded.len(), subskill.source_anchors.len());
        for anchor in &subskill.source_anchors {
            assert_eq!(anchor.source_id, source_id);
            assert!(!anchor.content_hash.is_empty());
            assert!(
                anchor.chunk_index >= chapter.chunk_start
                    && anchor.chunk_index <= chapter.chunk_end,
                "anchor {} outside Chapter 2 span {}..={}",
                anchor.chunk_index,
                chapter.chunk_start,
                chapter.chunk_end
            );
        }
    }

    let stored = vault.load_source(&source_id).unwrap();
    assert!(stored.topics.contains(&topic_id(&chapter_two)));
}

#[test]
fn exact_pages_subrange_scopes_curriculum_and_tutor() {
    let tmp = TempDir::new().unwrap();
    let pages: Vec<String> = (1..=15)
        .map(|page| match page {
            1 => "page_one_marker alpha only".to_owned(),
            3 => "page_three_marker beta selected".to_owned(),
            4 => "page_four_marker gamma selected".to_owned(),
            10 => "page_ten_marker delta excluded".to_owned(),
            _ => format!("filler text on page {page}"),
        })
        .collect();
    let refs: Vec<&str> = pages.iter().map(String::as_str).collect();
    let pdf = tmp.path().join("fallback.pdf");
    fs::write(&pdf, build_pdf(&refs)).unwrap();

    let ingested = run_cli_ok(
        tmp.path(),
        &[
            "--embedded",
            "--json",
            "ingest",
            pdf.to_str().unwrap(),
            "--embedder",
            "hash",
        ],
    );
    let source_id = SourceId::new(ingested["source"]["source_id"].as_str().unwrap()).unwrap();

    let outline = run_cli_ok(
        tmp.path(),
        &[
            "--embedded",
            "--json",
            "sources",
            "outline",
            source_id.as_str(),
        ],
    );
    let sections = outline["sections"].as_array().unwrap();
    assert_eq!(
        sections.len(),
        2,
        "15 pages must fall back to 12-page windows"
    );
    assert_eq!(sections[0]["title"], "Pages 1-12");
    assert_eq!(sections[1]["title"], "Pages 13-15");

    let mut session = JsonSession::spawn(
        tmp.path(),
        &[
            "start",
            "Pages Three Four",
            "--source",
            source_id.as_str(),
            "--pages",
            "3-4",
        ],
    );
    drive_grounded_turn(&mut session);
    session.finish();

    let vault = VaultStore::open(tmp.path()).unwrap();
    let topic = vault.load_topic(&topic_id("pages-three-four")).unwrap();
    assert_eq!(topic.source_scopes.len(), 1);
    let scope = &topic.source_scopes[0];
    assert_eq!(scope.source_id, source_id);
    assert_eq!(scope.page_start, Some(3));
    assert_eq!(scope.page_end, Some(4));
    assert!(scope.section_indices.is_empty());
    assert_eq!(
        scope.source_content_hash,
        vault.load_source(&source_id).unwrap().content_hash
    );
    assert!(!topic.subskills.is_empty());

    let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    let page_by_chunk: BTreeMap<u32, u32> = index
        .list_source_chunks(&source_id, usize::MAX)
        .unwrap()
        .into_iter()
        .filter_map(|chunk| chunk.page.map(|page| (chunk.chunk_index, page)))
        .collect();
    for subskill_id in &topic.subskills {
        let subskill = vault.load_subskill(subskill_id).unwrap();
        assert!(
            !subskill.source_anchors.is_empty(),
            "subskill {subskill_id} has no anchored pages"
        );
        for anchor in &subskill.source_anchors {
            let page = page_by_chunk.get(&anchor.chunk_index).copied().unwrap();
            assert!(
                (3..=4).contains(&page),
                "anchor {} cites page {page}, outside 3-4",
                anchor.chunk_index
            );
        }
        let chunks = index
            .load_verified_chunks(&subskill.source_anchors)
            .unwrap();
        for chunk in chunks {
            assert!(!chunk.content.contains("page_one_marker"));
            assert!(!chunk.content.contains("page_ten_marker"));
        }
    }
}

#[test]
fn delete_sqlite_index_and_rebuild_preserves_book_grounding() {
    let tmp = TempDir::new().unwrap();
    let pdf = tmp.path().join("book.pdf");
    fs::write(&pdf, build_book_pdf()).unwrap();
    let ingested = run_cli_ok(
        tmp.path(),
        &[
            "--embedded",
            "--json",
            "ingest",
            pdf.to_str().unwrap(),
            "--embedder",
            "hash",
        ],
    );
    let source_id = SourceId::new(ingested["source"]["source_id"].as_str().unwrap()).unwrap();
    let plan = run_cli_ok(
        tmp.path(),
        &[
            "--embedded",
            "--json",
            "book",
            "plan",
            source_id.as_str(),
            "--title",
            "Rebuild Book",
        ],
    );
    let chapter_id = plan["chapter_topics"][0]["topic_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let mut first = JsonSession::spawn(tmp.path(), &["start", "--topic-id", chapter_id.as_str()]);
    drive_grounded_turn(&mut first);
    first.finish();

    let vault = VaultStore::open(tmp.path()).unwrap();
    let mapped = vault.load_topic(&topic_id(&chapter_id)).unwrap();
    let subskill_id = mapped.subskills[0].clone();
    let anchors_before = vault.load_subskill(&subskill_id).unwrap().source_anchors;
    assert!(!anchors_before.is_empty());
    delete_index(&vault);

    let rebuilt = run_cli_ok(
        tmp.path(),
        &["--json", "vault", "rebuild", "--embedder", "hash"],
    );
    assert!(rebuilt["sources"].as_u64().unwrap() >= 1);
    assert!(rebuilt["vectors"].as_u64().unwrap() >= 3);

    let outline = run_cli_ok(
        tmp.path(),
        &[
            "--embedded",
            "--json",
            "sources",
            "outline",
            source_id.as_str(),
        ],
    );
    assert_eq!(outline["sections"].as_array().unwrap().len(), 3);
    let topics = run_cli(tmp.path(), &["--embedded", "topics"]);
    assert!(topics.status.success());
    assert!(
        String::from_utf8_lossy(&topics.stdout).contains("Rebuild Book"),
        "topics after rebuild: {}",
        String::from_utf8_lossy(&topics.stdout)
    );

    let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    let sections = index.list_source_sections(&source_id).unwrap();
    assert_eq!(sections.len(), 3);
    let chunks = index.list_source_chunks(&source_id, usize::MAX).unwrap();
    assert!(!chunks.is_empty());
    assert!(
        chunks.iter().all(|chunk| chunk.section_index.is_some()),
        "chunk section indexes did not survive the rebuild"
    );
    let anchors = index.subskill_source_anchors(&subskill_id).unwrap();
    assert_eq!(anchors, anchors_before);
    index.load_verified_chunks(&anchors).unwrap();

    let mut second = JsonSession::spawn(tmp.path(), &["start", "--topic-id", chapter_id.as_str()]);
    drive_grounded_turn(&mut second);
    second.finish();

    let after = vault.load_subskill(&subskill_id).unwrap();
    assert!(after.fsrs.last_reviewed.is_some());
}
