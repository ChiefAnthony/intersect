use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use chrono::{DateTime, TimeZone, Utc};
use intersect_domain::{
    HASH_EMBEDDING_DIMS, MappedCurriculum, MasteryLevel, ProposedSubskill, SourceChunkRef,
    SourceId, SourceKind, SourceRecord, SourceScope, Subskill, SubskillId, Topic, TopicId,
    hash_embed,
};
use intersect_memory::{
    ChunkedSource, IndexError, PdfExtractorMode, SqliteIndex, VaultConfig, VaultStore,
    chunk_source_path, chunk_source_path_with_mode, parse_pdftotext_pages,
};
use pdf_extract::content::{Content, Operation};
use pdf_extract::{Dictionary, Document, Object, ObjectId, Stream, dictionary};
use tempfile::TempDir;

fn sid(raw: &str) -> SourceId {
    SourceId::new(raw).unwrap()
}

fn tid(raw: &str) -> TopicId {
    TopicId::new(raw).unwrap()
}

fn skid(raw: &str) -> SubskillId {
    SubskillId::new(raw).unwrap()
}

fn at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap()
}

fn hash_config() -> VaultConfig {
    let mut config = VaultConfig::default();
    config.embeddings.provider = "hash".into();
    config.embeddings.model = "hash".into();
    config.embeddings.dimensions = HASH_EMBEDDING_DIMS;
    config
}

fn page_stream(text: &str) -> Stream {
    let content = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), 12.into()]),
            Operation::new("Td", vec![72.into(), 720.into()]),
            Operation::new("Tj", vec![Object::string_literal(text.as_bytes().to_vec())]),
            Operation::new("ET", vec![]),
        ],
    };
    Stream::new(dictionary! {}, content.encode().unwrap())
}

fn push_page(
    doc: &mut Document,
    pages_id: ObjectId,
    resources_id: ObjectId,
    text: &str,
) -> ObjectId {
    let content_id = doc.add_object(page_stream(text));
    doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => resources_id,
        "Contents" => content_id,
    })
}

fn build_pdf(pages: &[&str]) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });
    let mut kids = Vec::new();
    for text in pages {
        kids.push(Object::from(push_page(
            &mut doc,
            pages_id,
            resources_id,
            text,
        )));
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => pages.len() as i64,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

fn dest_array(page: ObjectId) -> Object {
    Object::Array(vec![
        page.into(),
        Object::Name(b"XYZ".to_vec()),
        0.into(),
        792.into(),
        0.into(),
    ])
}

fn add_item(doc: &mut Document, parent: ObjectId, title: &str, extra: Dictionary) -> ObjectId {
    let id = doc.new_object_id();
    let mut dict = dictionary! {
        "Title" => Object::string_literal(title.as_bytes().to_vec()),
        "Parent" => parent,
    };
    for (key, value) in extra.iter() {
        dict.set(key.clone(), value.clone());
    }
    doc.objects.insert(id, Object::Dictionary(dict));
    id
}

fn set_ref(doc: &mut Document, id: ObjectId, key: &str, value: ObjectId) {
    doc.get_dictionary_mut(id)
        .unwrap()
        .set(key, Object::from(value));
}

fn set_int(doc: &mut Document, id: ObjectId, key: &str, value: i64) {
    doc.get_dictionary_mut(id)
        .unwrap()
        .set(key, Object::from(value));
}

fn build_outline_pdf() -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });
    let texts = [
        "Part I begins here.",
        "Part I continues here.",
        "Part II begins here.",
        "Part II continues here.",
    ];
    let mut pages = Vec::new();
    for text in texts {
        pages.push(push_page(&mut doc, pages_id, resources_id, text));
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => pages.iter().map(|id| Object::from(*id)).collect::<Vec<_>>(),
            "Count" => pages.len() as i64,
        }),
    );

    let root = doc.new_object_id();
    let part_one = add_item(
        &mut doc,
        root,
        "Part I",
        dictionary! { "Dest" => dest_array(pages[0]) },
    );
    let intro_one = add_item(
        &mut doc,
        part_one,
        "Introduction",
        dictionary! { "Dest" => Object::Name(b"intro".to_vec()) },
    );
    let chapter_one = add_item(
        &mut doc,
        part_one,
        "Chapter 1",
        dictionary! { "Dest" => dest_array(pages[1]) },
    );
    let part_two = add_item(
        &mut doc,
        root,
        "Part II",
        dictionary! {
            "A" => dictionary! {
                "S" => "GoTo",
                "D" => dest_array(pages[2]),
            },
        },
    );
    let intro_two = add_item(
        &mut doc,
        part_two,
        "Introduction",
        dictionary! { "Dest" => Object::string_literal(b"intro2".to_vec()) },
    );
    let chapter_two = add_item(
        &mut doc,
        part_two,
        "Chapter 2",
        dictionary! { "Dest" => dest_array(pages[3]) },
    );

    set_ref(&mut doc, part_one, "First", intro_one);
    set_ref(&mut doc, part_one, "Last", chapter_one);
    set_int(&mut doc, part_one, "Count", 2);
    set_ref(&mut doc, part_two, "First", intro_two);
    set_ref(&mut doc, part_two, "Last", chapter_two);
    set_int(&mut doc, part_two, "Count", 2);
    for (left, right) in [
        (part_one, part_two),
        (intro_one, chapter_one),
        (intro_two, chapter_two),
    ] {
        set_ref(&mut doc, left, "Next", right);
        set_ref(&mut doc, right, "Prev", left);
    }

    doc.objects.insert(
        root,
        Object::Dictionary(dictionary! {
            "Type" => "Outlines",
            "First" => part_one,
            "Last" => part_two,
            "Count" => 6,
        }),
    );

    let names_kid = doc.add_object(dictionary! {
        "Names" => Object::Array(vec![
            Object::string_literal(b"intro".to_vec()),
            dest_array(pages[0]),
        ]),
    });
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "Outlines" => root,
        "Dests" => dictionary! {
            "intro2" => dictionary! { "D" => dest_array(pages[2]) },
        },
        "Names" => dictionary! {
            "Dests" => dictionary! {
                "Kids" => Object::Array(vec![names_kid.into()]),
            },
        },
    });
    doc.trailer.set("Root", catalog_id);

    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

