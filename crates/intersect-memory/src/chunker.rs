//! Deterministic chunking for PDFs, Markdown trees, codebases, and single files.

use std::fs;
use std::path::{Path, PathBuf};

use intersect_domain::{SourceChunk, SourceId, SourceKind};
use thiserror::Error;

use crate::vault::fnv1a64;

const MAX_FILE_BYTES: u64 = 512 * 1024;
const PDF_MAX_CHARS: usize = 1200;
const MARKDOWN_MAX_CHARS: usize = 1400;
const CODE_MAX_CHARS: usize = 1600;
const CODE_MAX_LINES: usize = 60;
const SKIP_DIRS: &[&str] = &[".git", "target", "node_modules", "dist", "build"];

#[derive(Debug, Error)]
pub enum SourceError {
    #[error("io error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("pdf error at {path}: {message}")]
    Pdf { path: PathBuf, message: String },
    #[error("no supported files in {0}")]
    EmptySource(PathBuf),
    #[error("source has no extractable text: {0}")]
    NoText(PathBuf),
    #[error("unsupported source path: {0}")]
    Unsupported(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkedSource {
    pub kind: SourceKind,
    pub title: String,
    pub content_hash: String,
    pub chunks: Vec<SourceChunk>,
    pub outline_markdown: String,
}

/// Chunks a PDF, Markdown file/tree, code tree, or single file into cited source chunks.
pub fn chunk_source_path(source_id: &SourceId, path: &Path) -> Result<ChunkedSource, SourceError> {
    if path.is_file() {
        let title = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("source")
            .to_owned();
        match path.extension().and_then(|e| e.to_str()) {
            Some(ext) if ext.eq_ignore_ascii_case("pdf") => chunk_pdf(source_id, path, title),
            Some(ext) if is_markdown_ext(ext) => chunk_markdown(
                source_id,
                path.parent().unwrap_or(path),
                &[path.to_path_buf()],
                title,
            ),
            _ => chunk_code(
                source_id,
                path.parent().unwrap_or(path),
                &[path.to_path_buf()],
                SourceKind::File,
                title,
            ),
        }
    } else if path.is_dir() {
        let files = collect_files(path)?;
        if files.is_empty() {
            return Err(SourceError::EmptySource(path.to_path_buf()));
        }
        let title = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("source")
            .to_owned();
        if files.iter().all(|file| is_markdown(file)) {
            chunk_markdown(source_id, path, &files, title)
        } else {
            chunk_code(source_id, path, &files, SourceKind::Codebase, title)
        }
    } else {
        Err(SourceError::Unsupported(path.to_path_buf()))
    }
}

fn is_markdown_ext(ext: &str) -> bool {
    ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown")
}

fn is_markdown(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(is_markdown_ext)
}

fn relative_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn read_text(path: &Path) -> Result<String, SourceError> {
    fs::read_to_string(path).map_err(|source| SourceError::Io {
        path: path.to_path_buf(),
        source,
    })
}

#[allow(clippy::too_many_arguments)]
fn chunk(
    source_id: &SourceId,
    chunk_index: &mut u32,
    citation: String,
    file_path: Option<String>,
    start_line: Option<u32>,
    end_line: Option<u32>,
    page: Option<u32>,
    heading: Option<String>,
    content: String,
) -> SourceChunk {
    let content_hash = format!("{:016x}", fnv1a64(content.as_bytes()));
    let chunk = SourceChunk {
        source_id: source_id.clone(),
        chunk_index: *chunk_index,
        citation,
        file_path,
        start_line,
        end_line,
        page,
        heading,
        section_index: None,
        content,
        content_hash,
    };
    *chunk_index += 1;
    chunk
}

fn aggregate_hash(chunks: &[SourceChunk]) -> String {
    let mut ordered: Vec<&SourceChunk> = chunks.iter().collect();
    ordered.sort_by(|a, b| {
        a.citation
            .cmp(&b.citation)
            .then_with(|| a.content.cmp(&b.content))
    });
    let mut bytes = Vec::new();
    for chunk in ordered {
        bytes.extend_from_slice(chunk.citation.as_bytes());
        bytes.push(0);
        bytes.extend_from_slice(chunk.content.as_bytes());
        bytes.push(0);
    }
    format!("{:016x}", fnv1a64(&bytes))
}

fn chunk_pdf(
    source_id: &SourceId,
    path: &Path,
    title: String,
) -> Result<ChunkedSource, SourceError> {
    let pdf_err = |message: String| SourceError::Pdf {
        path: path.to_path_buf(),
        message,
    };
    let bytes = fs::read(path).map_err(|source| SourceError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let document = pdf_extract::Document::load_mem(&bytes)
        .map_err(|e| pdf_err(format!("cannot read document: {e}")))?;
    let expected_pages = document.get_pages().len();
    let pages = pdf_extract::extract_text_from_mem_by_pages(&bytes)
        .map_err(|e| pdf_err(format!("cannot extract text: {e}")))?;
    if pages.len() != expected_pages {
        return Err(pdf_err(format!(
            "extracted {} of {expected_pages} pages",
            pages.len()
        )));
    }
    if expected_pages == 0 {
        return Err(SourceError::NoText(path.to_path_buf()));
    }

    let filename = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("source.pdf")
        .to_owned();
    let mut chunks = Vec::new();
    let mut chunk_index = 0u32;
    let mut has_text = false;
    for (index, page_text) in pages.iter().enumerate() {
        let page = index as u32 + 1;
        if page_text.trim().is_empty() {
            continue;
        }
        has_text = true;
        for piece in split_paragraphs(page_text, PDF_MAX_CHARS) {
            let content = piece.trim().to_owned();
            if content.is_empty() {
                continue;
            }
            chunks.push(chunk(
                source_id,
                &mut chunk_index,
                format!("{filename} p.{page}"),
                Some(filename.clone()),
                None,
                None,
                Some(page),
                None,
                content,
            ));
        }
    }
    if !has_text {
        return Err(SourceError::NoText(path.to_path_buf()));
    }

    let mut outline = format!("# {title}\n\n");
    for chunk in &chunks {
        outline.push_str(&format!(
            "- p.{} ({} chars)\n",
            chunk.page.unwrap_or_default(),
            chunk.content.chars().count()
        ));
    }
    let content_hash = aggregate_hash(&chunks);
    Ok(ChunkedSource {
        kind: SourceKind::Pdf,
        title,
        content_hash,
        chunks,
        outline_markdown: outline,
    })
}

fn chunk_markdown(
    source_id: &SourceId,
    root: &Path,
    files: &[PathBuf],
    title: String,
) -> Result<ChunkedSource, SourceError> {
    let mut chunks = Vec::new();
    let mut chunk_index = 0u32;
    let mut outline = format!("# {title}\n\n");
    for file in files {
        let relative = relative_path(root, file);
        let content = read_text(file)?;
        let lines: Vec<&str> = content.lines().collect();
        outline.push_str(&format!("- {relative}\n"));
        for section in markdown_sections(&lines) {
            if let Some(heading) = &section.heading {
                outline.push_str(&format!("  - {heading}\n"));
            }
            for (start, end) in group_lines(
                &lines,
                section.start,
                section.end,
                usize::MAX,
                MARKDOWN_MAX_CHARS,
            ) {
                let Some((start_line, end_line, text)) = trimmed_lines(&lines, start, end) else {
                    continue;
                };
                let citation = match &section.heading {
                    Some(heading) => {
                        format!("{relative}:{start_line}-{end_line} (# {heading})")
                    }
                    None => format!("{relative}:{start_line}-{end_line}"),
                };
                chunks.push(chunk(
                    source_id,
                    &mut chunk_index,
                    citation,
                    Some(relative.clone()),
                    Some(start_line),
                    Some(end_line),
                    None,
                    section.heading.clone(),
                    text,
                ));
            }
        }
    }
    finish(SourceKind::Markdown, title, chunks, outline)
}

fn chunk_code(
    source_id: &SourceId,
    root: &Path,
    files: &[PathBuf],
    kind: SourceKind,
    title: String,
) -> Result<ChunkedSource, SourceError> {
    let mut chunks = Vec::new();
    let mut chunk_index = 0u32;
    let mut outline = format!("# {title}\n\n");
    for file in files {
        let relative = relative_path(root, file);
        let content = read_text(file)?;
        let lines: Vec<&str> = content.lines().collect();
        outline.push_str(&format!("- {relative}\n"));
        for (start, end) in group_lines(&lines, 0, lines.len(), CODE_MAX_LINES, CODE_MAX_CHARS) {
            let Some((start_line, end_line, text)) = trimmed_lines(&lines, start, end) else {
                continue;
            };
            chunks.push(chunk(
                source_id,
                &mut chunk_index,
                format!("{relative}:{start_line}-{end_line}"),
                Some(relative.clone()),
                Some(start_line),
                Some(end_line),
                None,
                None,
                text,
            ));
        }
    }
    finish(kind, title, chunks, outline)
}

fn finish(
    kind: SourceKind,
    title: String,
    chunks: Vec<SourceChunk>,
    outline_markdown: String,
) -> Result<ChunkedSource, SourceError> {
    let content_hash = aggregate_hash(&chunks);
    Ok(ChunkedSource {
        kind,
        title,
        content_hash,
        chunks,
        outline_markdown,
    })
}

struct MarkdownSection {
    heading: Option<String>,
    start: usize,
    end: usize,
}

fn heading_text(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    let hashes = trimmed.chars().take_while(|c| *c == '#').count();
    if hashes == 0 || hashes > 3 {
        return None;
    }
    let rest = trimmed.get(hashes..)?;
    let text = rest.strip_prefix(' ')?.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_owned())
    }
}

fn markdown_sections(lines: &[&str]) -> Vec<MarkdownSection> {
    let mut sections = Vec::new();
    let mut start = 0usize;
    let mut heading: Option<String> = None;
    let mut in_fence = false;
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if let Some(next_heading) = heading_text(trimmed) {
            if has_text(lines, start, index) {
                sections.push(MarkdownSection {
                    heading: heading.clone(),
                    start,
                    end: index,
                });
            }
            start = index;
            heading = Some(next_heading);
        }
    }
    if has_text(lines, start, lines.len()) {
        sections.push(MarkdownSection {
            heading,
            start,
            end: lines.len(),
        });
    }
    sections
}

