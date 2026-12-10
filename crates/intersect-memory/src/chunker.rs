//! Deterministic chunking for PDFs, Markdown trees, codebases, and single files.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;

use intersect_domain::{SourceChunk, SourceId, SourceKind, SourceSection};
use pdf_extract::{Dictionary, Document, Object, ObjectId};
use thiserror::Error;

use crate::config::PdfExtractorMode;
use crate::toc::{sections_from_toc, toc_pages};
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
    pub sections: Vec<SourceSection>,
    /// Files inside a folder that could not be ingested, each as `"<relative path>: <reason>"`.
    pub skipped: Vec<String>,
}

/// Chunks a PDF, Markdown file/tree, code tree, or single file, choosing the PDF extractor
/// automatically.
pub fn chunk_source_path(source_id: &SourceId, path: &Path) -> Result<ChunkedSource, SourceError> {
    chunk_source_path_with_mode(source_id, path, PdfExtractorMode::Auto)
}

/// Chunks a source with an explicit PDF extractor mode. Non-PDF sources ignore `mode`.
pub fn chunk_source_path_with_mode(
    source_id: &SourceId,
    path: &Path,
    mode: PdfExtractorMode,
) -> Result<ChunkedSource, SourceError> {
    if path.is_file() {
        let title = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("source")
            .to_owned();
        match path.extension().and_then(|e| e.to_str()) {
            Some(ext) if ext.eq_ignore_ascii_case("pdf") => chunk_pdf(source_id, path, title, mode),
            Some(ext) if is_prose_ext(ext) => chunk_markdown(
                source_id,
                path.parent().unwrap_or(path),
                &[path.to_path_buf()],
                title,
                Vec::new(),
            ),
            _ => chunk_code(
                source_id,
                path.parent().unwrap_or(path),
                &[path.to_path_buf()],
                SourceKind::File,
                title,
                Vec::new(),
            ),
        }
    } else if path.is_dir() {
        let (files, skipped) = collect_files(path)?;
        if files.is_empty() {
            return Err(SourceError::EmptySource(path.to_path_buf()));
        }
        let title = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("source")
            .to_owned();
        if files.iter().all(|file| is_prose_file(file)) {
            chunk_markdown(source_id, path, &files, title, skipped)
        } else {
            chunk_code(
                source_id,
                path,
                &files,
                SourceKind::Codebase,
                title,
                skipped,
            )
        }
    } else {
        Err(SourceError::Unsupported(path.to_path_buf()))
    }
}

fn is_markdown_ext(ext: &str) -> bool {
    ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown")
}

fn is_prose_ext(ext: &str) -> bool {
    is_markdown_ext(ext)
        || ["txt", "html", "htm", "rst", "org"]
            .iter()
            .any(|candidate| ext.eq_ignore_ascii_case(candidate))
}

/// Files with no extension are treated as prose so a notes folder holding a `README` or
/// `LICENSE` does not fall back to code chunking. A real code file always carries an extension.
fn is_prose_file(path: &Path) -> bool {
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) => is_prose_ext(ext),
        None => true,
    }
}