fn build_blank_chapter_pdf() -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });
    let texts = ["Chapter one body.", "", "Chapter three body."];
    let mut pages = Vec::new();
    for text in texts {
        pages.push(push_page(&mut doc, pages_id, resources_id, text));
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => pages.iter().map(|id| Object::from(*id)).collect::<Vec<_>>(),
            "Count" => pages.len() as i64,
        }),
    );
    let root = doc.new_object_id();
    let first = add_item(
        &mut doc,
        root,
        "Chapter 1",
        dictionary! { "Dest" => dest_array(pages[0]) },
    );
    let blank = add_item(
        &mut doc,
        root,
        "Blank Chapter",
        dictionary! { "Dest" => dest_array(pages[1]) },
    );
    let third = add_item(
        &mut doc,
        root,
        "Chapter 3",
        dictionary! { "Dest" => dest_array(pages[2]) },
    );
    set_ref(&mut doc, first, "Next", blank);
    set_ref(&mut doc, blank, "Prev", first);
    set_ref(&mut doc, blank, "Next", third);
    set_ref(&mut doc, third, "Prev", blank);
    doc.objects.insert(
        root,
        Object::Dictionary(dictionary! {
            "Type" => "Outlines",
            "First" => first,
            "Last" => third,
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

fn integer_dest(index: i64) -> Object {
    Object::Array(vec![Object::Integer(index), Object::Name(b"Fit".to_vec())])
}

fn build_integer_dest_and_structural_pdf() -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });
    let pages = [
        push_page(&mut doc, pages_id, resources_id, "page one body"),
        push_page(&mut doc, pages_id, resources_id, "page two body"),
    ];
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => pages.iter().map(|id| Object::from(*id)).collect::<Vec<_>>(),
            "Count" => pages.len() as i64,
        }),
    );
    let root = doc.new_object_id();
    let zero = add_item(
        &mut doc,
        root,
        "Zero Page",
        dictionary! { "Dest" => integer_dest(0) },
    );
    let one = add_item(
        &mut doc,
        root,
        "One Page",
        dictionary! { "Dest" => integer_dest(1) },
    );
    let part = add_item(&mut doc, root, "Part A", dictionary! {});
    let child = add_item(
        &mut doc,
        part,
        "Child B",
        dictionary! { "Dest" => dest_array(pages[1]) },
    );
    set_ref(&mut doc, part, "First", child);
    set_ref(&mut doc, part, "Last", child);
    set_int(&mut doc, part, "Count", 1);
    set_ref(&mut doc, zero, "Next", one);
    set_ref(&mut doc, one, "Prev", zero);
    set_ref(&mut doc, one, "Next", part);
    set_ref(&mut doc, part, "Prev", one);
    doc.objects.insert(
        root,
        Object::Dictionary(dictionary! {
            "Type" => "Outlines",
            "First" => zero,
            "Last" => part,
            "Count" => 4,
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

fn delete_index_files(vault: &VaultStore) {
    for suffix in ["", "-wal", "-shm"] {
        let mut path = vault.index_path().into_os_string();
        path.push(suffix);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("cannot remove index file: {error}"),
        }
    }
}

fn anchor_from(chunk: &intersect_domain::SourceChunk) -> SourceChunkRef {
    SourceChunkRef {
        source_id: chunk.source_id.clone(),
        chunk_index: chunk.chunk_index,
        citation: chunk.citation.clone(),
        content_hash: chunk.content_hash.clone(),
    }
}

fn chunked_pdf(pages: &[&str]) -> (TempDir, ChunkedSource) {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("book.pdf");
    fs::write(&path, build_pdf(pages)).unwrap();
    let chunked = chunk_source_path(&sid("src-book"), &path).unwrap();
    (tmp, chunked)
}

fn record_for(chunked: &ChunkedSource, path: &Path) -> SourceRecord {
    SourceRecord {
        id: sid("src-book"),
        title: chunked.title.clone(),
        kind: chunked.kind,
        origin_path: path.to_string_lossy().into_owned(),
        content_hash: chunked.content_hash.clone(),
        ingested_at: at(),
        chunk_count: chunked.chunks.len(),
        topics: Vec::new(),
        summary_markdown: chunked.outline_markdown.clone(),
        detected_language: Default::default(),
    }
}

fn source_scope(hash: &str) -> SourceScope {
    SourceScope {
        source_id: sid("src-book"),
        source_content_hash: hash.into(),
        section_indices: Vec::new(),
        page_start: None,
        page_end: None,
    }
}

fn anchor(chunk_index: u32, content_hash: &str) -> SourceChunkRef {
    SourceChunkRef {
        source_id: sid("src-book"),
        chunk_index,
        citation: format!("book.pdf p.{}", chunk_index + 1),
        content_hash: content_hash.into(),
    }
}

fn proposed(id: &str, resolved_anchors: Vec<SourceChunkRef>) -> ProposedSubskill {
    ProposedSubskill {
        id: skid(id),
        title: id.replace('-', " "),
        prerequisites: Vec::new(),
        prerequisite_weights: BTreeMap::new(),
        initial_notes: String::new(),
        source_anchors: Vec::new(),
        resolved_anchors,
    }
}

fn curriculum(
    topic_id: &str,
    subskill_id: &str,
    scopes: Vec<SourceScope>,
    parent_topic: Option<TopicId>,
    resolved_anchors: Vec<SourceChunkRef>,
) -> MappedCurriculum {
    MappedCurriculum {
        topic_id: tid(topic_id),
        title: topic_id.replace('-', " "),
        subskills: vec![proposed(subskill_id, resolved_anchors)],
        overview_markdown: String::new(),
        sources: Vec::new(),
        source_scopes: scopes,
        parent_topic,
    }
}

#[test]
fn pdf_outline_preserves_duplicate_titles_and_resolves_destinations() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("book.pdf");
    fs::write(&path, build_outline_pdf()).unwrap();

    let chunked = chunk_source_path(&sid("src-book"), &path).unwrap();
    assert_eq!(chunked.kind, SourceKind::Pdf);
    assert_eq!(chunked.sections.len(), 6, "{:#?}", chunked.sections);

    let titles: Vec<&str> = chunked
        .sections
        .iter()
        .map(|section| section.title.as_str())
        .collect();
    assert_eq!(
        titles,
        vec![
            "Part I",
            "Introduction",
            "Chapter 1",
            "Part II",
            "Introduction",
            "Chapter 2"
        ]
    );
    let levels: Vec<u8> = chunked
        .sections
        .iter()
        .map(|section| section.level)
        .collect();
    assert_eq!(levels, vec![1, 2, 2, 1, 2, 2]);
    let starts: Vec<Option<u32>> = chunked
        .sections
        .iter()
        .map(|section| section.page_start)
        .collect();
    assert_eq!(
        starts,
        vec![Some(1), Some(1), Some(2), Some(3), Some(3), Some(4)]
    );
    let ends: Vec<Option<u32>> = chunked
        .sections
        .iter()
        .map(|section| section.page_end)
        .collect();
    assert_eq!(
        ends,
        vec![Some(2), Some(1), Some(2), Some(4), Some(3), Some(4)]
    );

    for section in &chunked.sections {
        assert!(
            section.chunk_start <= section.chunk_end,
            "empty span: {section:?}"
        );
        assert!(
            section.chunk_end < chunked.chunks.len() as u32,
            "span past chunks: {section:?}"
        );
    }
    assert_eq!(chunked.chunks.len(), 4);
    for chunk in &chunked.chunks {
        let section_index = chunk.section_index.expect("section stamped");
        let section = &chunked.sections[section_index as usize];
        assert_eq!(chunk.heading.as_deref(), Some(section.title.as_str()));
    }
}

#[test]
fn pdf_without_outline_detects_chapter_headings() {
    let (_tmp, chunked) = chunked_pdf(&[
        "Chapter 1: Alpha\nAlpha body.",
        "Alpha continues.",
        "Chapter 2: Beta\nBeta body.",
    ]);
    assert_eq!(chunked.sections.len(), 2);
    assert_eq!(chunked.sections[0].title, "Chapter 1: Alpha");
    assert_eq!(chunked.sections[0].page_start, Some(1));
    assert_eq!(chunked.sections[0].page_end, Some(2));
    assert_eq!(chunked.sections[1].title, "Chapter 2: Beta");
    assert_eq!(chunked.sections[1].page_start, Some(3));
    assert_eq!(chunked.sections[1].page_end, Some(3));
}

#[test]
fn pdf_without_outline_detects_numbered_chapters() {
    let (_tmp, chunked) = chunked_pdf(&[
        "1. Introduction\nIntro body.",
        "Still the introduction.",
        "2. Methods\nMethods body.",
    ]);
    assert_eq!(chunked.sections.len(), 2);
    assert_eq!(chunked.sections[0].title, "1. Introduction");
    assert_eq!(chunked.sections[1].title, "2. Methods");
}

#[test]
fn pdf_without_outline_uses_twelve_page_windows() {
    let pages: Vec<String> = (1..=13).map(|page| format!("plain body {page}")).collect();
    let refs: Vec<&str> = pages.iter().map(String::as_str).collect();
    let (_tmp, chunked) = chunked_pdf(&refs);
    assert_eq!(chunked.sections.len(), 2);
    assert_eq!(chunked.sections[0].title, "Pages 1-12");
    assert_eq!(chunked.sections[0].page_start, Some(1));
    assert_eq!(chunked.sections[0].page_end, Some(12));
    assert_eq!(chunked.sections[1].title, "Pages 13-13");
    assert_eq!(chunked.sections[1].page_start, Some(13));
    assert_eq!(chunked.sections[1].page_end, Some(13));
}

/// Builds a synthetic book whose printed page numbers trail the PDF page numbers by `offset`.
/// `toc` pages come first, then body pages. `headings` maps a PDF page to its heading line.
fn toc_book(total: usize, toc: &[(usize, &str)], headings: &[(usize, &str)]) -> Vec<String> {
    let mut pages: Vec<String> = (1..=total)
        .map(|page| format!("Body text of leaf {page} with no heading."))
        .collect();
    for (page, text) in toc {
        pages[page - 1] = (*text).to_owned();
    }
    for (page, heading) in headings {
        pages[page - 1] = format!("{heading}\n\nBody text of leaf {page}.");
    }
    pages
}

fn chunked_pages(pages: &[String]) -> (TempDir, ChunkedSource) {
    let refs: Vec<&str> = pages.iter().map(String::as_str).collect();
    chunked_pdf(&refs)
}

fn default_chapters(chunked: &ChunkedSource) -> Vec<(String, u32, u32)> {
    intersect_domain::plan_book_chapters(&chunked.sections, &[])
        .into_iter()
        .map(|chapter| {
            (
                chapter.root_section.title.clone(),
                chapter.page_start.unwrap(),
                chapter.page_end.unwrap(),
            )
        })
        .collect()
}

#[test]
fn pdf_without_outline_plans_chapters_from_offset_printed_toc() {
    // Printed page numbers are two behind the PDF pages. Chapter-opening pages carry no title.
    let pages = toc_book(
        30,
        &[
            (
                2,
                "Innehåll\n\n1.  Alfa ting  5\n\nInledande aktivitet: Start  6\n\n1.1  Första  delen  7\n\nSammanfattning  1  9\n\n1.2  Andra delen  10",
            ),
            (
                3,
                "2.  Beta saker  12\n\n2.1  Tredje delen  13\n\nSammanfattning  2  15\n\n2.2  Fjärde delen  16\n\nRepetitionsuppgifter  20\n\nSvar,  ledtrådar och lösningar  24\n\nRegister  28",
            ),
        ],
        &[
            (9, "1.1  Första delen"),
            (12, "1.2  Andra  delen"),
            (15, "2.1  Tredje delen"),
            (18, "2.2  Fjärde delen"),
            (22, "REPETITIONSUPPGIFTER"),
        ],
    );
    let (_tmp, chunked) = chunked_pages(&pages);
    assert_eq!(
        default_chapters(&chunked),
        vec![
            ("Alfa ting".to_owned(), 7, 13),
            ("Beta saker".to_owned(), 14, 21),
        ]
    );
    let titles: Vec<&str> = chunked.sections.iter().map(|s| s.title.as_str()).collect();
    assert!(
        titles
            .iter()
            .all(|title| !title.chars().last().unwrap().is_ascii_digit()),
        "{titles:?}"
    );
    assert!(titles.contains(&"Register"), "{titles:?}");
    for section in &chunked.sections {
        assert!(
            section.page_start.unwrap() > 3 || section.title == "Innehåll",
            "TOC page became a section: {section:?}"
        );
    }
}

#[test]
fn pdf_without_outline_plans_chapters_from_english_contents() {
    let pages = toc_book(
        40,
        &[
            (
                3,
                "Contents\n\nChapter 1  Foundations .......... 1\n\n1.1  Basics .......... 2\n\n1.2  Limits .......... 8\n\nChapter 2  Structures .......... 15\n\n2.1  Lists .......... 16",
            ),
            (
                4,
                "2.2  Trees .......... 22\n\nChapter 3  Algorithms .......... 30\n\n3.1  Sorting .......... 31\n\nBibliography .......... 34\n\nIndex .......... 36",
            ),
        ],
        &[
            (6, "1.1  Basics"),
            (12, "1.2  Limits"),
            (20, "2.1  Lists"),
            (26, "2.2  Trees"),
            (35, "3.1  Sorting"),
        ],
    );
    let (_tmp, chunked) = chunked_pages(&pages);
    assert_eq!(
        default_chapters(&chunked),
        vec![
            ("Foundations".to_owned(), 5, 18),
            ("Structures".to_owned(), 19, 33),
            ("Algorithms".to_owned(), 34, 37),
        ]
    );
}

#[test]
fn pdf_with_contents_page_but_unlocatable_offset_keeps_page_windows() {
    // A TOC whose entries never appear in the body cannot be mapped to PDF pages.
    let pages = toc_book(
        13,
        &[(
            2,
            "Contents\n\n1.  Alpha  1\n\n1.1  One  2\n\n1.2  Two  3\n\n2.  Beta  10\n\n2.1  Three  11\n\n2.2  Four  12",
        )],
        &[],
    );
    let (_tmp, chunked) = chunked_pages(&pages);
    let titles: Vec<&str> = chunked.sections.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(titles, vec!["Pages 1-12", "Pages 13-13"]);
}

#[test]
fn markdown_code_and_plain_files_carry_sections() {
    let tmp = TempDir::new().unwrap();
    let notes = tmp.path().join("notes.md");
    fs::write(&notes, "# Alpha\n\nbody\n\n## Beta\n\nmore body\n").unwrap();
    let markdown = chunk_source_path(&sid("src-notes"), &notes).unwrap();
    assert_eq!(markdown.sections.len(), 2);
    assert_eq!(markdown.sections[0].title, "Alpha");
    assert_eq!(markdown.sections[0].level, 1);
    assert_eq!(markdown.sections[1].title, "Beta");
    assert_eq!(markdown.sections[1].level, 2);
    for chunk in &markdown.chunks {
        assert!(chunk.section_index.is_some());
        assert!(chunk.heading.is_some());
    }

    let root = tmp.path().join("repo");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
    fs::write(root.join("README.md"), "# Readme\nbody\n").unwrap();
    let code = chunk_source_path(&sid("src-repo"), &root).unwrap();
    assert_eq!(code.kind, SourceKind::Codebase);
    assert_eq!(code.sections.len(), 2);
    assert_eq!(code.sections[0].title, "README.md");
    assert_eq!(code.sections[1].title, "src/lib.rs");
    for chunk in &code.chunks {
        assert!(chunk.section_index.is_some());
    }

    let plain = tmp.path().join("notes.txt");
    fs::write(&plain, "plain text body\n").unwrap();
    let file = chunk_source_path(&sid("src-plain"), &plain).unwrap();
    assert_eq!(file.sections.len(), 1);
    assert_eq!(file.sections[0].chunk_start, 0);
    assert_eq!(file.sections[0].chunk_end, 0);
}

#[test]
fn parse_pdftotext_preserves_interior_blank_pages() {
    let pages = parse_pdftotext_pages("page one\x0c\x0cpage three\x0c");
    assert_eq!(pages, vec!["page one", "", "page three"]);
    assert_eq!(pages.len(), 3);
    assert_eq!(
        parse_pdftotext_pages("one\x0ctwo"),
        vec!["one", "two"],
        "a missing trailing form feed still yields both pages"
    );
}

#[test]
fn pdftotext_mode_fails_cleanly_when_binary_missing() {
    let available = Command::new("pdftotext").arg("-v").output().is_ok();
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("book.pdf");
    fs::write(&path, build_pdf(&["page one", "page two"])).unwrap();

    if available {
        let chunked =
            chunk_source_path_with_mode(&sid("src-book"), &path, PdfExtractorMode::Pdftotext)
                .unwrap();
        assert_eq!(chunked.chunks.len(), 2);
    } else {
        let error =
            chunk_source_path_with_mode(&sid("src-book"), &path, PdfExtractorMode::Pdftotext)
                .unwrap_err();
        assert!(
            error.to_string().contains("pdftotext"),
            "unexpected error: {error}"
        );
        let auto =
            chunk_source_path_with_mode(&sid("src-book"), &path, PdfExtractorMode::Auto).unwrap();
        assert_eq!(auto.chunks.len(), 2, "Auto must fall back to pure Rust");
    }
}

fn seeded_index() -> (TempDir, VaultStore, ChunkedSource, SqliteIndex) {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    vault.save_config(&hash_config()).unwrap();
    let path = tmp.path().join("book.pdf");
    let pages: Vec<String> = (1..=13)
        .map(|page| format!("unique page {} text", word(page)))
        .collect();
    let refs: Vec<&str> = pages.iter().map(String::as_str).collect();
    fs::write(&path, build_pdf(&refs)).unwrap();
    let chunked = chunk_source_path(&sid("src-book"), &path).unwrap();
    vault.save_source(&record_for(&chunked, &path)).unwrap();
    let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    (tmp, vault, chunked, index)
}

fn seeded_outline_index() -> (TempDir, VaultStore, ChunkedSource, SqliteIndex) {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    vault.save_config(&hash_config()).unwrap();
    let path = tmp.path().join("book.pdf");
    fs::write(&path, build_outline_pdf()).unwrap();
    let chunked = chunk_source_path(&sid("src-book"), &path).unwrap();
    vault.save_source(&record_for(&chunked, &path)).unwrap();
    let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    (tmp, vault, chunked, index)
}

fn word(number: u32) -> &'static str {
    const WORDS: [&str; 13] = [
        "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven",
        "twelve", "thirteen",
    ];
    WORDS[number as usize - 1]
}

