//! Plans PDF chapters from a printed table of contents when the PDF has no `/Outlines`.
//!
//! Scanned and OCR'd books carry their real structure only as printed text: a contents page whose
//! entries end in a printed page number. Printed numbers usually trail the PDF page index (cover,
//! front matter), so the offset is derived from the body by locating numbered subsection headings
//! such as `1.1  Title`, never hardcoded.

use std::collections::BTreeMap;

use intersect_domain::{is_front_or_back_matter, strip_chapter_word};

use crate::chunker::RawSection;

/// How many leading pages (at least `MIN_SCAN_PAGES`, or this share of the book) may hold a TOC.
const SCAN_SHARE_DENOMINATOR: usize = 4;
const MIN_SCAN_PAGES: usize = 20;
const MAX_PRINTED_PAGE: u32 = 9_999;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Numbering {
    /// `3.`, `3`, or `Chapter 3`.
    Chapter,
    /// `3.1`, `3.1.2`.
    Subsection,
}

#[derive(Debug, Clone)]
struct TocEntry {
    numbering: Option<Numbering>,
    /// The numbering token as printed, for example `1.1`.
    number: String,
    /// Title with numbering, leader dots and the printed page number removed.
    title: String,
    printed_page: u32,
}

/// A contiguous run of table-of-contents pages (1-based, inclusive).
#[derive(Debug, Clone, Copy)]
struct TocBlock {
    first: u32,
    last: u32,
}

/// Pages that look like table-of-contents pages. The old heading scan must not read these as
/// chapters, whether or not the contents could be turned into a plan.
pub(crate) fn toc_pages(pages: &[String]) -> Vec<u32> {
    toc_blocks(pages)
        .into_iter()
        .flat_map(|block| block.first..=block.last)
        .collect()
}

/// Builds top-level sections (chapters plus front and back matter) from the printed contents, or
/// `None` when no contents block yields at least two chapters with a derivable page offset.
pub(crate) fn sections_from_toc(pages: &[String]) -> Option<Vec<RawSection>> {
    toc_blocks(pages)
        .into_iter()
        .find_map(|block| sections_for_block(pages, block))
}

fn sections_for_block(pages: &[String], block: TocBlock) -> Option<Vec<RawSection>> {
    let total = pages.len() as u32;
    let entries = block_entries(pages, block);
    let chapter_count = entries
        .iter()
        .filter(|entry| entry.numbering == Some(Numbering::Chapter))
        .count();
    if chapter_count < 2 {
        return None;
    }
    let offset = derive_offset(pages, block, &entries)?;

    let resolve = |printed: u32| -> Option<u32> {
        let page = i64::from(printed) + offset;
        (page > i64::from(block.last) && page <= i64::from(total)).then_some(page as u32)
    };
    let last_chapter = entries
        .iter()
        .rposition(|entry| entry.numbering == Some(Numbering::Chapter))?;
    let first_chapter = entries
        .iter()
        .position(|entry| entry.numbering == Some(Numbering::Chapter))?;

    let mut sections: Vec<RawSection> = Vec::new();
    let mut previous_page = block.last;
    for (index, entry) in entries.iter().enumerate() {
        let is_chapter = entry.numbering == Some(Numbering::Chapter);
        let is_matter = entry.numbering.is_none()
            && (index < first_chapter || index > last_chapter)
            && is_front_or_back_matter(&entry.title);
        if !is_chapter && !is_matter {
            continue;
        }
        let page = resolve(entry.printed_page).filter(|page| *page > previous_page);
        match page {
            Some(page) => {
                previous_page = page;
                sections.push(RawSection {
                    title: entry.title.clone(),
                    level: 1,
                    page_start: page,
                    page_end: page,
                });
            }
            // A chapter that cannot be placed means the page mapping is wrong.
            None if is_chapter => return None,
            None => {}
        }
    }
    let chapters_kept = sections
        .iter()
        .filter(|section| !is_front_or_back_matter(&section.title))
        .count();
    if chapters_kept < 2 {
        return None;
    }
    for index in 0..sections.len() {
        let end = sections
            .get(index + 1)
            .map(|next| next.page_start - 1)
            .unwrap_or(total);
        sections[index].page_end = end.max(sections[index].page_start);
    }
    Some(sections)
}

fn toc_blocks(pages: &[String]) -> Vec<TocBlock> {
    let scan = MIN_SCAN_PAGES.max(pages.len() / SCAN_SHARE_DENOMINATOR);
    let limit = scan.min(pages.len());
    let mut blocks = Vec::new();
    let mut index = 0usize;
    while index < limit {
        if !page_looks_like_toc(&pages[index], true) {
            index += 1;
            continue;
        }
        let start = index;
        index += 1;
        while index < pages.len() && page_looks_like_toc(&pages[index], false) {
            index += 1;
        }
        blocks.push(TocBlock {
            first: start as u32 + 1,
            last: index as u32,
        });
    }
    blocks
}

fn page_looks_like_toc(text: &str, starting: bool) -> bool {
    let lines: Vec<&str> = text
        .split(['\n', '\0'])
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return false;
    }
    let entries = lines
        .iter()
        .filter(|line| split_printed_page(line).is_some())
        .count();
    let (min_entries, min_ratio) = if starting { (5, 0.5) } else { (3, 0.4) };
    entries >= min_entries && entries as f64 / lines.len() as f64 >= min_ratio
}