fn is_html(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm"))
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

/// Reads a prose file, converting HTML into Markdown-shaped plain text first.
fn read_prose_text(path: &Path) -> Result<String, SourceError> {
    let raw = read_text(path)?;
    if is_html(path) {
        Ok(html_to_text(&raw))
    } else {
        Ok(raw)
    }
}

/// Converts an HTML page to readable text: drops script/style/nav/head content and tags,
/// maps headings to Markdown `#` lines so they become section titles, and decodes common
/// entities. Hand-written to avoid a dependency for one ingest path.
fn html_to_text(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut index = 0usize;
    while index < html.len() {
        if lower[index..].starts_with("<!--") {
            index = lower[index + 4..]
                .find("-->")
                .map(|offset| index + 4 + offset + 3)
                .unwrap_or(html.len());
            continue;
        }
        if html.as_bytes()[index] != b'<' {
            let next = lower[index..]
                .find('<')
                .map(|offset| index + offset)
                .unwrap_or(html.len());
            out.push_str(&html[index..next]);
            index = next;
            continue;
        }
        let Some(close_offset) = lower[index..].find('>') else {
            out.push_str(&html[index..]);
            break;
        };
        let end = index + close_offset + 1;
        let mut tag = lower[index + 1..end - 1].trim();
        let closing = tag.starts_with('/');
        tag = tag.trim_start_matches('/').trim();
        let name = tag
            .split(|c: char| c.is_ascii_whitespace() || c == '/')
            .next()
            .unwrap_or("");
        if !closing && matches!(name, "script" | "style" | "head" | "nav") {
            let close_tag = format!("</{name}");
            index = lower[end..]
                .find(&close_tag)
                .and_then(|offset| {
                    lower[end + offset..]
                        .find('>')
                        .map(|gt| end + offset + gt + 1)
                })
                .unwrap_or(end);
            continue;
        }
        match name {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" if !closing => {
                let level = name[1..].parse::<usize>().unwrap_or(1);
                out.push_str("\n\n");
                out.extend(std::iter::repeat_n('#', level));
                out.push(' ');
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => out.push_str("\n\n"),
            "br" | "p" | "div" | "li" | "ul" | "ol" | "section" | "article" | "header"
            | "footer" | "blockquote" | "tr" | "table" | "pre" => out.push('\n'),
            "td" | "th" => out.push(' '),
            _ => {}
        }
        index = end;
    }
    normalize_prose(&decode_html_entities(&out))
}

fn decode_html_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let end = after.find(';').filter(|offset| *offset <= 10);
        let Some(end) = end else {
            out.push('&');
            rest = after;
            continue;
        };
        match decode_entity(&after[..end]) {
            Some(decoded) => {
                out.push(decoded);
                rest = &after[end + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn decode_entity(entity: &str) -> Option<char> {
    let lower = entity.to_ascii_lowercase();
    let named = match lower.as_str() {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "mdash" => '—',
        "ndash" => '–',
        "hellip" => '…',
        "lsquo" | "rsquo" => '\'',
        "ldquo" | "rdquo" => '"',
        "copy" => '©',
        "reg" => '®',
        _ => {
            let number = entity.strip_prefix('#')?;
            let code = match number.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => number.parse::<u32>().ok()?,
            };
            return char::from_u32(code);
        }
    };
    Some(named)
}

/// Trims each line and collapses blank-line runs to one, keeping paragraph boundaries.
fn normalize_prose(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut started = false;
    let mut pending_blank = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            if started {
                pending_blank = true;
            }
            continue;
        }
        if started {
            out.push('\n');
            if pending_blank {
                out.push('\n');
            }
        }
        out.push_str(line);
        started = true;
        pending_blank = false;
    }
    out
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
    section_index: Option<u32>,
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
        section_index,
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
    mode: PdfExtractorMode,
) -> Result<ChunkedSource, SourceError> {
    let pdf_err = |message: String| SourceError::Pdf {
        path: path.to_path_buf(),
        message,
    };
    let bytes = fs::read(path).map_err(|source| SourceError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut document =
        Document::load_mem(&bytes).map_err(|e| pdf_err(format!("cannot read document: {e}")))?;
    if document.is_encrypted()
        && let Err(e) = document.decrypt("")
    {
        return Err(pdf_err(format!("encrypted document cannot be read: {e}")));
    }
    let expected_pages = document.get_pages().len();
    if expected_pages == 0 {
        return Err(SourceError::NoText(path.to_path_buf()));
    }
    let pages = extract_pdf_pages(path, &document, expected_pages, mode)?;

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
                None,
                content,
            ));
        }
    }
    if !has_text {
        return Err(SourceError::NoText(path.to_path_buf()));
    }

    let raw_sections = pdf_outline_sections(&document, &pages);
    let sections = sections_from_page_ranges(source_id, &raw_sections, &mut chunks, &title);
    let outline = pdf_outline_markdown(&title, &sections);
    let content_hash = aggregate_hash(&chunks);
    Ok(ChunkedSource {
        kind: SourceKind::Pdf,
        title,
        content_hash,
        chunks,
        outline_markdown: outline,
        sections,
        skipped: Vec::new(),
    })
}

/// Extracts per-page text with the requested PDF extractor mode.
fn extract_pdf_pages(
    path: &Path,
    document: &Document,
    expected_pages: usize,
    mode: PdfExtractorMode,
) -> Result<Vec<String>, SourceError> {
    let pdf_err = |message: String| SourceError::Pdf {
        path: path.to_path_buf(),
        message,
    };
    let pure_rust = || extract_pdf_pages_pure_rust(document, expected_pages);

    match mode {
        PdfExtractorMode::PureRust => Ok(pure_rust()),
        PdfExtractorMode::Pdftotext => {
            let pages = run_pdftotext(path)
                .map_err(|message| pdf_err(format!("pdftotext failed: {message}")))?;
            if pages.len() != expected_pages {
                return Err(pdf_err(format!(
                    "pdftotext extracted {} of {expected_pages} pages",
                    pages.len()
                )));
            }
            Ok(pages)
        }
        PdfExtractorMode::Auto => match run_pdftotext(path) {
            Ok(pages) if pages.len() == expected_pages => Ok(pages),
            _ => Ok(pure_rust()),
        },
    }
}