fn has_text(lines: &[&str], start: usize, end: usize) -> bool {
    lines[start..end].iter().any(|line| !line.trim().is_empty())
}

/// Groups `lines[start..end]` into ranges, preferring blank-line boundaries.
fn group_lines(
    lines: &[&str],
    start: usize,
    end: usize,
    max_lines: usize,
    max_chars: usize,
) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut range_start = start;
    while range_start < end {
        let mut range_end = range_start;
        let mut chars = 0usize;
        let mut last_break: Option<usize> = None;
        while range_end < end {
            let line_chars = lines[range_end].chars().count() + 1;
            let over_lines = max_lines != usize::MAX && range_end - range_start >= max_lines;
            if range_end > range_start && (chars + line_chars > max_chars || over_lines) {
                break;
            }
            chars += line_chars;
            if lines[range_end].trim().is_empty() {
                last_break = Some(range_end + 1);
            }
            range_end += 1;
        }
        if range_end < end
            && let Some(break_at) = last_break
            && break_at > range_start
            && break_at < range_end
        {
            range_end = break_at;
        }
        if range_end == range_start {
            range_end = range_start + 1;
        }
        ranges.push((range_start, range_end));
        range_start = range_end;
    }
    ranges
}

fn trimmed_lines(lines: &[&str], start: usize, end: usize) -> Option<(u32, u32, String)> {
    let mut first = start;
    while first < end && lines[first].trim().is_empty() {
        first += 1;
    }
    let mut last = end;
    while last > first && lines[last - 1].trim().is_empty() {
        last -= 1;
    }
    if first >= last {
        return None;
    }
    Some((first as u32 + 1, last as u32, lines[first..last].join("\n")))
}