#[test]
fn scoped_page_filter_only_returns_the_subrange() {
    let (_tmp, _vault, chunked, index) = seeded_index();
    let sections = index.list_source_sections(&sid("src-book")).unwrap();
    assert_eq!(sections.len(), 2);

    let mut scope = source_scope(&chunked.content_hash);
    scope.page_start = Some(13);
    scope.page_end = Some(13);
    let chunks = index.list_scoped_chunks(&[scope], 100).unwrap();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].page, Some(13));
    assert_eq!(chunks[0].section_index, Some(1));
}

#[test]
fn scoped_sections_intersect_pages_and_sample_evenly() {
    let (_tmp, _vault, chunked, index) = seeded_index();

    let mut scope = source_scope(&chunked.content_hash);
    scope.section_indices = vec![0];
    scope.page_start = Some(11);
    scope.page_end = Some(13);
    let chunks = index.list_scoped_chunks(&[scope], 100).unwrap();
    let pages: Vec<u32> = chunks.iter().filter_map(|chunk| chunk.page).collect();
    assert_eq!(pages, vec![11, 12], "section 0 ends on page 12");

    let mut section_scope = source_scope(&chunked.content_hash);
    section_scope.section_indices = vec![0];
    let sampled = index.list_scoped_chunks(&[section_scope], 4).unwrap();
    let sampled_pages: Vec<u32> = sampled.iter().filter_map(|chunk| chunk.page).collect();
    assert_eq!(sampled_pages, vec![1, 4, 8, 12]);
}