thread_local! {
    static SUPPRESS_PDF_PANIC_LOG: Cell<bool> = const { Cell::new(false) };
}

fn ensure_pdf_panic_hook() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let default_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !SUPPRESS_PDF_PANIC_LOG.with(Cell::get) {
                default_hook(info);
            }
        }));
    });
}

struct SuppressPdfPanicLogGuard(bool);

impl SuppressPdfPanicLogGuard {
    fn enter() -> Self {
        ensure_pdf_panic_hook();
        let previous = SUPPRESS_PDF_PANIC_LOG.with(|flag| flag.replace(true));
        Self(previous)
    }
}

impl Drop for SuppressPdfPanicLogGuard {
    fn drop(&mut self) {
        SUPPRESS_PDF_PANIC_LOG.with(|flag| flag.set(self.0));
    }
}

/// Extracts every physical page 1..=expected_pages from an already-loaded document.
///
/// `pdf_extract::output_doc_page` gives better reading-order reconstruction than raw `lopdf`,
/// but can panic on malformed graphics operators (for example, a zero-operand `CS` operator in
/// published figures) or return an error on a single page. Isolating each page with
/// `catch_unwind` and falling back to `Document::extract_text` keeps 1-based page numbers exact
/// and prevents one bad figure from aborting the rest of a book.
fn extract_pdf_pages_pure_rust(document: &Document, expected_pages: usize) -> Vec<String> {
    let page_ids = document.get_pages();
    let mut pages = Vec::with_capacity(expected_pages);
    for page_num in 1..=(expected_pages as u32) {
        let skip_pdf_extract = page_ids
            .get(&page_num)
            .is_some_and(|page_id| page_has_empty_colorspace_op(document, *page_id));
        let page_text = if skip_pdf_extract {
            extract_page_lopdf_fallback(document, page_num)
        } else {
            let extracted = {
                let _quiet = SuppressPdfPanicLogGuard::enter();
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut text = String::new();
                    let mut out = pdf_extract::PlainTextOutput::new(&mut text);
                    pdf_extract::output_doc_page(document, &mut out, page_num).map(|()| text)
                }))
            };
            match extracted {
                Ok(Ok(text)) => text,
                Ok(Err(_)) | Err(_) => extract_page_lopdf_fallback(document, page_num),
            }
        };
        pages.push(page_text);
    }
    pages
}

/// Detects the zero-operand `CS`/`cs` operator that causes `pdf-extract 0.12.1` to panic on
/// some published figures, so we take the `lopdf` fallback without panic noise.
fn page_has_empty_colorspace_op(document: &Document, page_id: ObjectId) -> bool {
    let Ok(raw) = document.get_page_content(page_id) else {
        return false;
    };
    let Ok(content) = pdf_extract::content::Content::decode(&raw) else {
        return false;
    };
    content
        .operations
        .iter()
        .any(|op| (op.operator == "CS" || op.operator == "cs") && op.operands.is_empty())
}

fn extract_page_lopdf_fallback(document: &Document, page_num: u32) -> String {
    let _quiet = SuppressPdfPanicLogGuard::enter();
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        document.extract_text(&[page_num]).unwrap_or_default()
    }))
    .unwrap_or_default()
}

