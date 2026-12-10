use std::fs;
use std::path::Path;

use chrono::{DateTime, TimeZone, Utc};
use intersect_domain::{
    HASH_EMBEDDING_DIMS, MappedCurriculum, MasteryLevel, SourceChunk, SourceId, SourceKind,
    SourceRecord, Topic, TopicId, hash_embed,
};
use intersect_memory::watcher::SyncKind;
use intersect_memory::{
    ChunkedSource, SourceError, SqliteIndex, SyncOutcome, VaultError, VaultStore,
    chunk_source_path, format_chunk_excerpt, source_id_for, sync_path,
};
use pdf_extract::content::{Content, Operation};
use pdf_extract::{Document, Object, Stream, dictionary};
use tempfile::TempDir;

fn sid(raw: &str) -> SourceId {
    SourceId::new(raw).unwrap()
}

fn tid(raw: &str) -> TopicId {
    TopicId::new(raw).unwrap()
}

fn at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap()
}

fn hash_config() -> intersect_memory::VaultConfig {
    let mut config = intersect_memory::VaultConfig::default();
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
        let content_id = doc.add_object(page_stream(text));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => resources_id,
            "Contents" => content_id,
        });
        kids.push(page_id.into());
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

fn sample_chunk(source_id: &SourceId, index: u32, citation: &str, content: &str) -> SourceChunk {
    SourceChunk {
        source_id: source_id.clone(),
        chunk_index: index,
        citation: citation.into(),
        file_path: Some("notes.md".into()),
        start_line: Some(1),
        end_line: Some(2),
        page: None,
        heading: None,
        content: content.into(),
        content_hash: format!("{:016x}", index),
        section_index: None,
    }
}

fn test_record(id: &SourceId, origin_path: &Path, chunked: &ChunkedSource) -> SourceRecord {
    SourceRecord {
        id: id.clone(),
        title: chunked.title.clone(),
        kind: chunked.kind,
        origin_path: origin_path.to_string_lossy().into_owned(),
        content_hash: chunked.content_hash.clone(),
        ingested_at: at(),
        chunk_count: chunked.chunks.len(),
        topics: Vec::new(),
        summary_markdown: chunked.outline_markdown.clone(),
        detected_language: Default::default(),
    }
}

#[test]
fn synthetic_two_page_pdf_chunks_with_page_citations() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("raft.pdf");
    fs::write(
        &path,
        build_pdf(&[
            "Raft leader election uses randomized timeouts.",
            "Log replication requires majority quorum agreement.",
        ]),
    )
    .unwrap();

    let chunked = chunk_source_path(&sid("src-raft-pdf"), &path).unwrap();
    assert_eq!(chunked.kind, SourceKind::Pdf);
    assert_eq!(chunked.title, "raft");
    assert_eq!(chunked.chunks.len(), 2);
    assert_eq!(chunked.chunks[0].citation, "raft.pdf p.1");
    assert_eq!(chunked.chunks[0].page, Some(1));
    assert_eq!(chunked.chunks[0].file_path.as_deref(), Some("raft.pdf"));
    assert!(chunked.chunks[0].content.contains("randomized timeouts"));
    assert_eq!(chunked.chunks[1].citation, "raft.pdf p.2");
    assert_eq!(chunked.chunks[1].page, Some(2));
    assert!(chunked.chunks[1].content.contains("majority quorum"));
    assert_eq!(chunked.content_hash.len(), 16);
    assert!(!chunked.chunks[0].content.contains("quorum agreement"));
}

#[test]
fn unreadable_and_zero_text_pdfs_fail_cleanly() {
    let tmp = TempDir::new().unwrap();
    let corrupt = tmp.path().join("broken.pdf");
    fs::write(&corrupt, b"this is not a pdf at all").unwrap();
    assert!(matches!(
        chunk_source_path(&sid("src-broken"), &corrupt),
        Err(SourceError::Pdf { .. })
    ));

    let empty = tmp.path().join("scanned.pdf");
    fs::write(&empty, build_pdf(&[""])).unwrap();
    assert!(matches!(
        chunk_source_path(&sid("src-scanned"), &empty),
        Err(SourceError::NoText(_))
    ));
}