fn split_paragraphs(text: &str, max_chars: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    for paragraph in text.split("\n\n") {
        let paragraph = paragraph.trim();
        if paragraph.is_empty() {
            continue;
        }
        if paragraph.chars().count() > max_chars {
            if !current.is_empty() {
                chunks.push(std::mem::take(&mut current));
            }
            chunks.extend(hard_split(paragraph, max_chars));
            continue;
        }
        if !current.is_empty()
            && current.chars().count() + 2 + paragraph.chars().count() > max_chars
        {
            chunks.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push_str("\n\n");
        }
        current.push_str(paragraph);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

fn hard_split(text: &str, max_chars: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        if current.chars().count() >= max_chars {
            chunks.push(std::mem::take(&mut current));
        }
        current.push(ch);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

fn collect_files(root: &Path) -> Result<Vec<PathBuf>, SourceError> {
    let mut files = Vec::new();
    walk_files(root, &mut files)?;
    files.sort_by_key(|path| relative_path(root, path));
    Ok(files)
}

fn walk_files(dir: &Path, files: &mut Vec<PathBuf>) -> Result<(), SourceError> {
    let io_err = |source| SourceError::Io {
        path: dir.to_path_buf(),
        source,
    };
    let mut entries = fs::read_dir(dir)
        .map_err(io_err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(io_err)?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let file_type = entry.file_type().map_err(|source| SourceError::Io {
            path: path.clone(),
            source,
        })?;
        if file_type.is_dir() {
            if !SKIP_DIRS.contains(&name.as_str()) {
                walk_files(&path, files)?;
            }
        } else if file_type.is_file() && is_usable_text_file(&path)? {
            files.push(path);
        }
    }
    Ok(())
}

fn is_usable_text_file(path: &Path) -> Result<bool, SourceError> {
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
    {
        return Ok(false);
    }
    let metadata = fs::metadata(path).map_err(|source| SourceError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if metadata.len() > MAX_FILE_BYTES {
        return Ok(false);
    }
    let bytes = fs::read(path).map_err(|source| SourceError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(!bytes.contains(&0) && std::str::from_utf8(&bytes).is_ok())
}

/// Wraps code chunks in fenced Markdown blocks with a language tag; leaves Markdown and PDF
/// chunks as written.
pub fn format_chunk_excerpt(chunk: &SourceChunk) -> String {
    let Some(file_path) = &chunk.file_path else {
        return chunk.content.clone();
    };
    let extension = Path::new(file_path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    if is_markdown_ext(extension) {
        return chunk.content.clone();
    }
    match code_language(extension) {
        Some(language) => {
            format!("```{language}\n{}\n```", chunk.content.trim_end())
        }
        None => chunk.content.clone(),
    }
}

fn code_language(extension: &str) -> Option<&'static str> {
    Some(match extension.to_ascii_lowercase().as_str() {
        "rs" => "rust",
        "py" => "python",
        "js" => "javascript",
        "jsx" => "jsx",
        "ts" => "typescript",
        "tsx" => "tsx",
        "go" => "go",
        "java" => "java",
        "c" => "c",
        "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" => "cpp",
        "sql" => "sql",
        "sh" | "bash" | "zsh" => "bash",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "json" => "json",
        _ => return None,
    })
}