/// Runs `pdftotext -layout <path> -` and parses its form-feed separated page output.
fn run_pdftotext(path: &Path) -> Result<Vec<String>, String> {
    let output = Command::new("pdftotext")
        .arg("-layout")
        .arg(path)
        .arg("-")
        .output()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "pdftotext is not installed".to_owned(),
            _ => format!("cannot run pdftotext: {e}"),
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "pdftotext exited with {}: {}",
            output.status,
            stderr.trim()
        ));
    }
    Ok(parse_pdftotext_pages(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

/// Splits `pdftotext` output into pages, stripping exactly one trailing form feed while
/// preserving interior blank pages.
pub fn parse_pdftotext_pages(raw: &str) -> Vec<String> {
    let trimmed = raw.strip_suffix('\x0c').unwrap_or(raw);
    trimmed.split('\x0c').map(str::to_owned).collect()
}

#[derive(Debug, Clone)]
pub(crate) struct RawSection {
    pub(crate) title: String,
    pub(crate) level: u8,
    pub(crate) page_start: u32,
    pub(crate) page_end: u32,
}

/// Reads the PDF `/Outlines` tree losslessly, falling back to the printed table of contents,
/// then chapter headings, then 12-page windows when no bookmark has a usable target.
fn pdf_outline_sections(document: &Document, pages: &[String]) -> Vec<RawSection> {
    let total_pages = pages.len() as u32;
    let from_outline = read_pdf_outline(document, total_pages);
    if !from_outline.is_empty() {
        return from_outline;
    }
    if let Some(sections) = sections_from_toc(pages) {
        return sections;
    }
    fallback_pdf_sections(pages)
}

fn read_pdf_outline(document: &Document, total_pages: u32) -> Vec<RawSection> {
    let Ok(catalog) = document.catalog() else {
        return Vec::new();
    };
    let Ok(outlines) = catalog
        .get_deref(b"Outlines", document)
        .and_then(Object::as_dict)
    else {
        return Vec::new();
    };
    let Ok(first) = outlines.get(b"First") else {
        return Vec::new();
    };
    let page_map: BTreeMap<ObjectId, u32> = document
        .get_pages()
        .into_iter()
        .map(|(page, id)| (id, page))
        .collect();
    let mut raw = Vec::new();
    let mut visited = BTreeSet::new();
    walk_outline_siblings(
        document,
        catalog,
        first,
        1,
        &page_map,
        &mut visited,
        &mut raw,
    );
    finalize_pdf_sections(raw, total_pages)
}

#[allow(clippy::too_many_arguments)]
fn walk_outline_siblings(
    document: &Document,
    catalog: &Dictionary,
    first: &Object,
    level: u8,
    page_map: &BTreeMap<ObjectId, u32>,
    visited: &mut BTreeSet<ObjectId>,
    out: &mut Vec<RawSection>,
) {
    let mut cursor = first.clone();
    let mut guard = 0usize;
    while !matches!(cursor, Object::Null) && guard < 10_000 {
        guard += 1;
        let Ok((id, object)) = document.dereference(&cursor) else {
            break;
        };
        let Ok(dict) = object.as_dict() else {
            break;
        };
        if let Some(id) = id
            && !visited.insert(id)
        {
            break;
        }
        let title = dict
            .get(b"Title")
            .ok()
            .and_then(|value| pdf_text(document, value));
        let page = outline_target_page(document, catalog, dict, page_map);
        let mut placeholder = None;
        if let Some(title) = title
            && !title.trim().is_empty()
        {
            match page {
                Some(page) if page >= 1 => out.push(RawSection {
                    title: title.trim().to_owned(),
                    level: level.max(1),
                    page_start: page,
                    page_end: page,
                }),
                _ if dict.has(b"First") => {
                    placeholder = Some(out.len());
                    out.push(RawSection {
                        title: title.trim().to_owned(),
                        level: level.max(1),
                        page_start: 0,
                        page_end: 0,
                    });
                }
                _ => {}
            }
        }
        let child_start = out.len();
        if level < 32
            && let Ok(child_first) = dict.get(b"First")
        {
            walk_outline_siblings(
                document,
                catalog,
                child_first,
                level + 1,
                page_map,
                visited,
                out,
            );
        }
        if let Some(index) = placeholder {
            let child_end = out.len();
            if let Some(page) = out[child_start..child_end]
                .iter()
                .map(|section| section.page_start)
                .find(|page| *page >= 1)
            {
                out[index].page_start = page;
                out[index].page_end = page;
            } else {
                out.remove(index);
            }
        }
        match dict.get(b"Next") {
            Ok(next) => cursor = next.clone(),
            Err(_) => break,
        }
    }
}

fn outline_target_page(
    document: &Document,
    catalog: &Dictionary,
    dict: &Dictionary,
    page_map: &BTreeMap<ObjectId, u32>,
) -> Option<u32> {
    if let Ok(dest) = dict.get(b"Dest")
        && let Some(page) = resolve_destination(document, catalog, dest, page_map, 0)
    {
        return Some(page);
    }
    let action = dict.get_deref(b"A", document).ok()?.as_dict().ok()?;
    let action_type = action
        .get(b"S")
        .ok()
        .and_then(|value| document.dereference(value).ok())
        .and_then(|(_, value)| value.as_name().ok())?;
    if action_type != b"GoTo" {
        return None;
    }
    let dest = action.get(b"D").ok()?;
    resolve_destination(document, catalog, dest, page_map, 0)
}

fn resolve_destination(
    document: &Document,
    catalog: &Dictionary,
    value: &Object,
    page_map: &BTreeMap<ObjectId, u32>,
    depth: usize,
) -> Option<u32> {
    if depth > 12 {
        return None;
    }
    let (_, object) = document.dereference(value).ok()?;
    match object {
        Object::Array(items) => items
            .first()
            .and_then(|first| page_number_from_object(document, first, page_map)),
        Object::Dictionary(dict) => {
            let dest = dict.get(b"D").ok()?;
            resolve_destination(document, catalog, dest, page_map, depth + 1)
        }
        Object::Name(name) => {
            resolve_named_destination(document, catalog, name, page_map, depth + 1)
        }
        Object::String(name, _) => {
            resolve_named_destination(document, catalog, name, page_map, depth + 1)
        }
        Object::Integer(page) if *page >= 0 => u32::try_from(*page).ok()?.checked_add(1),
        _ => None,
    }
}

fn page_number_from_object(
    document: &Document,
    value: &Object,
    page_map: &BTreeMap<ObjectId, u32>,
) -> Option<u32> {
    if let Object::Reference(id) = value
        && let Some(page) = page_map.get(id)
    {
        return Some(*page);
    }
    let (id, object) = document.dereference(value).ok()?;
    if let Some(id) = id
        && let Some(page) = page_map.get(&id)
    {
        return Some(*page);
    }
    match object {
        Object::Integer(page) if *page >= 0 => u32::try_from(*page).ok()?.checked_add(1),
        _ => None,
    }
}

fn resolve_named_destination(
    document: &Document,
    catalog: &Dictionary,
    name: &[u8],
    page_map: &BTreeMap<ObjectId, u32>,
    depth: usize,
) -> Option<u32> {
    if let Ok(dests) = catalog
        .get_deref(b"Dests", document)
        .and_then(Object::as_dict)
        && let Ok(value) = dests.get(name)
        && let Some(page) = resolve_destination(document, catalog, value, page_map, depth)
    {
        return Some(page);
    }
    let names = catalog.get_deref(b"Names", document).ok()?.as_dict().ok()?;
    let dests = names.get_deref(b"Dests", document).ok()?.as_dict().ok()?;
    lookup_name_tree(document, catalog, dests, name, page_map, depth + 1, 0)
}

fn lookup_name_tree(
    document: &Document,
    catalog: &Dictionary,
    node: &Dictionary,
    name: &[u8],
    page_map: &BTreeMap<ObjectId, u32>,
    depth: usize,
    guard: usize,
) -> Option<u32> {
    if depth > 24 || guard > 10_000 {
        return None;
    }
    if let Ok(names) = node
        .get_deref(b"Names", document)
        .and_then(Object::as_array)
    {
        let mut index = 0usize;
        while index + 1 < names.len() {
            let key = document
                .dereference(&names[index])
                .map(|(_, object)| object)
                .unwrap_or(&names[index]);
            let key_matches = match key {
                Object::Name(key) | Object::String(key, _) => key == name,
                _ => false,
            };
            if key_matches
                && let Some(page) =
                    resolve_destination(document, catalog, &names[index + 1], page_map, depth + 1)
            {
                return Some(page);
            }
            index += 2;
        }
    }
    if let Ok(kids) = node.get_deref(b"Kids", document).and_then(Object::as_array) {
        for (offset, kid) in kids.iter().enumerate() {
            let Ok((_, object)) = document.dereference(kid) else {
                continue;
            };
            let Ok(kid_dict) = object.as_dict() else {
                continue;
            };
            if let Some(page) = lookup_name_tree(
                document,
                catalog,
                kid_dict,
                name,
                page_map,
                depth + 1,
                guard + offset + 1,
            ) {
                return Some(page);
            }
        }
    }
    None
}

fn pdf_text(document: &Document, value: &Object) -> Option<String> {
    let (_, object) = document.dereference(value).ok()?;
    match object {
        Object::String(bytes, _) => Some(decode_pdf_string(bytes)),
        Object::Name(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
        _ => None,
    }
}

/// Decodes a PDF text string supporting UTF-16BE BOM, UTF-8 BOM, valid UTF-8, and ISO 32000-1
/// Annex D.2 PDFDocEncoding.
fn decode_pdf_string(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xfe, 0xff]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return utf8.to_owned();
    }
    bytes
        .iter()
        .filter_map(|&byte| pdf_doc_encoding_char(byte))
        .collect()
}

/// ISO 32000-1 Annex D.2 PDFDocEncoding mapping for bytes outside UTF-8.
fn pdf_doc_encoding_char(byte: u8) -> Option<char> {
    match byte {
        0x00..=0x7f => Some(byte as char),
        0x80 => Some('\u{2022}'), // bullet
        0x81 => Some('\u{2020}'), // dagger
        0x82 => Some('\u{2021}'), // double dagger
        0x83 => Some('\u{2026}'), // ellipsis
        0x84 => Some('\u{2014}'), // em dash
        0x85 => Some('\u{2013}'), // en dash
        0x86 => Some('\u{0192}'), // florin
        0x87 => Some('\u{2044}'), // fraction slash
        0x88 => Some('\u{2039}'), // single left guillemet
        0x89 => Some('\u{203a}'), // single right guillemet
        0x8a => Some('\u{2212}'), // minus sign
        0x8b => Some('\u{2030}'), // per mille
        0x8c => Some('\u{201e}'), // double low-9 quote
        0x8d => Some('\u{201c}'), // left double quote
        0x8e => Some('\u{201d}'), // right double quote
        0x8f => Some('\u{2018}'), // left single quote
        0x90 => Some('\u{2019}'), // right single quote
        0x91 => Some('\u{201a}'), // single low-9 quote
        0x92 => Some('\u{2122}'), // trademark
        0x93 => Some('\u{fb01}'), // fi ligature
        0x94 => Some('\u{fb02}'), // fl ligature
        0x95 => Some('\u{0141}'), // L slash
        0x96 => Some('\u{0152}'), // OE
        0x97 => Some('\u{0160}'), // S caron
        0x98 => Some('\u{0178}'), // Y diaeresis
        0x99 => Some('\u{017d}'), // Z caron
        0x9a => Some('\u{0131}'), // dotless i
        0x9b => Some('\u{0142}'), // l slash
        0x9c => Some('\u{0153}'), // oe
        0x9d => Some('\u{0161}'), // s caron
        0x9e => Some('\u{017e}'), // z caron
        0x9f => None,
        0xa0 => Some('\u{20ac}'), // euro
        0xa1..=0xff => Some(byte as char),
    }
}

/// Closes each outline section at the page before the next section at the same or shallower
/// level, preserving sibling order and duplicate titles.
fn finalize_pdf_sections(mut raw: Vec<RawSection>, total_pages: u32) -> Vec<RawSection> {
    for index in 0..raw.len() {
        let start = raw[index].page_start.min(total_pages).max(1);
        let mut end = total_pages;
        for next in &raw[index + 1..] {
            if next.level <= raw[index].level {
                end = next.page_start.saturating_sub(1).max(start);
                break;
            }
        }
        raw[index].page_start = start;
        raw[index].page_end = end.max(start).min(total_pages);
    }
    raw
}

fn fallback_pdf_sections(pages: &[String]) -> Vec<RawSection> {
    let total_pages = pages.len() as u32;
    // Contents lines such as `1.  Title  8` look like chapter headings but are not.
    let contents_pages = toc_pages(pages);
    let mut detected = Vec::new();
    for (index, text) in pages.iter().enumerate() {
        if contents_pages.contains(&(index as u32 + 1)) {
            continue;
        }
        if let Some(title) = detect_chapter_heading(text) {
            let page = index as u32 + 1;
            if detected.last().map(|(last, _)| *last) != Some(page) {
                detected.push((page, title));
            }
        }
    }
    if detected.len() >= 2 {
        let mut sections = Vec::with_capacity(detected.len());
        for (index, (page, title)) in detected.iter().enumerate() {
            let end = detected
                .get(index + 1)
                .map(|(next, _)| next.saturating_sub(1))
                .unwrap_or(total_pages)
                .max(*page);
            sections.push(RawSection {
                title: title.clone(),
                level: 1,
                page_start: *page,
                page_end: end.min(total_pages),
            });
        }
        return sections;
    }

    let mut sections = Vec::new();
    let mut start = 1u32;
    while start <= total_pages {
        let end = (start + 11).min(total_pages);
        sections.push(RawSection {
            title: format!("Pages {start}-{end}"),
            level: 1,
            page_start: start,
            page_end: end,
        });
        start = end + 1;
    }
    sections
}

fn detect_chapter_heading(text: &str) -> Option<String> {
    text.split(['\n', '\0'])
        .take(12)
        .map(str::trim)
        .filter(|line| !line.is_empty() && line.chars().count() <= 120)
        .find(|line| is_chapter_heading(line))
        .map(str::to_owned)
}

fn is_chapter_heading(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("chapter") {
        let rest = rest.trim_start();
        if rest.len() == lower.len().saturating_sub("chapter".len()) {
            return false;
        }
        if let Some(token) = rest.split_whitespace().next() {
            let token = token.trim_end_matches(['.', ':']);
            if !token.is_empty()
                && (token.chars().all(|c| c.is_ascii_digit())
                    || token.chars().all(|c| "ivxlcdm".contains(c)))
            {
                return true;
            }
        }
    }
    let digits = line.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits > 0 {
        let rest = &line[digits..];
        if let Some(after_dot) = rest.strip_prefix('.')
            && after_dot.chars().next().is_some_and(char::is_whitespace)
        {
            let title = after_dot.trim_start();
            if title.chars().next().is_some_and(char::is_alphabetic) {
                return true;
            }
        }
    }
    false
}

fn sections_from_page_ranges(
    source_id: &SourceId,
    raw: &[RawSection],
    chunks: &mut [SourceChunk],
    title: &str,
) -> Vec<SourceSection> {
    let raw = if raw.is_empty() {
        vec![RawSection {
            title: title.to_owned(),
            level: 0,
            page_start: 1,
            page_end: chunks
                .iter()
                .filter_map(|chunk| chunk.page)
                .max()
                .unwrap_or(1),
        }]
    } else {
        raw.to_vec()
    };
    let mut sections = Vec::with_capacity(raw.len());
    for (index, section) in raw.iter().enumerate() {
        let section_index = index as u32;
        let mut first = None;
        let mut last = None;
        for (chunk_index, chunk) in chunks.iter().enumerate() {
            if chunk
                .page
                .is_some_and(|page| page >= section.page_start && page <= section.page_end)
            {
                first.get_or_insert(chunk_index as u32);
                last = Some(chunk_index as u32);
            }
        }
        let (chunk_start, chunk_end) = match (first, last) {
            (Some(first), Some(last)) => (first, last),
            // A blank section must not borrow the next section's first chunk. An inverted
            // inclusive span matches zero chunks and reports zero chunks in the CLI.
            _ => (1, 0),
        };
        sections.push(SourceSection {
            source_id: source_id.clone(),
            section_index,
            title: section.title.clone(),
            level: section.level,
            page_start: Some(section.page_start),
            page_end: Some(section.page_end),
            chunk_start,
            chunk_end,
        });
    }
    for chunk in chunks.iter_mut() {
        let Some(page) = chunk.page else {
            continue;
        };
        let active = sections.iter().rev().find(|section| {
            section.page_start.is_some_and(|start| page >= start)
                && section.page_end.is_some_and(|end| page <= end)
        });
        let active = active.or_else(|| {
            sections
                .iter()
                .find(|section| section.page_start.is_some_and(|start| start > page))
                .or_else(|| sections.last())
        });
        if let Some(section) = active {
            chunk.section_index = Some(section.section_index);
            if chunk.heading.is_none() && !section.title.is_empty() {
                chunk.heading = Some(section.title.clone());
            }
        }
    }
    sections
}

fn pdf_outline_markdown(title: &str, sections: &[SourceSection]) -> String {
    let mut outline = format!("# {title}\n\n");
    for section in sections {
        let indent = "  ".repeat(section.level.saturating_sub(1) as usize);
        let pages = match (section.page_start, section.page_end) {
            (Some(start), Some(end)) if start == end => format!(" p.{start}"),
            (Some(start), Some(end)) => format!(" p.{start}-{end}"),
            _ => String::new(),
        };
        outline.push_str(&format!(
            "{indent}- {}{} (chunks {}-{})\n",
            section.title, pages, section.chunk_start, section.chunk_end
        ));
    }
    outline
}

fn chunk_markdown(
    source_id: &SourceId,
    root: &Path,
    files: &[PathBuf],
    title: String,
    skipped: Vec<String>,
) -> Result<ChunkedSource, SourceError> {
    let mut chunks = Vec::new();
    let mut chunk_index = 0u32;
    let mut sections = Vec::new();
    let mut section_index = 0u32;
    let mut outline = format!("# {title}\n\n");
    for file in files {
        let relative = relative_path(root, file);
        let content = read_prose_text(file)?;
        let lines: Vec<&str> = content.lines().collect();
        outline.push_str(&format!("- {relative}\n"));
        for section in markdown_sections(&lines) {
            if let Some(heading) = &section.heading {
                outline.push_str(&format!("  - {heading}\n"));
            }
            let chunk_start = chunk_index;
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
                    Some(section_index),
                    text,
                ));
            }
            sections.push(SourceSection {
                source_id: source_id.clone(),
                section_index,
                title: section.heading.clone().unwrap_or_else(|| relative.clone()),
                level: section.level,
                page_start: None,
                page_end: None,
                chunk_start,
                chunk_end: chunk_index.saturating_sub(1).max(chunk_start),
            });
            section_index += 1;
        }
    }
    finish(
        SourceKind::Markdown,
        title,
        chunks,
        sections,
        outline,
        skipped,
    )
}