#[test]
fn markdown_headings_yield_heading_citations() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("notes.md");
    fs::write(
        &path,
        "# Alpha\n\nAlpha paragraph about consensus.\n\n## Beta\n\nBeta paragraph about replication.\n",
    )
    .unwrap();

    let chunked = chunk_source_path(&sid("src-notes"), &path).unwrap();
    assert_eq!(chunked.kind, SourceKind::Markdown);
    assert_eq!(chunked.chunks.len(), 2);
    assert_eq!(chunked.chunks[0].citation, "notes.md:1-3 (# Alpha)");
    assert_eq!(chunked.chunks[0].heading.as_deref(), Some("Alpha"));
    assert_eq!(chunked.chunks[0].start_line, Some(1));
    assert_eq!(chunked.chunks[0].end_line, Some(3));
    assert!(chunked.chunks[0].content.contains("consensus"));
    assert_eq!(chunked.chunks[1].citation, "notes.md:5-7 (# Beta)");
    assert_eq!(chunked.chunks[1].start_line, Some(5));
    assert_eq!(
        format_chunk_excerpt(&chunked.chunks[0]),
        chunked.chunks[0].content
    );
}

#[test]
fn codebase_walk_is_sorted_skips_noise_and_fences_excerpts() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("repo");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("target")).unwrap();
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn a() {}\n\npub fn b() {}\n").unwrap();
    fs::write(root.join("notes.md"), "# Heading\nbody\n").unwrap();
    fs::write(root.join("target/skip.rs"), "fn skipped() {}\n").unwrap();
    fs::write(root.join(".git/hidden.rs"), "fn hidden() {}\n").unwrap();
    fs::write(root.join("binary.dat"), [0u8, 1, 2, 3]).unwrap();
    fs::write(root.join("big.rs"), "x".repeat(600 * 1024)).unwrap();

    let chunked = chunk_source_path(&sid("src-repo"), &root).unwrap();
    assert_eq!(chunked.kind, SourceKind::Codebase);
    let citations: Vec<&str> = chunked.chunks.iter().map(|c| c.citation.as_str()).collect();
    assert_eq!(citations, vec!["notes.md:1-2", "src/lib.rs:1-3"]);
    let rust = &chunked.chunks[1];
    assert_eq!(rust.file_path.as_deref(), Some("src/lib.rs"));
    assert_eq!(rust.start_line, Some(1));
    assert_eq!(rust.end_line, Some(3));
    let excerpt = format_chunk_excerpt(rust);
    assert!(excerpt.starts_with("```rust\n"));
    assert!(excerpt.ends_with("\n```"));
    assert!(excerpt.contains("pub fn a() {}"));
}

#[test]
fn single_code_file_uses_file_kind_and_line_citations() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("main.py");
    fs::write(&path, "def run():\n    return 1\n").unwrap();
    let chunked = chunk_source_path(&sid("src-main"), &path).unwrap();
    assert_eq!(chunked.kind, SourceKind::File);
    assert_eq!(chunked.chunks[0].citation, "main.py:1-2");
    assert!(format_chunk_excerpt(&chunked.chunks[0]).starts_with("```python\n"));
}

#[test]
fn source_id_is_deterministic_and_slugged() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("Raft Notes.md");
    fs::write(&path, "# notes\n").unwrap();
    let canonical = fs::canonicalize(&path).unwrap();

    let first = source_id_for(&canonical).unwrap();
    let second = source_id_for(&canonical).unwrap();
    assert_eq!(first, second);
    assert!(
        first.as_str().starts_with("raft-notes-"),
        "{}",
        first.as_str()
    );
    let suffix = first.as_str().rsplit('-').next().unwrap();
    assert_eq!(suffix.len(), 8);
    assert!(
        suffix
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
}