#[test]
fn verify_and_load_fail_closed_on_drift() {
    let (_tmp, _vault, chunked, index) = seeded_index();

    index
        .verify_source_scopes(&[source_scope(&chunked.content_hash)])
        .unwrap();
    let drift = source_scope("stale-revision");
    let error = index.verify_source_scopes(&[drift]).unwrap_err();
    assert!(error.to_string().contains("changed since it was scoped"));

    let good = anchor(0, &chunked.chunks[0].content_hash);
    let loaded = index
        .load_verified_chunks(std::slice::from_ref(&good))
        .unwrap();
    assert_eq!(loaded[0].chunk_index, 0);

    let drifted = anchor(0, "wrong-hash");
    let error = index.load_verified_chunks(&[drifted]).unwrap_err();
    assert!(error.to_string().contains("changed since it was anchored"));

    let missing = anchor(99, "");
    let error = index.load_verified_chunks(&[missing]).unwrap_err();
    assert!(error.to_string().contains("missing from the index"));
}

#[test]
fn scoped_vector_and_fts_search_respect_the_scope() {
    let (_tmp, _vault, chunked, index) = seeded_index();
    let mut scope = source_scope(&chunked.content_hash);
    scope.page_start = Some(13);
    scope.page_end = Some(13);

    let vector = hash_embed("unique page thirteen text", HASH_EMBEDDING_DIMS);
    let hits = index
        .search_source_chunks_vec_scoped(&[scope.clone()], &vector, 5)
        .unwrap();
    assert!(!hits.is_empty());
    assert!(hits.iter().all(|chunk| chunk.page == Some(13)));

    let fts = index
        .search_source_chunks_fts_scoped(&[scope], "thirteen", 5)
        .unwrap();
    assert!(!fts.is_empty());
    assert!(fts.iter().all(|chunk| chunk.page == Some(13)));
}