fn chunk_code(
    source_id: &SourceId,
    root: &Path,
    files: &[PathBuf],
    kind: SourceKind,
    title: String,
    skipped: Vec<String>,
) -> Result<ChunkedSource, SourceError> {
    let mut chunks = Vec::new();
    let mut chunk_index = 0u32;
    let mut sections = Vec::new();
    let mut section_index = 0u32;
    let mut outline = format!("# {title}\n\n");
    for file in files {
        let relative = relative_path(root, file);
        let content = read_text(file)?;
        let lines: Vec<&str> = content.lines().collect();
        outline.push_str(&format!("- {relative}\n"));
        let chunk_start = chunk_index;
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
                Some(section_index),
                text,
            ));
        }
        let (section_title, level) = if kind == SourceKind::File {
            (title.clone(), 0)
        } else {
            (relative.clone(), 1)
        };
        sections.push(SourceSection {
            source_id: source_id.clone(),
            section_index,
            title: section_title,
            level,
            page_start: None,
            page_end: None,
            chunk_start,
            chunk_end: chunk_index.saturating_sub(1).max(chunk_start),
        });
        section_index += 1;
    }
    finish(kind, title, chunks, sections, outline, skipped)
}

fn finish(
    kind: SourceKind,
    title: String,
    chunks: Vec<SourceChunk>,
    sections: Vec<SourceSection>,
    outline_markdown: String,
    skipped: Vec<String>,
) -> Result<ChunkedSource, SourceError> {
    let content_hash = aggregate_hash(&chunks);
    Ok(ChunkedSource {
        kind,
        title,
        content_hash,
        chunks,
        outline_markdown,
        sections,
        skipped,
    })
}