#[test]
fn vault_sources_round_trip_and_missing_source_is_typed() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let record = SourceRecord {
        id: sid("src-raft"),
        title: "Raft notes".into(),
        kind: SourceKind::Markdown,
        origin_path: "/notes/raft.md".into(),
        content_hash: "deadbeefdeadbeef".into(),
        ingested_at: at(),
        chunk_count: 3,
        topics: vec![tid("raft-consensus")],
        summary_markdown: "# Raft notes\n\nLeader election summary.\n".into(),
        detected_language: Default::default(),
    };
    vault.save_source(&record).unwrap();

    assert_eq!(vault.load_source(&record.id).unwrap(), record);
    assert_eq!(vault.list_sources().unwrap(), vec![record.clone()]);
    let raw = fs::read_to_string(vault.source_path(&record.id)).unwrap();
    assert!(raw.contains("[[raft-consensus]]"));
    assert!(raw.contains("Leader election summary."));
    assert!(matches!(
        vault.load_source(&sid("src-missing")),
        Err(VaultError::SourceNotFound(_))
    ));
}

#[test]
fn topic_sources_wikilinks_round_trip_and_merge_non_destructively() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let topic = Topic {
        id: tid("raft-consensus"),
        title: "Raft Consensus".into(),
        target_level: MasteryLevel::INDEPENDENT,
        subskills: vec![],
        parent_topic: None,
        sources: vec![sid("src-a"), sid("src-b")],
        overview_markdown: "# Raft\n".into(),
        source_scopes: Vec::new(),
        placement_completed: false,
        study_language: Default::default(),
    };
    vault.save_topic(&topic).unwrap();
    assert_eq!(vault.load_topic(&topic.id).unwrap(), topic);
    let raw = fs::read_to_string(vault.topic_path(&topic.id)).unwrap();
    assert!(raw.contains("[[src-a]]"));
    assert!(raw.contains("[[src-b]]"));

    let curriculum = MappedCurriculum {
        topic_id: topic.id.clone(),
        title: topic.title.clone(),
        subskills: vec![],
        overview_markdown: "ignored".into(),
        sources: vec![sid("src-b"), sid("src-c")],
        source_scopes: Vec::new(),
        parent_topic: None,
    };
    vault
        .merge_mapped_dag(&curriculum, MasteryLevel::INDEPENDENT)
        .unwrap();
    let merged = vault.load_topic(&topic.id).unwrap();
    assert_eq!(
        merged.sources,
        vec![sid("src-a"), sid("src-b"), sid("src-c")]
    );
}

#[test]
fn linking_a_source_and_topic_updates_both_sides_once() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let record = SourceRecord {
        id: sid("src-link"),
        title: "Linkable".into(),
        kind: SourceKind::File,
        origin_path: "/tmp/link.txt".into(),
        content_hash: "hash".into(),
        ingested_at: at(),
        chunk_count: 0,
        topics: vec![],
        summary_markdown: String::new(),
        detected_language: Default::default(),
    };
    vault.save_source(&record).unwrap();
    let topic = Topic {
        id: tid("linked-topic"),
        title: "Linked".into(),
        target_level: MasteryLevel::INDEPENDENT,
        subskills: vec![],
        parent_topic: None,
        sources: vec![],
        overview_markdown: String::new(),
        source_scopes: Vec::new(),
        placement_completed: false,
        study_language: Default::default(),
    };
    vault.save_topic(&topic).unwrap();

    vault.link_source_topic(&record.id, &topic.id).unwrap();
    vault.link_source_topic(&record.id, &topic.id).unwrap();
    assert_eq!(
        vault.load_source(&record.id).unwrap().topics,
        vec![topic.id.clone()]
    );
    assert_eq!(
        vault.load_topic(&topic.id).unwrap().sources,
        vec![record.id.clone()]
    );
}