fn block_entries(pages: &[String], block: TocBlock) -> Vec<TocEntry> {
    let mut lines: Vec<String> = Vec::new();
    for page in block.first..=block.last {
        lines.extend(
            pages[page as usize - 1]
                .split(['\n', '\0'])
                .map(collapse_whitespace)
                .filter(|line| !line.is_empty()),
        );
    }
    let mut entries = Vec::new();
    let mut index = 0usize;
    while index < lines.len() {
        let line = &lines[index];
        if let Some(entry) = parse_entry(line) {
            entries.push(entry);
        } else if let Some(next) = lines.get(index + 1)
            && starts_chapter(line)
            && let Some(entry) = parse_entry(&format!("{line} {next}"))
            && entry.numbering == Some(Numbering::Chapter)
        {
            // A chapter title wrapped onto a second line before its page number.
            entries.push(entry);
            index += 1;
        }
        index += 1;
    }
    entries
}

fn starts_chapter(line: &str) -> bool {
    let (numbering, _, title) = split_numbering(line);
    numbering == Some(Numbering::Chapter) && title.chars().any(char::is_alphabetic)
}

fn parse_entry(line: &str) -> Option<TocEntry> {
    let (head, printed_page) = split_printed_page(line)?;
    let (numbering, number, title) = split_numbering(head);
    let title = title.trim().to_owned();
    if !title.chars().any(char::is_alphabetic) {
        return None;
    }
    Some(TocEntry {
        numbering,
        number,
        title,
        printed_page,
    })
}

/// Splits `Title ..... 42` into the title text and the printed page number.
fn split_printed_page(line: &str) -> Option<(&str, u32)> {
    let line = line.trim();
    let digits_start = line
        .char_indices()
        .rev()
        .take_while(|(_, c)| c.is_ascii_digit())
        .last()
        .map(|(index, _)| index)?;
    let digits = &line[digits_start..];
    if digits.len() > 4 {
        return None;
    }
    let before = &line[..digits_start];
    // The number must be its own token: preceded by whitespace or a dot leader.
    if !before.ends_with(char::is_whitespace) && !before.ends_with(['.', '\u{2026}', '\u{b7}']) {
        return None;
    }
    let head = before.trim_end_matches(|c: char| {
        c.is_whitespace() || matches!(c, '.' | '\u{2026}' | '\u{b7}' | '_' | '-')
    });
    if !head.chars().any(char::is_alphabetic) {
        return None;
    }
    let page: u32 = digits.parse().ok()?;
    (page <= MAX_PRINTED_PAGE).then_some((head, page))
}

/// Separates a leading chapter word and number (`Chapter 3`, `3.`, `3.1`) from the title.
fn split_numbering(text: &str) -> (Option<Numbering>, String, &str) {
    let text = text.trim();
    let (had_word, rest) = match strip_chapter_word(text) {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let token_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let token = &rest[..token_end];
    let after = rest[token_end..].trim_start();
    let trimmed = token.trim_end_matches(['.', ':', ')']);
    let numeric = !trimmed.is_empty()
        && trimmed.split('.').all(|part| {
            !part.is_empty() && part.len() <= 3 && part.chars().all(|c| c.is_ascii_digit())
        });
    if !numeric || !after.chars().next().is_some_and(char::is_alphabetic) {
        return (None, String::new(), text);
    }
    let numbering = if trimmed.contains('.') {
        if had_word {
            return (None, String::new(), text);
        }
        Numbering::Subsection
    } else {
        Numbering::Chapter
    };
    (Some(numbering), trimmed.to_owned(), after)
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Printed page + offset = PDF page. Votes come from where each entry's own heading first appears
/// in the body after the contents; the offset needs at least two agreeing votes and a majority.
fn derive_offset(pages: &[String], block: TocBlock, entries: &[TocEntry]) -> Option<i64> {
    let numbered: Vec<(String, u32)> = entries
        .iter()
        .filter(|entry| entry.numbering == Some(Numbering::Subsection))
        .map(|entry| {
            (
                format!("{} {}", entry.number, entry.title).to_lowercase(),
                entry.printed_page,
            )
        })
        .collect();
    let titled: Vec<(String, u32)> = entries
        .iter()
        .map(|entry| (entry.title.to_lowercase(), entry.printed_page))
        .collect();
    // Numbered subsection headings are distinctive; bare titles are the weaker fallback.
    vote_offset(pages, block, &numbered, true).or_else(|| vote_offset(pages, block, &titled, false))
}

fn vote_offset(
    pages: &[String],
    block: TocBlock,
    keys: &[(String, u32)],
    prefix_match: bool,
) -> Option<i64> {
    let body: Vec<Vec<String>> = pages[block.last as usize..]
        .iter()
        .map(|text| {
            text.split(['\n', '\0'])
                .map(|line| collapse_whitespace(line).to_lowercase())
                .filter(|line| !line.is_empty())
                .take(20)
                .collect()
        })
        .collect();
    let mut votes: BTreeMap<i64, usize> = BTreeMap::new();
    let mut total_votes = 0usize;
    for (key, printed) in keys {
        let key = key.trim_end_matches(['.', ':']);
        if key.chars().count() < 4 {
            continue;
        }
        let found = body.iter().position(|lines| {
            lines.iter().any(|line| {
                let line = line.trim_end_matches(['.', ':']);
                line == key || (prefix_match && line.starts_with(key))
            })
        });
        let Some(found) = found else {
            continue;
        };
        let pdf_page = i64::from(block.last) + found as i64 + 1;
        let offset = pdf_page - i64::from(*printed);
        if offset >= 0 {
            *votes.entry(offset).or_default() += 1;
            total_votes += 1;
        }
    }
    let (offset, count) = votes.into_iter().max_by_key(|(_, count)| *count)?;
    (count >= 2 && count * 2 > total_votes).then_some(offset)
}
