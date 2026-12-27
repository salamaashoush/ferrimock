//! Text in a format, and text of a pattern

use super::rng::rng;
use super::text;
use crate::FerrimockError;
use rand::RngExt;
use regex_syntax::hir::{Class, Hir, HirKind};
use std::fmt::Write as _;

/// Text that a regular expression matches, such as `[A-Z]{3}-\\d{4}`.
///
/// # Errors
///
/// When it is not a regular expression, or one that nothing or too much matches.
pub fn fake_pattern(pattern: &str) -> Result<String, FerrimockError> {
    let known = regex_syntax::parse(pattern)
        .map_err(|error| FerrimockError::Template(format!("`pattern`: {error}")))?;
    let mut text = String::new();
    write_match(&known, &mut text).ok_or_else(|| {
        FerrimockError::Template(format!("nothing short enough matches `{pattern}`"))
    })?;
    Ok(text)
}

fn write_match(pattern: &Hir, out: &mut String) -> Option<()> {
    /// How often something repeats that may repeat without an end.
    const USUAL: u32 = 8;
    const LONGEST: usize = 10_000;
    if out.len() > LONGEST {
        return None;
    }
    match pattern.kind() {
        HirKind::Empty | HirKind::Look(_) => {}
        HirKind::Literal(literal) => out.push_str(std::str::from_utf8(&literal.0).ok()?),
        HirKind::Class(class) => out.push(member(class)?),
        HirKind::Capture(group) => write_match(&group.sub, out)?,
        HirKind::Concat(parts) => {
            for part in parts {
                write_match(part, out)?;
            }
        }
        HirKind::Alternation(parts) => {
            let at = rng().random_range(0..parts.len());
            write_match(parts.get(at)?, out)?;
        }
        HirKind::Repetition(repeated) => {
            let most = repeated
                .max
                .unwrap_or_else(|| repeated.min.saturating_add(USUAL));
            for _ in 0..rng().random_range(repeated.min..=most) {
                write_match(&repeated.sub, out)?;
            }
        }
    }
    Some(())
}

/// One of the characters of a class: a plain one where it has any.
fn member(class: &Class) -> Option<char> {
    let ranges: Vec<(u32, u32)> = match class {
        Class::Unicode(class) => class
            .iter()
            .map(|range| (u32::from(range.start()), u32::from(range.end())))
            .collect(),
        Class::Bytes(class) => class
            .iter()
            .map(|range| (u32::from(range.start()), u32::from(range.end())))
            .collect(),
    };
    let plain: Vec<(u32, u32)> = ranges
        .iter()
        .map(|&(first, last)| (first.max(0x20), last.min(0x7e)))
        .filter(|(first, last)| first <= last)
        .collect();
    let ranges = if plain.is_empty() { ranges } else { plain };
    let count: u32 = ranges.iter().map(|(first, last)| last - first + 1).sum();
    if count == 0 {
        return None;
    }
    let mut at = rng().random_range(0..count);
    for (first, last) in ranges {
        let size = last - first + 1;
        if at < size {
            return Some(char::from_u32(first + at).unwrap_or('?'));
        }
        at -= size;
    }
    None
}

/// A table with a row of names at its top, as RFC 4180 has it.
#[must_use]
pub fn csv(names: &[String], rows: &[Vec<String>]) -> String {
    let line = |cells: &[String]| {
        let cells: Vec<String> = cells
            .iter()
            .map(|cell| {
                if cell.contains([',', '"', '\n', '\r']) {
                    format!("\"{}\"", cell.replace('"', "\"\""))
                } else {
                    cell.clone()
                }
            })
            .collect();
        cells.join(",") + "\r\n"
    };
    let mut table = line(names);
    for row in rows {
        table.push_str(&line(row));
    }
    table
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The rows of a table as elements of a document.
#[must_use]
pub fn xml(root: &str, item: &str, names: &[String], rows: &[Vec<String>]) -> String {
    let mut document = format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<{root}>\n");
    for row in rows {
        let _ = writeln!(document, "  <{item}>");
        for (name, cell) in names.iter().zip(row) {
            let _ = writeln!(document, "    <{name}>{}</{name}>", escaped(cell));
        }
        let _ = writeln!(document, "  </{item}>");
    }
    let _ = writeln!(document, "</{root}>");
    document
}

/// Whether that can be the name of an element.
#[must_use]
pub fn is_element_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn heading() -> String {
    let words = text::fake_words(4);
    let mut letters = words.chars();
    letters
        .next()
        .map_or_default(|first| first.to_uppercase().collect::<String>() + letters.as_str())
}

/// An article in HTML: a heading, paragraphs and a list.
#[must_use]
pub fn fake_html(paragraphs: usize) -> String {
    let mut article = format!("<h1>{}</h1>\n", escaped(&heading()));
    for _ in 0..paragraphs {
        let _ = writeln!(article, "<p>{}</p>", escaped(&text::fake_paragraph(3)));
    }
    article.push_str("<ul>\n");
    for _ in 0..3 {
        let _ = writeln!(article, "  <li>{}</li>", escaped(&text::fake_sentence(5)));
    }
    article.push_str("</ul>\n");
    article
}

/// An article in Markdown: a heading, paragraphs, a list and a link.
#[must_use]
pub fn fake_markdown(paragraphs: usize) -> String {
    let mut article = format!("# {}\n", heading());
    for _ in 0..paragraphs {
        let _ = write!(article, "\n{}\n", text::fake_paragraph(3));
    }
    let _ = write!(article, "\n## {}\n\n", heading());
    for _ in 0..3 {
        let _ = writeln!(article, "- {}", text::fake_sentence(5));
    }
    let _ = write!(
        article,
        "\n[{}]({})\n",
        text::fake_words(2),
        super::fake_url()
    );
    article
}
