//! Languages and the dispatch from source text to facts.

mod python;

use super::facts::{FileFacts, Ref, Symbol};
use serde::{Deserialize, Serialize};
use std::ops::ControlFlow;
use std::time::{Duration, Instant};
use tree_sitter::{Language, ParseOptions, Parser, Tree};

pub const MAX_SOURCE_BYTES: usize = 1 << 20;
/// Deepest syntax nesting an extractor walks; deeper nodes are skipped and the
/// file is marked `parse_error`.
pub const MAX_DEPTH: usize = 200;
pub const PARSE_LIMIT: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Lang {
    Python,
    Java,
    C,
    Rust,
    TypeScript,
    Tsx,
    JavaScript,
    Astro,
}

pub const EXTENSIONS: &[(&str, Lang)] = &[
    ("py", Lang::Python),
    ("pyi", Lang::Python),
    ("java", Lang::Java),
    ("c", Lang::C),
    ("h", Lang::C),
    ("rs", Lang::Rust),
    ("ts", Lang::TypeScript),
    ("mts", Lang::TypeScript),
    ("cts", Lang::TypeScript),
    ("tsx", Lang::Tsx),
    ("js", Lang::JavaScript),
    ("mjs", Lang::JavaScript),
    ("cjs", Lang::JavaScript),
    ("jsx", Lang::JavaScript),
    ("astro", Lang::Astro),
];

pub fn from_path(rel: &str) -> Option<Lang> {
    let name = rel.rsplit('/').next()?;
    let (_, extension) = name.rsplit_once('.')?;
    EXTENSIONS
        .iter()
        .find(|(known, _)| *known == extension)
        .map(|(_, lang)| *lang)
}

/// Facts for one file. Never fails: problems become `FileFacts::error`.
pub fn extract(lang: Lang, source: &[u8]) -> FileFacts {
    if source.len() > MAX_SOURCE_BYTES {
        return FileFacts::failed(lang, "too_large");
    }
    let (text, valid) = match std::str::from_utf8(source) {
        Ok(text) => (std::borrow::Cow::Borrowed(text), true),
        Err(_) => (String::from_utf8_lossy(source), false),
    };
    let mut facts = if lang == Lang::Astro {
        extract_astro(&text)
    } else {
        extract_text(lang, &text)
    };
    if !valid && facts.error.is_none() {
        facts.error = Some("parse_error".to_string());
    }
    facts.lang = lang;
    facts
}

fn grammar(lang: Lang) -> Option<Language> {
    match lang {
        Lang::Python => Some(tree_sitter_python::LANGUAGE.into()),
        // Grammars for the other languages arrive with their extractors.
        _ => None,
    }
}

/// Parse with the 200 ms limit; `Err` carries the error tag.
fn parse(lang: Lang, text: &str) -> Result<Option<Tree>, &'static str> {
    let Some(language) = grammar(lang) else {
        return Ok(None);
    };
    let mut parser = Parser::new();
    parser.set_language(&language).map_err(|_| "parse_error")?;
    let start = Instant::now();
    let mut expired = false;
    let mut progress = |_: &tree_sitter::ParseState| {
        if start.elapsed() > PARSE_LIMIT {
            expired = true;
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let bytes = text.as_bytes();
    let tree = parser.parse_with_options(
        &mut |offset, _| &bytes[offset.min(bytes.len())..],
        None,
        Some(ParseOptions::new().progress_callback(&mut progress)),
    );
    match tree {
        Some(tree) => Ok(Some(tree)),
        None if expired => Err("timeout"),
        None => Err("parse_error"),
    }
}

fn extract_text(lang: Lang, text: &str) -> FileFacts {
    let tree = match parse(lang, text) {
        Ok(Some(tree)) => tree,
        Ok(None) => return FileFacts::empty(lang),
        Err(error) => return FileFacts::failed(lang, error),
    };
    let mut facts = match lang {
        Lang::Python => python::extract(&tree, text.as_bytes()),
        _ => FileFacts::empty(lang),
    };
    if tree.root_node().has_error() && facts.error.is_none() {
        facts.error = Some("parse_error".to_string());
    }
    facts
}

/// Frontmatter and `<script>` bodies, each with the line it starts on (0-based).
fn astro_segments(text: &str) -> Vec<(&str, u32)> {
    let mut segments = Vec::new();
    let mut rest_start = 0;
    if text.starts_with("---") {
        let after_open = text.find('\n').map_or(text.len(), |i| i + 1);
        let mut offset = after_open;
        for line in text[after_open..].split_inclusive('\n') {
            if line.trim_end() == "---" {
                segments.push((&text[after_open..offset], 1));
                rest_start = offset + line.len();
                break;
            }
            offset += line.len();
        }
    }
    let lower = text.to_ascii_lowercase();
    let mut at = rest_start;
    while let Some(found) = lower[at..].find("<script") {
        let tag = at + found;
        let Some(close) = lower[tag..].find('>') else {
            break;
        };
        let body_start = tag + close + 1;
        let body_end = lower[body_start..]
            .find("</script")
            .map_or(text.len(), |i| body_start + i);
        let line = text[..body_start].matches('\n').count() as u32;
        segments.push((&text[body_start..body_end], line));
        at = body_end;
    }
    segments
}

fn extract_astro(text: &str) -> FileFacts {
    let mut merged = FileFacts::empty(Lang::Astro);
    for (segment, line_offset) in astro_segments(text) {
        let part = extract_text(Lang::TypeScript, segment);
        let shift = merged.symbols.len() as u32;
        merged
            .symbols
            .extend(part.symbols.into_iter().map(|s| Symbol {
                line_start: s.line_start + line_offset,
                line_end: s.line_end + line_offset,
                parent: s.parent.map(|p| p + shift),
                ..s
            }));
        merged.refs.extend(part.refs.into_iter().map(|r| Ref {
            line: r.line + line_offset,
            from: r.from.map(|f| f + shift),
            ..r
        }));
        merged.error = merged.error.or(part.error);
    }
    merged
}