struct MarkdownSection {
    heading: Option<String>,
    level: u8,
    start: usize,
    end: usize,
}

fn heading_text(line: &str) -> Option<(u8, String)> {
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
        Some((hashes as u8, text.to_owned()))
    }
}

fn markdown_sections(lines: &[&str]) -> Vec<MarkdownSection> {
    let mut sections = Vec::new();
    let mut start = 0usize;
    let mut heading: Option<String> = None;
    let mut level = 0u8;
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
        if let Some((next_level, next_heading)) = heading_text(trimmed) {
            if has_text(lines, start, index) {
                sections.push(MarkdownSection {
                    heading: heading.clone(),
                    level,
                    start,
                    end: index,
                });
            }
            start = index;
            heading = Some(next_heading);
            level = next_level;
        }
    }
    if has_text(lines, start, lines.len()) {
        sections.push(MarkdownSection {
            heading,
            level,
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

fn collect_files(root: &Path) -> Result<(Vec<PathBuf>, Vec<String>), SourceError> {
    let mut files = Vec::new();
    let mut skipped = Vec::new();
    walk_files(root, root, &mut files, &mut skipped)?;
    files.sort_by_key(|path| relative_path(root, path));
    skipped.sort();
    Ok((files, skipped))
}

fn walk_files(
    root: &Path,
    dir: &Path,
    files: &mut Vec<PathBuf>,
    skipped: &mut Vec<String>,
) -> Result<(), SourceError> {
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
                walk_files(root, &path, files, skipped)?;
            }
        } else if file_type.is_file() {
            match skip_reason(&path)? {
                Some(reason) => skipped.push(format!("{}: {reason}", relative_path(root, &path))),
                None => files.push(path),
            }
        }
    }
    Ok(())
}

/// Returns why a folder entry cannot be ingested as text, or `None` when it can.
fn skip_reason(path: &Path) -> Result<Option<&'static str>, SourceError> {
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
    {
        return Ok(Some("pdf is not ingested from folders"));
    }
    let metadata = fs::metadata(path).map_err(|source| SourceError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if metadata.len() > MAX_FILE_BYTES {
        return Ok(Some("larger than 512 KiB"));
    }
    let bytes = fs::read(path).map_err(|source| SourceError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if bytes.contains(&0) || std::str::from_utf8(&bytes).is_err() {
        return Ok(Some("binary or non-UTF-8"));
    }
    Ok(None)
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
