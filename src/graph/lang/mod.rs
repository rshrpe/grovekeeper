//! Languages and the dispatch from source text to facts.

mod c;
mod java;
mod python;
mod rust;
mod ts;

use super::facts::{FileFacts, Ref, RefKind, Symbol, SymbolKind};
use serde::{Deserialize, Serialize};
use std::ops::ControlFlow;
use std::time::{Duration, Instant};
use tree_sitter::{Language, Node, ParseOptions, Parser, Tree};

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
        Lang::Java => Some(tree_sitter_java::LANGUAGE.into()),
        Lang::C => Some(tree_sitter_c::LANGUAGE.into()),
        Lang::Rust => Some(tree_sitter_rust::LANGUAGE.into()),
        Lang::TypeScript => Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()),
        Lang::Tsx => Some(tree_sitter_typescript::LANGUAGE_TSX.into()),
        Lang::JavaScript => Some(tree_sitter_javascript::LANGUAGE.into()),
        Lang::Astro => None,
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
        Lang::Java => java::extract(&tree, text.as_bytes()),
        Lang::C => c::extract(&tree, text.as_bytes()),
        Lang::Rust => rust::extract(&tree, text.as_bytes()),
        Lang::TypeScript | Lang::Tsx | Lang::JavaScript => {
            ts::extract(lang, &tree, text.as_bytes())
        }
        Lang::Astro => FileFacts::empty(lang),
    };
    if tree.root_node().has_error() && facts.error.is_none() {
        facts.error = Some("parse_error".to_string());
    }
    facts
}

/// What every extractor shares: building facts from syntax nodes.
struct Builder<'a> {
    source: &'a [u8],
    facts: FileFacts,
    /// Qualifier of top-level symbols (a Java package); empty for none.
    prefix: String,
}

impl<'a> Builder<'a> {
    fn new(lang: Lang, source: &'a [u8]) -> Self {
        Self {
            source,
            facts: FileFacts::empty(lang),
            prefix: String::new(),
        }
    }

    fn text(&self, node: Node) -> String {
        node.utf8_text(self.source).unwrap_or("").to_string()
    }

    /// Source text of a name or path with whitespace removed.
    fn squeezed(&self, node: Node) -> String {
        self.text(node)
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect()
    }

    /// False, and the file is marked `parse_error`, when `depth` passes `MAX_DEPTH`.
    fn enter(&mut self, depth: usize) -> bool {
        if depth > MAX_DEPTH {
            self.facts.error = Some("parse_error".to_string());
            return false;
        }
        true
    }

    fn kind_of(&self, symbol: Option<u32>) -> Option<SymbolKind> {
        symbol.map(|s| self.facts.symbols[s as usize].kind)
    }

    fn add_ref(&mut self, kind: RefKind, from: Option<u32>, target: String, node: Node) {
        if target.is_empty() {
            return;
        }
        self.facts.refs.push(Ref {
            kind,
            from,
            target,
            line: node.start_position().row as u32 + 1,
        });
    }

    /// A symbol named `name` inside `parent`, qualified with `separator`.
    fn add_symbol(
        &mut self,
        node: Node,
        name: String,
        kind: SymbolKind,
        parent: Option<u32>,
        separator: &str,
    ) -> u32 {
        let scope = match parent {
            Some(p) => self.facts.symbols[p as usize].qualified.as_str(),
            None => self.prefix.as_str(),
        };
        let qualified = if scope.is_empty() {
            name.clone()
        } else {
            format!("{scope}{separator}{name}")
        };
        self.add_qualified(node, name, qualified, kind, parent)
    }

    fn add_qualified(
        &mut self,
        node: Node,
        name: String,
        qualified: String,
        kind: SymbolKind,
        parent: Option<u32>,
    ) -> u32 {
        self.facts.symbols.push(Symbol {
            name,
            qualified,
            kind,
            line_start: node.start_position().row as u32 + 1,
            line_end: node.end_position().row as u32 + 1,
            parent,
        });
        self.facts.symbols.len() as u32 - 1
    }
}

/// A syntax walker: `visit` handles the node kinds a language cares about.
trait Visitor {
    /// `scope` is the enclosing symbol; `depth` counts from the root.
    fn visit(&mut self, node: Node, scope: Option<u32>, depth: usize);

    fn children(&mut self, node: Node, scope: Option<u32>, depth: usize) {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            self.visit(child, scope, depth + 1);
        }
    }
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
        // A name that merely starts with "script" is not a script tag.
        let named = lower[tag + 7..].chars().next();
        if named.is_some_and(|c| !c.is_whitespace() && c != '>' && c != '/') {
            at = tag + 7;
            continue;
        }
        let Some(close) = lower[tag..].find('>') else {
            break;
        };
        let body_start = tag + close + 1;
        let attributes = &lower[tag + 7..tag + close];
        let has_src = attributes
            .split(|c: char| c.is_whitespace() || c == '/')
            .any(|a| a == "src" || a.starts_with("src="));
        if attributes.trim_end().ends_with('/') || has_src {
            // No inline body: a self-closing tag or an external script. Skip a paired `</script>`.
            at = body_start;
            if !attributes.trim_end().ends_with('/')
                && let Some(end) = lower[at..].find("</script")
                && lower[at..at + end].trim().is_empty()
            {
                at += end;
            }
            continue;
        }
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