#[test]
fn source_index_upsert_search_and_delete() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    vault.save_config(&hash_config()).unwrap();
    let mut index = SqliteIndex::open_or_rebuild(&vault).unwrap();

    let one = sid("src-one");
    let two = sid("src-two");
    let one_chunks = vec![
        sample_chunk(
            &one,
            0,
            "one.md:1-2",
            "raft leader election requires a majority quorum",
        ),
        sample_chunk(&one, 1, "one.md:3-4", "banana bread rising time"),
    ];
    let two_chunks = vec![
        sample_chunk(
            &two,
            0,
            "two.md:1-2",
            "raft log replication requires a majority quorum",
        ),
        sample_chunk(&two, 1, "two.md:3-4", "sourdough starter feeding schedule"),
    ];
    let one_vectors: Vec<Vec<f32>> = one_chunks
        .iter()
        .map(|c| hash_embed(&c.content, HASH_EMBEDDING_DIMS))
        .collect();
    let two_vectors: Vec<Vec<f32>> = two_chunks
        .iter()
        .map(|c| hash_embed(&c.content, HASH_EMBEDDING_DIMS))
        .collect();

    let one_record = SourceRecord {
        id: one.clone(),
        title: "One".into(),
        kind: SourceKind::Markdown,
        origin_path: "/one.md".into(),
        content_hash: "one".into(),
        ingested_at: at(),
        chunk_count: 2,
        topics: vec![],
        summary_markdown: String::new(),
        detected_language: Default::default(),
    };
    let two_record = SourceRecord {
        id: two.clone(),
        title: "Two".into(),
        kind: SourceKind::Markdown,
        origin_path: "/two.md".into(),
        content_hash: "two".into(),
        ingested_at: at(),
        chunk_count: 2,
        topics: vec![],
        summary_markdown: String::new(),
        detected_language: Default::default(),
    };
    index
        .upsert_source_with_chunks(
            &one_record,
            &one_chunks,
            Some(("hash", HASH_EMBEDDING_DIMS, &one_vectors)),
        )
        .unwrap();
    index
        .upsert_source_with_chunks(
            &two_record,
            &two_chunks,
            Some(("hash", HASH_EMBEDDING_DIMS, &two_vectors)),
        )
        .unwrap();

    assert_eq!(index.source_count().unwrap(), 2);
    assert_eq!(index.source_vector_count().unwrap(), 4);
    assert!(index.chunks_missing_embeddings().unwrap().is_empty());
    assert_eq!(index.list_source_chunks(&one, 10).unwrap(), one_chunks);

    let query = hash_embed("raft leader quorum", HASH_EMBEDDING_DIMS);
    let hits = index.search_source_chunks_vec(&query, &[], 2).unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].0.source_id, one);
    assert_eq!(hits[0].0.chunk_index, 0);
    assert!(hits[0].1 <= hits[1].1);

    let filtered = index
        .search_source_chunks_vec(&query, std::slice::from_ref(&two), 5)
        .unwrap();
    assert_eq!(filtered.len(), 2);
    assert!(filtered.iter().all(|(chunk, _)| chunk.source_id == two));
    assert_eq!(filtered[0].0.chunk_index, 0);

    let fts = index.search_source_chunks_fts("banana", &[], 5).unwrap();
    assert_eq!(fts.len(), 1);
    assert_eq!(fts[0].source_id, one);
    let filtered_fts = index
        .search_source_chunks_fts("bread", std::slice::from_ref(&two), 5)
        .unwrap();
    assert!(filtered_fts.is_empty());

    index.delete_source(&one).unwrap();
    assert_eq!(index.source_count().unwrap(), 1);
    assert_eq!(index.source_vector_count().unwrap(), 2);
    assert!(index.list_source_chunks(&one, 10).unwrap().is_empty());
    assert!(
        index
            .search_source_chunks_fts("banana", &[], 5)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn missing_embeddings_are_reported_and_fillable() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    vault.save_config(&hash_config()).unwrap();
    let mut index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    let id = sid("src-missing-vecs");
    let chunks = vec![
        sample_chunk(&id, 0, "a.md:1-2", "first chunk"),
        sample_chunk(&id, 1, "a.md:3-4", "second chunk"),
    ];
    let record = SourceRecord {
        id: id.clone(),
        title: "A".into(),
        kind: SourceKind::Markdown,
        origin_path: "/a.md".into(),
        content_hash: "a".into(),
        ingested_at: at(),
        chunk_count: 2,
        topics: vec![],
        summary_markdown: String::new(),
        detected_language: Default::default(),
    };
    index
        .upsert_source_with_chunks(&record, &chunks, None)
        .unwrap();
    let missing = index.chunks_missing_embeddings().unwrap();
    assert_eq!(missing.len(), 2);
    let pairs: Vec<(i64, Vec<f32>)> = missing
        .iter()
        .map(|(chunk_id, chunk)| (*chunk_id, hash_embed(&chunk.content, HASH_EMBEDDING_DIMS)))
        .collect();
    index
        .upsert_chunk_embeddings("hash", HASH_EMBEDDING_DIMS, &pairs)
        .unwrap();
    assert!(index.chunks_missing_embeddings().unwrap().is_empty());
    assert_eq!(index.source_vector_count().unwrap(), 2);
}

