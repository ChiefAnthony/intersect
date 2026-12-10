use std::fs;

use intersect_domain::{SourceId, SourceKind};
use intersect_memory::chunk_source_path;
use tempfile::TempDir;

fn sid(raw: &str) -> SourceId {
    SourceId::new(raw).unwrap()
}

fn prose_folder(tmp: &TempDir) -> std::path::PathBuf {
    let root = tmp.path().join("notes");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("a.md"), "# Alpha\n\nMarkdown note about Raft.\n").unwrap();
    fs::write(
        root.join("b.txt"),
        "Plain note paragraph one.\n\nParagraph two.\n",
    )
    .unwrap();
    fs::write(
        root.join("c.html"),
        r#"<!DOCTYPE html>
<html><head><title>Saved post</title><style>.x { color: red; }</style></head>
<body><nav>Home | About</nav>
<h1>Blog Post</h1>
<p>Saved post body &amp; more.</p>
<script>alert('tracking');</script>
</body></html>"#,
    )
    .unwrap();
    fs::write(root.join("d.pdf"), b"%PDF-1.4 not a real pdf").unwrap();
    fs::write(root.join("e.bin"), [0u8, 1, 2, 3]).unwrap();
    fs::write(root.join("f.txt"), "x".repeat(600 * 1024)).unwrap();
    root
}

#[test]
fn prose_folder_ingests_as_markdown_with_html_stripped_and_skips_reported() {
    let tmp = TempDir::new().unwrap();
    let root = prose_folder(&tmp);

    let chunked = chunk_source_path(&sid("src-notes"), &root).unwrap();

    assert_eq!(chunked.kind, SourceKind::Markdown);
    assert!(!chunked.chunks.is_empty());
    let all = chunked
        .chunks
        .iter()
        .map(|chunk| chunk.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!all.contains('<'), "html tags leaked into chunks: {all}");
    assert!(
        !all.contains("alert("),
        "script text leaked into chunks: {all}"
    );
    assert!(
        !all.contains("Home | About"),
        "nav text leaked into chunks: {all}"
    );
    assert!(
        !all.contains("color: red"),
        "style text leaked into chunks: {all}"
    );
    assert!(all.contains("Saved post body & more."), "entities: {all}");
    assert!(all.contains("Plain note paragraph one."), "txt: {all}");
    assert!(
        chunked
            .chunks
            .iter()
            .any(|chunk| chunk.heading.as_deref() == Some("Blog Post")),
        "html heading should become a section title: {all}"
    );

    for expected in ["d.pdf", "e.bin", "f.txt"] {
        assert!(
            chunked.skipped.iter().any(|entry| entry.contains(expected)),
            "{expected} should be reported as skipped: {:?}",
            chunked.skipped
        );
    }
}

#[test]
fn single_text_file_chunks_as_prose() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("notes.txt");
    fs::write(&path, "First paragraph.\n\nSecond paragraph.\n").unwrap();

    let chunked = chunk_source_path(&sid("src-notes"), &path).unwrap();

    assert_eq!(chunked.kind, SourceKind::Markdown);
    assert_eq!(chunked.sections.len(), 1);
    assert_eq!(chunked.sections[0].title, "notes.txt");
    assert!(chunked.chunks[0].citation.starts_with("notes.txt:1-"));
}

#[test]
fn code_folder_still_ingests_as_codebase() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("repo");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
    fs::write(root.join("notes.md"), "# Readme\nbody\n").unwrap();

    let chunked = chunk_source_path(&sid("src-repo"), &root).unwrap();

    assert_eq!(chunked.kind, SourceKind::Codebase);
}