#[test]
fn rebuild_recovers_sections_chunk_section_index_and_subskill_sources() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    vault.save_config(&hash_config()).unwrap();
    let path = tmp.path().join("book.pdf");
    fs::write(
        &path,
        build_pdf(&[
            "Chapter 1: Alpha\nAlpha body.",
            "Alpha continues.",
            "Chapter 2: Beta\nBeta body.",
        ]),
    )
    .unwrap();
    let chunked = chunk_source_path(&sid("src-book"), &path).unwrap();
    let record = record_for(&chunked, &path);
    vault.save_source(&record).unwrap();

    let reference = anchor(0, &chunked.chunks[0].content_hash);
    let subskill = Subskill {
        id: skid("shared-skill"),
        title: "Shared Skill".into(),
        topics: vec![tid("topic-a")],
        mastery_level: MasteryLevel::UNSEEN,
        target_level: MasteryLevel::INDEPENDENT,
        prerequisites: Vec::new(),
        prerequisite_weights: BTreeMap::new(),
        fsrs: Default::default(),
        evidence_at_current_level: Vec::new(),
        last_applied_events: BTreeMap::new(),
        notes_markdown: String::new(),
        source_anchors: vec![reference.clone()],
    };
    vault.save_subskill(&subskill).unwrap();

    let check = |index: &SqliteIndex| {
        let sections = index.list_source_sections(&sid("src-book")).unwrap();
        assert_eq!(sections.len(), 2);
        let chunks = index.list_source_chunks(&sid("src-book"), 100).unwrap();
        assert!(chunks.iter().all(|chunk| chunk.section_index.is_some()));
        assert_eq!(chunks[0].section_index, Some(0));
        assert_eq!(
            index
                .subskill_source_anchors(&skid("shared-skill"))
                .unwrap(),
            vec![reference.clone()]
        );
        let mut scope = source_scope(&record.content_hash);
        scope.section_indices = vec![1];
        let scoped = index.list_scoped_chunks(&[scope.clone()], 10).unwrap();
        assert!(!scoped.is_empty());
        assert!(scoped.iter().all(|chunk| chunk.page == Some(3)));
        let fts = index
            .search_source_chunks_fts_scoped(&[scope], "Beta", 10)
            .unwrap();
        assert!(!fts.is_empty());
    };

    {
        let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
        check(&index);
    }

    let index_path = vault.index_path();
    for suffix in ["", "-wal", "-shm"] {
        let mut file = index_path.clone().into_os_string();
        file.push(suffix);
        match fs::remove_file(&file) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("cannot remove index: {error}"),
        }
    }
    let rebuilt = SqliteIndex::open_or_rebuild(&vault).unwrap();
    check(&rebuilt);
}