#[test]
fn rebuild_restores_chunk_counts_and_vector_results() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    vault.save_config(&hash_config()).unwrap();
    let origin_dir = tmp.path().join("origin");
    fs::create_dir_all(&origin_dir).unwrap();
    let origin = origin_dir.join("raft.md");
    fs::write(
        &origin,
        "# Leader Election\n\nRaft uses randomized election timeouts to break ties.\n\n# Replication\n\nA leader replicates entries to a majority quorum.\n",
    )
    .unwrap();
    let canonical = fs::canonicalize(&origin).unwrap();
    let id = source_id_for(&canonical).unwrap();
    let chunked = chunk_source_path(&id, &canonical).unwrap();
    let record = test_record(&id, &canonical, &chunked);
    vault.save_source(&record).unwrap();

    let query = hash_embed("randomized election timeouts", HASH_EMBEDDING_DIMS);
    let (chunk_count, vector_count, first_citation) = {
        let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
        assert_eq!(index.source_count().unwrap(), 1);
        assert_eq!(
            index.list_source_chunks(&id, 100).unwrap().len(),
            chunked.chunks.len()
        );
        let hits = index.search_source_chunks_vec(&query, &[], 3).unwrap();
        assert!(!hits.is_empty());
        (
            index.list_source_chunks(&id, 100).unwrap().len(),
            index.source_vector_count().unwrap(),
            hits[0].0.citation.clone(),
        )
    };

    for suffix in ["", "-wal", "-shm"] {
        let mut path = vault.index_path().into_os_string();
        path.push(suffix);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => panic!("failed to delete index file: {err}"),
        }
    }

    let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    assert_eq!(index.source_count().unwrap(), 1);
    assert_eq!(
        index.list_source_chunks(&id, 100).unwrap().len(),
        chunk_count
    );
    assert_eq!(index.source_vector_count().unwrap(), vector_count);
    let hits = index.search_source_chunks_vec(&query, &[], 3).unwrap();
    assert_eq!(hits[0].0.citation, first_citation);
}

#[test]
fn missing_external_origin_does_not_block_rebuild() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let record = SourceRecord {
        id: sid("src-gone"),
        title: "Gone".into(),
        kind: SourceKind::Markdown,
        origin_path: tmp
            .path()
            .join("does-not-exist.md")
            .to_string_lossy()
            .into_owned(),
        content_hash: "gone".into(),
        ingested_at: at(),
        chunk_count: 4,
        topics: vec![],
        summary_markdown: String::new(),
        detected_language: Default::default(),
    };
    vault.save_source(&record).unwrap();

    let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    assert_eq!(index.source_count().unwrap(), 1);
    assert!(index.list_source_chunks(&record.id, 10).unwrap().is_empty());
    assert_eq!(index.source_vector_count().unwrap(), 0);
}

#[test]
fn sync_path_upserts_and_deletes_source_notes() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    vault.save_config(&hash_config()).unwrap();
    let mut index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    let origin = tmp.path().join("sync.md");
    fs::write(&origin, "# Sync\n\nsyncable content\n").unwrap();
    let canonical = fs::canonicalize(&origin).unwrap();
    let id = source_id_for(&canonical).unwrap();
    let chunked = chunk_source_path(&id, &canonical).unwrap();
    let record = test_record(&id, &canonical, &chunked);
    vault.save_source(&record).unwrap();

    let path = vault.source_path(&id);
    assert_eq!(
        sync_path(&vault, &mut index, &path).unwrap(),
        SyncOutcome::Upserted(SyncKind::Source)
    );
    assert_eq!(index.source_count().unwrap(), 1);
    assert_eq!(index.source_vector_count().unwrap(), chunked.chunks.len());

    fs::remove_file(&path).unwrap();
    assert_eq!(
        sync_path(&vault, &mut index, &path).unwrap(),
        SyncOutcome::Deleted(SyncKind::Source)
    );
    assert_eq!(index.source_count().unwrap(), 0);
    assert_eq!(index.source_vector_count().unwrap(), 0);
}