#[test]
fn parent_section_scope_returns_all_child_chunks() {
    let (_tmp, _vault, chunked, index) = seeded_outline_index();
    let mut scope = source_scope(&chunked.content_hash);
    scope.section_indices = vec![0];

    let chunks = index.list_scoped_chunks(&[scope.clone()], 100).unwrap();
    let pages: Vec<u32> = chunks.iter().filter_map(|chunk| chunk.page).collect();
    assert_eq!(
        pages,
        vec![1, 2],
        "Part I must include both child subsection pages"
    );
    assert!(
        chunks
            .iter()
            .all(|chunk| chunk.section_index.is_some_and(|index| index != 0)),
        "chunks carry leaf section indexes, so the parent must match by span"
    );

    let vector = hash_embed("Part I continues here.", HASH_EMBEDDING_DIMS);
    let vector_hits = index
        .search_source_chunks_vec_scoped(&[scope.clone()], &vector, 5)
        .unwrap();
    assert!(!vector_hits.is_empty());
    assert!(
        vector_hits
            .iter()
            .all(|chunk| chunk.page.is_some_and(|page| page <= 2))
    );

    let fts_hits = index
        .search_source_chunks_fts_scoped(&[scope], "Part", 5)
        .unwrap();
    assert_eq!(fts_hits.len(), 2);
    assert!(
        fts_hits
            .iter()
            .all(|chunk| chunk.page.is_some_and(|page| page <= 2))
    );
}

#[test]
fn empty_scopes_return_no_chunks() {
    let (_tmp, _vault, _chunked, index) = seeded_index();
    assert!(index.list_scoped_chunks(&[], 10).unwrap().is_empty());

    let vector = hash_embed("unique page one text", HASH_EMBEDDING_DIMS);
    assert!(
        index
            .search_source_chunks_vec_scoped(&[], &vector, 10)
            .unwrap()
            .is_empty()
    );
    assert!(
        index
            .search_source_chunks_fts_scoped(&[], "unique", 10)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn merge_unions_anchors_and_persists_scopes_and_parent_topic() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let first = anchor(0, "hash-zero");
    let second = anchor(1, "hash-one");
    let mut scope_a = source_scope("book-hash");
    scope_a.section_indices = vec![0];
    let mut scope_b = source_scope("book-hash");
    scope_b.section_indices = vec![1];
    let mut scope_c = source_scope("book-hash");
    scope_c.page_start = Some(3);
    scope_c.page_end = Some(4);
    let parent = tid("systems-book");

    vault
        .merge_mapped_dag(
            &curriculum(
                "topic-a",
                "shared-skill",
                vec![scope_a.clone()],
                Some(parent.clone()),
                vec![first.clone(), first.clone()],
            ),
            MasteryLevel::INDEPENDENT,
        )
        .unwrap();
    let shared = vault.load_subskill(&skid("shared-skill")).unwrap();
    assert_eq!(shared.source_anchors, vec![first.clone()]);
    let topic_a = vault.load_topic(&tid("topic-a")).unwrap();
    assert_eq!(topic_a.parent_topic, Some(parent.clone()));
    assert_eq!(topic_a.source_scopes, vec![scope_a.clone()]);

    vault
        .merge_mapped_dag(
            &curriculum(
                "topic-b",
                "shared-skill",
                vec![scope_b.clone()],
                Some(tid("other-book")),
                vec![first.clone(), second.clone()],
            ),
            MasteryLevel::INDEPENDENT,
        )
        .unwrap();
    let shared = vault.load_subskill(&skid("shared-skill")).unwrap();
    assert_eq!(
        shared.source_anchors,
        vec![first.clone(), second.clone()],
        "second chapter must add its anchors without dropping the first"
    );
    assert_eq!(
        shared.topics,
        vec![tid("topic-a"), tid("topic-b")],
        "shared subskill keeps both memberships"
    );
    let topic_b = vault.load_topic(&tid("topic-b")).unwrap();
    assert_eq!(topic_b.source_scopes, vec![scope_b.clone()]);
    assert_eq!(topic_b.parent_topic, Some(tid("other-book")));

    vault
        .merge_mapped_dag(
            &curriculum(
                "topic-a",
                "shared-skill",
                vec![scope_c.clone()],
                Some(tid("replacement-book")),
                vec![second.clone()],
            ),
            MasteryLevel::INDEPENDENT,
        )
        .unwrap();
    let topic_a = vault.load_topic(&tid("topic-a")).unwrap();
    assert_eq!(topic_a.source_scopes, vec![scope_a, scope_c]);
    assert_eq!(
        topic_a.parent_topic,
        Some(parent),
        "an existing parent is preserved"
    );
    let shared = vault.load_subskill(&skid("shared-skill")).unwrap();
    assert_eq!(shared.source_anchors, vec![first, second]);
}

#[test]
fn frontmatter_round_trips_anchors_and_scopes() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let topic = Topic {
        id: tid("topic-a"),
        title: "Topic A".into(),
        target_level: MasteryLevel::INDEPENDENT,
        subskills: vec![skid("shared-skill")],
        parent_topic: Some(tid("systems-book")),
        sources: vec![sid("src-book")],
        overview_markdown: "# Topic A\n".into(),
        source_scopes: vec![source_scope("book-hash")],
        placement_completed: false,
        study_language: Default::default(),
    };
    vault.save_topic(&topic).unwrap();
    assert_eq!(vault.load_topic(&topic.id).unwrap(), topic);

    let subskill = Subskill {
        id: skid("shared-skill"),
        title: "Shared Skill".into(),
        topics: vec![topic.id.clone()],
        mastery_level: MasteryLevel::DEVELOPING,
        target_level: MasteryLevel::INDEPENDENT,
        prerequisites: Vec::new(),
        prerequisite_weights: BTreeMap::new(),
        fsrs: Default::default(),
        evidence_at_current_level: Vec::new(),
        last_applied_events: BTreeMap::new(),
        notes_markdown: "notes\n".into(),
        source_anchors: vec![anchor(0, "hash-zero")],
    };
    vault.save_subskill(&subskill).unwrap();
    assert_eq!(vault.load_subskill(&subskill.id).unwrap(), subskill);
}