#[test]
fn vec0_stays_on_the_index_connection_only() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    // The index connection can run a KNN query (proves vec0 is loaded there).
    assert!(
        index
            .search_source_chunks_vec(&hash_embed("anything", HASH_EMBEDDING_DIMS), &[], 1)
            .is_ok()
    );

    let sibling = rusqlite::Connection::open_in_memory().unwrap();
    assert!(
        sibling
            .query_row("SELECT vec_version()", [], |row| row.get::<_, String>(0))
            .is_err()
    );
    assert!(
        sibling
            .execute_batch("CREATE VIRTUAL TABLE leak USING vec0(x INTEGER PRIMARY KEY)")
            .is_err()
    );
}

#[test]
fn changing_embedding_dimensions_recreates_the_vector_table() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let mut index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    let id = sid("src-dims");
    let chunks = vec![sample_chunk(&id, 0, "d.md:1-2", "dimension test")];
    let record = SourceRecord {
        id: id.clone(),
        title: "Dims".into(),
        kind: SourceKind::Markdown,
        origin_path: "/d.md".into(),
        content_hash: "d".into(),
        ingested_at: at(),
        chunk_count: 1,
        topics: vec![],
        summary_markdown: String::new(),
        detected_language: Default::default(),
    };
    let eight = vec![vec![0.5f32; 8]];
    index
        .upsert_source_with_chunks(&record, &chunks, Some(("tiny", 8, &eight)))
        .unwrap();
    assert_eq!(index.source_vector_count().unwrap(), 1);

    let four = vec![0.25f32; 4];
    index
        .upsert_chunk_embeddings("tiny-4", 4, &[(1, four.clone())])
        .unwrap();
    assert_eq!(index.source_vector_count().unwrap(), 1);
    let hits = index
        .search_source_chunks_vec(&[0.25f32; 4], &[], 1)
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].0.source_id, id);
}

#[test]
fn metadata_only_source_sync_preserves_vectors_and_updates_topics() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let origin = tmp.path().join("sync-note.md");
    fs::write(&origin, "# Keep\n\nunchanged source text\n").unwrap();
    let canonical = fs::canonicalize(&origin).unwrap();
    let id = source_id_for(&canonical).unwrap();
    let chunked = chunk_source_path(&id, &canonical).unwrap();
    let record = test_record(&id, &canonical, &chunked);
    vault.save_source(&record).unwrap();

    let mut index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    let vector = vec![1.0f32, 0.25, 0.0, 0.0];
    index
        .upsert_source_with_chunks(&record, &chunked.chunks, Some(("cloud-4", 4, &[vector])))
        .unwrap();
    assert_eq!(index.source_vector_count().unwrap(), 1);

    let topic = Topic {
        id: tid("linked-topic"),
        title: "Linked".into(),
        target_level: MasteryLevel::INDEPENDENT,
        subskills: vec![],
        parent_topic: None,
        sources: vec![],
        overview_markdown: String::new(),
        source_scopes: Vec::new(),
        placement_completed: false,
        study_language: Default::default(),
    };
    vault.save_topic(&topic).unwrap();
    // This is the metadata-only rewrite the audit flagged: same content hash, new topic link.
    vault.link_source_topic(&id, &topic.id).unwrap();
    assert_eq!(
        sync_path(&vault, &mut index, &vault.source_path(&id)).unwrap(),
        SyncOutcome::Upserted(SyncKind::Source)
    );

    assert_eq!(
        index.source_vector_count().unwrap(),
        1,
        "a metadata-only source write must not erase vectors"
    );
    assert_eq!(index.source_topics(&id).unwrap(), vec![topic.id.clone()]);
    assert_eq!(
        index.source_content_hash(&id).unwrap().as_deref(),
        Some(record.content_hash.as_str())
    );
    assert_eq!(
        index.list_source_chunks(&id, 100).unwrap().len(),
        chunked.chunks.len()
    );
}