#[test]
fn rebuild_after_offline_origin_edit_fails_closed_on_old_pinned_scope() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    vault.save_config(&hash_config()).unwrap();
    let source_id = sid("src-book");
    let path = tmp.path().join("book.md");
    fs::write(&path, "# Alpha\n\noriginal body\n").unwrap();
    let original = chunk_source_path(&source_id, &path).unwrap();
    vault.save_source(&record_for(&original, &path)).unwrap();
    let old_hash = original.content_hash.clone();
    let old_scope = source_scope(&old_hash);
    {
        let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
        index
            .verify_source_scopes(std::slice::from_ref(&old_scope))
            .unwrap();
    }
    delete_index_files(&vault);

    fs::write(&path, "# Alpha\n\nedited body after ingest\n").unwrap();
    let edited = chunk_source_path(&source_id, &path).unwrap();
    assert_ne!(edited.content_hash, old_hash);
    let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    assert_eq!(
        index.source_content_hash(&source_id).unwrap().as_deref(),
        Some(edited.content_hash.as_str()),
        "rebuild must store the revision it actually indexed"
    );

    let error = index
        .verify_source_scopes(std::slice::from_ref(&old_scope))
        .unwrap_err();
    assert!(
        matches!(error, IndexError::SourceDrift { .. }),
        "unexpected verify error: {error}"
    );
    let error = index.list_scoped_chunks(&[old_scope], 10).unwrap_err();
    assert!(
        matches!(error, IndexError::SourceDrift { .. }),
        "unexpected scoped-list error: {error}"
    );
}

#[test]
fn remap_replaces_drifted_anchor_and_scope_revisions() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    vault.save_config(&hash_config()).unwrap();
    let source_id = sid("src-book");
    let path = tmp.path().join("book.md");
    fs::write(
        &path,
        "# Alpha\n\ncurrent alpha body\n\n# Beta\n\ncurrent beta body\n",
    )
    .unwrap();
    let chunked = chunk_source_path(&source_id, &path).unwrap();
    assert_eq!(chunked.chunks.len(), 2);
    vault.save_source(&record_for(&chunked, &path)).unwrap();
    let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    let current_hash = chunked.content_hash.clone();

    let topic_id = tid("remap-topic");
    let subskill_id = skid("shared-skill");
    let stale_scope = SourceScope {
        source_id: source_id.clone(),
        source_content_hash: "stale-revision".into(),
        section_indices: vec![0],
        page_start: None,
        page_end: None,
    };
    let current_scope = SourceScope {
        source_id: source_id.clone(),
        source_content_hash: current_hash.clone(),
        section_indices: vec![1],
        page_start: None,
        page_end: None,
    };
    vault
        .save_topic(&Topic {
            id: topic_id.clone(),
            title: "Remap Topic".into(),
            target_level: MasteryLevel::INDEPENDENT,
            subskills: vec![subskill_id.clone()],
            parent_topic: None,
            sources: vec![source_id.clone()],
            overview_markdown: String::new(),
            source_scopes: vec![stale_scope.clone(), current_scope.clone()],
            placement_completed: false,
            study_language: Default::default(),
        })
        .unwrap();
    let stale_anchor_zero = anchor(0, "stale-revision");
    let stale_anchor_one = SourceChunkRef {
        citation: "old citation".into(),
        ..anchor(1, "stale-revision")
    };
    vault
        .save_subskill(&Subskill {
            id: subskill_id.clone(),
            title: "Shared Skill".into(),
            topics: vec![topic_id.clone()],
            mastery_level: MasteryLevel::GUIDED,
            target_level: MasteryLevel::INDEPENDENT,
            prerequisites: Vec::new(),
            prerequisite_weights: BTreeMap::new(),
            fsrs: Default::default(),
            evidence_at_current_level: Vec::new(),
            last_applied_events: BTreeMap::new(),
            notes_markdown: String::new(),
            source_anchors: vec![stale_anchor_zero, stale_anchor_one],
        })
        .unwrap();

    let new_anchor_zero = anchor_from(&chunked.chunks[0]);
    let new_anchor_one = anchor_from(&chunked.chunks[1]);
    let remapped_scope = SourceScope {
        source_id: source_id.clone(),
        source_content_hash: current_hash.clone(),
        section_indices: vec![0],
        page_start: None,
        page_end: None,
    };
    let curriculum = MappedCurriculum {
        topic_id: topic_id.clone(),
        title: "Remap Topic".into(),
        subskills: vec![ProposedSubskill {
            id: subskill_id.clone(),
            title: "Shared Skill".into(),
            prerequisites: Vec::new(),
            prerequisite_weights: BTreeMap::new(),
            initial_notes: String::new(),
            source_anchors: Vec::new(),
            resolved_anchors: vec![new_anchor_zero.clone(), new_anchor_one.clone()],
        }],
        overview_markdown: String::new(),
        sources: vec![source_id.clone()],
        source_scopes: vec![remapped_scope.clone()],
        parent_topic: None,
    };
    vault
        .merge_mapped_dag(&curriculum, MasteryLevel::INDEPENDENT)
        .unwrap();

    let topic = vault.load_topic(&topic_id).unwrap();
    assert_eq!(topic.source_scopes.len(), 2);
    assert!(
        topic
            .source_scopes
            .iter()
            .all(|scope| scope.source_content_hash == current_hash),
        "stale scope revision survived: {:#?}",
        topic.source_scopes
    );
    assert!(topic.source_scopes.contains(&remapped_scope));
    assert!(topic.source_scopes.contains(&current_scope));
    assert!(!topic.source_scopes.contains(&stale_scope));
    index.verify_source_scopes(&topic.source_scopes).unwrap();

    let subskill = vault.load_subskill(&subskill_id).unwrap();
    assert_eq!(subskill.source_anchors.len(), 2);
    assert_eq!(
        subskill.source_anchors[0].content_hash,
        new_anchor_zero.content_hash
    );
    assert_eq!(
        subskill.source_anchors[1].content_hash,
        new_anchor_one.content_hash
    );
    assert_eq!(
        subskill.source_anchors[0].citation,
        new_anchor_zero.citation
    );
    assert_eq!(subskill.source_anchors[1].citation, new_anchor_one.citation);
    index
        .load_verified_chunks(&subskill.source_anchors)
        .unwrap();
}

#[test]
fn blank_page_outline_section_yields_empty_chunk_span_and_no_leaked_chunks() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("blank.pdf");
    fs::write(&path, build_blank_chapter_pdf()).unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    vault.save_config(&hash_config()).unwrap();
    let source_id = sid("src-book");
    let chunked = chunk_source_path(&source_id, &path).unwrap();
    assert_eq!(chunked.chunks.len(), 2);
    assert_eq!(chunked.sections.len(), 3);
    let blank = &chunked.sections[1];
    assert_eq!(blank.title, "Blank Chapter");
    assert!(
        blank.chunk_start > blank.chunk_end,
        "blank section must use an empty inverted span: {blank:?}"
    );
    assert_eq!(
        chunked
            .chunks
            .iter()
            .find(|chunk| chunk.page == Some(3))
            .and_then(|chunk| chunk.section_index),
        Some(2),
        "page 3 must stay in Chapter 3"
    );

    vault.save_source(&record_for(&chunked, &path)).unwrap();
    let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    let mut scope = source_scope(&chunked.content_hash);
    scope.section_indices = vec![1];
    let chunks = index.list_scoped_chunks(&[scope], 10).unwrap();
    assert!(
        chunks.is_empty(),
        "blank chapter leaked chunks from a later page: {chunks:#?}"
    );
}

#[test]
fn pdf_outline_handles_zero_based_integer_dests_and_structural_parents() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("integers.pdf");
    fs::write(&path, build_integer_dest_and_structural_pdf()).unwrap();
    let chunked = chunk_source_path(&sid("src-book"), &path).unwrap();
    let by_title = |title: &str| {
        chunked
            .sections
            .iter()
            .find(|section| section.title == title)
            .unwrap_or_else(|| panic!("missing section {title}: {:#?}", chunked.sections))
    };
    assert_eq!(by_title("Zero Page").page_start, Some(1));
    assert_eq!(by_title("One Page").page_start, Some(2));
    let part = by_title("Part A");
    assert_eq!(
        part.page_start,
        Some(2),
        "structural parent must inherit a page"
    );
    assert_eq!(by_title("Child B").page_start, Some(2));
}

#[test]
fn pdf_page_with_empty_cs_operator_and_pdf_doc_encoding_outline_extract_cleanly() {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });

    // Page 1 contains a zero-operand CS operator that panics pdf-extract 0.12.1.
    let p1_content = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 72 720 Td (Page one survives malformed colorspace op) Tj ET\nCS\n".to_vec(),
    ));
    let p1_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => resources_id,
        "Contents" => p1_content,
    });
    let p2_content = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 72 720 Td (Page two stays aligned after page one) Tj ET\n".to_vec(),
    ));
    let p2_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => resources_id,
        "Contents" => p2_content,
    });

    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![p1_id.into(), p2_id.into()],
            "Count" => 2,
        }),
    );

    // PDFDocEncoding: 0x90 is U+2019 RIGHT SINGLE QUOTATION MARK in ISO 32000-1 Annex D.2.
    let outlines_id = doc.new_object_id();
    let item1 = doc.add_object(dictionary! {
        "Title" => Object::string_literal(b"O\x90Reilly Overview".as_slice()),
        "Parent" => outlines_id,
        "Dest" => vec![p1_id.into(), Object::Name(b"Fit".to_vec())],
    });
    let item2 = doc.add_object(dictionary! {
        "Title" => Object::string_literal("Second Chapter"),
        "Parent" => outlines_id,
        "Dest" => vec![p2_id.into(), Object::Name(b"Fit".to_vec())],
    });
    doc.objects
        .get_mut(&item1)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("Next", item2);
    doc.objects.insert(
        outlines_id,
        Object::Dictionary(dictionary! {
            "Type" => "Outlines",
            "First" => item1,
            "Last" => item2,
            "Count" => 2,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "Outlines" => outlines_id,
    });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();

    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("malformed_cs.pdf");
    fs::write(&path, bytes).unwrap();

    let chunked = chunk_source_path(&sid("src-cs"), &path).unwrap();
    assert_eq!(chunked.chunks.len(), 2);
    assert_eq!(chunked.chunks[0].page, Some(1));
    assert!(
        chunked.chunks[0]
            .content
            .contains("Page one survives malformed colorspace op")
    );
    assert_eq!(chunked.chunks[1].page, Some(2));
    assert!(
        chunked.chunks[1]
            .content
            .contains("Page two stays aligned after page one")
    );
    assert_eq!(chunked.sections[0].title, "O\u{2019}Reilly Overview");
    assert_eq!(chunked.sections[1].title, "Second Chapter");
}
