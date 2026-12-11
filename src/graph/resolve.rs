//! Cross-file resolution: per-file facts become one graph.
//!
//! A reference resolves, in order, to (1) a symbol of the same file by qualified
//! then simple name, (2) a name the file's imports bind, or (3) a simple name
//! that is unique in the repository (same language family). Anything else is
//! dropped and counted as unresolved. The result depends only on the input, so
//! an incremental update equals a full build.

use super::facts::{FileFacts, RefKind, SymbolKind};
use super::lang::Lang;
use super::{Edge, EdgeKind, Graph, Node, NodeKind};
use std::collections::{BTreeSet, HashMap};

/// The facts of one source file, with its path and line count.
pub struct SourceFacts {
    pub rel: String,
    pub lines: u32,
    pub facts: FileFacts,
}

use SymbolKind::*;
const CALLABLE: &[SymbolKind] = &[Function, Method, Class, Struct];
const BASE: &[SymbolKind] = &[Class, Interface, Trait, Struct];
const TYPE: &[SymbolKind] = &[Class, Interface, Enum, Struct, Trait];
const CONTAINER: &[SymbolKind] = &[Class, Interface, Enum, Struct, Trait, Module];
const ANY: &[SymbolKind] = &[
    Module, Class, Interface, Enum, Struct, Trait, Function, Method, Field, Constant,
];

/// Which kind keeps the plain id when kinds share a qualified name (lowest first).
fn rank(kind: SymbolKind) -> u8 {
    match kind {
        Method => 0,
        Function => 1,
        Class => 2,
        Struct => 3,
        Interface => 4,
        Enum => 5,
        Trait => 6,
        Module => 7,
        Constant => 8,
        Field => 9,
    }
}

/// What a name is bound to: a whole file (module) or a symbol node.
#[derive(Clone, Copy)]
enum Target {
    File(usize),
    Symbol(usize),
}

/// What an import statement refers to.
enum Import {
    /// A whole file: its top-level names become visible.
    Module(usize),
    /// A symbol node.
    Symbol(usize),
    /// A file was found, but not the name imported from it.
    FileOnly(usize),
    /// A Java package: its files' top-level names become visible.
    Package(Vec<usize>),
}

/// Names visible in one file through its imports.
#[derive(Default)]
struct Scope {
    bindings: HashMap<String, Target>,
    visible: BTreeSet<usize>,
}

struct SymbolNode<'a> {
    file: usize,
    qualified: &'a str,
    kind: SymbolKind,
    top: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Family {
    Python,
    Java,
    C,
    Rust,
    Web,
}

fn family(lang: Lang) -> Family {
    match lang {
        Lang::Python => Family::Python,
        Lang::Java => Family::Java,
        Lang::C => Family::C,
        Lang::Rust => Family::Rust,
        Lang::TypeScript | Lang::Tsx | Lang::JavaScript | Lang::Astro => Family::Web,
    }
}

fn separator(lang: Lang) -> &'static str {
    if lang == Lang::Rust { "::" } else { "." }
}

fn segments(target: &str) -> Vec<&str> {
    target
        .split("::")
        .flat_map(|part| part.split('.'))
        .filter(|s| !s.is_empty())
        .collect()
}

/// `a/./b/../c` gives `a/c`; `None` when the path leaves the repository.
fn normalize(path: &str) -> Option<String> {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

fn parent_dir(rel: &str) -> &str {
    rel.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn join_path(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

struct Index<'a> {
    files: &'a [SourceFacts],
    nodes: Vec<Node>,
    /// For symbol nodes, by node index.
    symbols: HashMap<usize, SymbolNode<'a>>,
    file_node: Vec<usize>,
    /// Per file, per symbol: its node. Symbols of one kind and qualified name
    /// (overloads) share a node; a different kind (a Java field and method of
    /// one name) gets its own, with `#<Kind>` appended to the id.
    symbol_node: Vec<Vec<usize>>,
    /// Per file: qualified name to its nodes, one per kind.
    qualified: Vec<HashMap<&'a str, Vec<usize>>>,
    /// Per file: qualified name of a field to the first type it uses.
    field_types: Vec<HashMap<&'a str, &'a str>>,
    /// Per file: simple name to nodes, in declaration order.
    names: Vec<HashMap<&'a str, Vec<usize>>>,
    /// Per language family: simple name to nodes, in file order.
    global: HashMap<(Family, &'a str), Vec<usize>>,
    paths: HashMap<&'a str, usize>,
    basenames: HashMap<&'a str, Vec<usize>>,
    python_modules: HashMap<String, Vec<usize>>,
    java_qualified: HashMap<&'a str, usize>,
    java_packages: HashMap<String, Vec<usize>>,
}

impl<'a> Index<'a> {
    fn new(files: &'a [SourceFacts]) -> Self {
        let mut index = Index {
            files,
            nodes: Vec::new(),
            symbols: HashMap::new(),
            file_node: Vec::new(),
            symbol_node: Vec::new(),
            qualified: Vec::new(),
            field_types: Vec::new(),
            names: Vec::new(),
            global: HashMap::new(),
            paths: HashMap::new(),
            basenames: HashMap::new(),
            python_modules: HashMap::new(),
            java_qualified: HashMap::new(),
            java_packages: HashMap::new(),
        };
        for (f, file) in files.iter().enumerate() {
            index.paths.insert(&file.rel, f);
            let base = file.rel.rsplit('/').next().unwrap_or(&file.rel);
            index.basenames.entry(base).or_default().push(f);
        }
        for (f, file) in files.iter().enumerate() {
            index.add_file(f, file);
        }
        index
    }

    fn add_file(&mut self, f: usize, file: &'a SourceFacts) {
        let name = file.rel.rsplit('/').next().unwrap_or(&file.rel);
        self.file_node.push(self.nodes.len());
        self.nodes.push(Node {
            id: file.rel.clone(),
            kind: NodeKind::File,
            name: name.to_string(),
            file: file.rel.clone(),
            line_start: 1,
            line_end: file.lines,
            community: None,
            error: file.facts.error.clone(),
        });
        let lang = file.facts.lang;
        let mut qualified: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut names: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut nodes = Vec::with_capacity(file.facts.symbols.len());
        // Of several kinds sharing a qualified name, the most callable one keeps
        // the plain id, whatever the declaration order.
        let mut primary: HashMap<&str, SymbolKind> = HashMap::new();
        for symbol in &file.facts.symbols {
            let kind = primary.entry(&symbol.qualified).or_insert(symbol.kind);
            if rank(symbol.kind) < rank(*kind) {
                *kind = symbol.kind;
            }
        }
        for symbol in &file.facts.symbols {
            let same_name = qualified.entry(&symbol.qualified).or_default();
            if let Some(&node) = same_name
                .iter()
                .find(|n| self.symbols[n].kind == symbol.kind)
            {
                nodes.push(node);
                continue;
            }
            let node = self.nodes.len();
            let id = if primary[symbol.qualified.as_str()] == symbol.kind {
                format!("{}::{}", file.rel, symbol.qualified)
            } else {
                format!("{}::{}#{:?}", file.rel, symbol.qualified, symbol.kind)
            };
            same_name.push(node);
            self.nodes.push(Node {
                id,
                kind: symbol.kind.into(),
                name: symbol.name.clone(),
                file: file.rel.clone(),
                line_start: symbol.line_start,
                line_end: symbol.line_end,
                community: None,
                error: None,
            });
            self.symbols.insert(
                node,
                SymbolNode {
                    file: f,
                    qualified: &symbol.qualified,
                    kind: symbol.kind,
                    top: symbol.parent.is_none(),
                },
            );
            names.entry(&symbol.name).or_default().push(node);
            self.global
                .entry((family(lang), &symbol.name))
                .or_default()
                .push(node);
            if lang == Lang::Java {
                self.java_qualified.entry(&symbol.qualified).or_insert(node);
            }
            nodes.push(node);
        }
        if lang == Lang::Java
            && let Some(top) = file.facts.symbols.iter().find(|s| s.parent.is_none())
            && let Some(package) = top
                .qualified
                .strip_suffix(top.name.as_str())
                .and_then(|p| p.strip_suffix('.'))
        {
            self.java_packages
                .entry(package.to_string())
                .or_default()
                .push(f);
        }
        if lang == Lang::Python {
            for module in self.python_names(&file.rel) {
                let entry = self.python_modules.entry(module).or_default();
                if !entry.contains(&f) {
                    entry.push(f);
                }
            }
        }
        let mut field_types: HashMap<&str, &str> = HashMap::new();
        for reference in &file.facts.refs {
            if reference.kind == RefKind::TypeUse
                && let Some(field) = reference.from.map(|i| &file.facts.symbols[i as usize])
                && field.kind == Field
            {
                field_types
                    .entry(&field.qualified)
                    .or_insert(&reference.target);
            }
        }
        self.symbol_node.push(nodes);
        self.qualified.push(qualified);
        self.field_types.push(field_types);
        self.names.push(names);
    }

    /// Dotted module names of a Python file: its path from the repository root,
    /// and its path from the nearest directory that is not a package.
    fn python_names(&self, rel: &str) -> Vec<String> {
        let stem = rel
            .strip_suffix(".py")
            .or_else(|| rel.strip_suffix(".pyi"))
            .unwrap_or(rel);
        let mut parts: Vec<&str> = stem.split('/').collect();
        if parts.last() == Some(&"__init__") {
            parts.pop();
        }
        if parts.is_empty() {
            return Vec::new();
        }
        let mut first = parts.len() - 1;
        while first > 0 {
            let dir = parts[..first].join("/");
            let package = ["__init__.py", "__init__.pyi"]
                .iter()
                .any(|init| self.paths.contains_key(join_path(&dir, init).as_str()));
            if !package {
                break;
            }
            first -= 1;
        }
        let mut names = vec![parts.join(".")];
        if first > 0 {
            names.push(parts[first..].join("."));
        }
        names
    }

    fn lang(&self, f: usize) -> Lang {
        self.files[f].facts.lang
    }

    fn kind_ok(&self, node: usize, kinds: &[SymbolKind]) -> bool {
        self.symbols
            .get(&node)
            .is_some_and(|s| kinds.contains(&s.kind))
    }

    /// The node of file `f` with this qualified name and one of `kinds`.
    fn by_qualified(&self, f: usize, name: &str, kinds: &[SymbolKind]) -> Option<usize> {
        self.qualified[f]
            .get(name)?
            .iter()
            .copied()
            .find(|n| self.kind_ok(*n, kinds))
    }

    /// A symbol of file `f` named by `segs`: exact qualified name, else one whose
    /// qualified name ends with them. A single segment must have one of `kinds`.
    fn in_file(&self, f: usize, segs: &[&str], kinds: &[SymbolKind]) -> Option<usize> {
        let sep = separator(self.lang(f));
        let joined = segs.join(sep);
        let kinds = if segs.len() == 1 { kinds } else { ANY };
        if let Some(node) = self.by_qualified(f, &joined, kinds) {
            return Some(node);
        }
        let suffix = format!("{sep}{joined}");
        self.names[f]
            .get(segs.last()?)?
            .iter()
            .copied()
            .find(|n| self.kind_ok(*n, kinds) && self.symbols[n].qualified.ends_with(&suffix))
    }

    /// `rest` inside a bound target, of one of `kinds`.
    fn member(&self, target: Target, rest: &[&str], kinds: &[SymbolKind]) -> Option<usize> {
        match target {
            Target::Symbol(node) => {
                let symbol = &self.symbols[&node];
                let sep = separator(self.lang(symbol.file));
                let name = format!("{}{sep}{}", symbol.qualified, rest.join(sep));
                self.by_qualified(symbol.file, &name, kinds)
            }
            Target::File(f) => self.in_file(f, rest, kinds),
        }
    }

    /// A top-level, non-method symbol of file `f` named `name`.
    fn top_level(&self, f: usize, name: &str, kinds: &[SymbolKind]) -> Option<usize> {
        self.names[f].get(name)?.iter().copied().find(|n| {
            let s = &self.symbols[n];
            s.top && s.kind != Method && kinds.contains(&s.kind)
        })
    }

    /// The types enclosing `from`, innermost first: symbol index and qualified
    /// name. A Rust method whose type is declared elsewhere gives `Type` from
    /// `Type::method`, without an index.
    fn owners(&self, f: usize, from: Option<u32>) -> Vec<(Option<u32>, &'a str)> {
        let symbols = &self.files[f].facts.symbols;
        let mut owners = Vec::new();
        let mut current = from;
        let mut method = None;
        for _ in 0..symbols.len() {
            let Some(index) = current else { break };
            let symbol = &symbols[index as usize];
            if TYPE.contains(&symbol.kind) {
                owners.push((Some(index), symbol.qualified.as_str()));
            }
            if symbol.kind == Method && method.is_none() {
                method = Some(symbol);
            }
            current = symbol.parent;
        }
        if owners.is_empty()
            && let Some((owner, _)) =
                method.and_then(|m| m.qualified.rsplit_once(separator(self.lang(f))))
        {
            owners.push((None, owner));
        }
        owners
    }

    fn import(&self, f: usize, from: Option<u32>, target: &str) -> Option<Import> {
        match self.lang(f) {
            Lang::Python => self.python_import(f, target),
            Lang::Java => self.java_import(target),
            Lang::Rust => self.rust_path(f, from, target),
            Lang::C => self.c_include(f, target),
            Lang::TypeScript | Lang::Tsx | Lang::JavaScript | Lang::Astro => {
                self.web_import(f, target)
            }
        }
    }

    /// The file `f` imports `rest` from.
    fn import_from(&self, file: usize, rest: &[&str]) -> Import {
        if rest.is_empty() {
            return Import::Module(file);
        }
        match self.member(Target::File(file), rest, ANY) {
            Some(node) => Import::Symbol(node),
            None => Import::FileOnly(file),
        }
    }

    fn python_file(&self, parts: &[&str]) -> Option<usize> {
        let base = parts.join("/");
        ["py", "pyi"].iter().find_map(|ext| {
            self.paths
                .get(format!("{base}.{ext}").as_str())
                .or_else(|| self.paths.get(format!("{base}/__init__.{ext}").as_str()))
                .copied()
        })
    }

    /// `a.b.c` (module path, maybe ending in a name) or relative `.x`, `..pkg.mod`.
    fn python_import(&self, f: usize, target: &str) -> Option<Import> {
        let dots = target.chars().take_while(|c| *c == '.').count();
        if dots == 0 {
            let parts: Vec<&str> = target.split('.').collect();
            return (1..=parts.len()).rev().find_map(|k| {
                let file = *self.python_modules.get(&parts[..k].join("."))?.first()?;
                Some(self.import_from(file, &parts[k..]))
            });
        }
        let mut parts: Vec<&str> = parent_dir(&self.files[f].rel)
            .split('/')
            .filter(|p| !p.is_empty())
            .collect();
        for _ in 1..dots {
            parts.pop()?;
        }
        let base = parts.len();
        parts.extend(target[dots..].split('.').filter(|p| !p.is_empty()));
        (base.max(1)..=parts.len()).rev().find_map(|k| {
            let file = self.python_file(&parts[..k])?;
            Some(self.import_from(file, &parts[k..]))
        })
    }

    /// `pkg.Class`, `pkg.Class.member` (static) or `pkg` (wildcard).
    fn java_import(&self, target: &str) -> Option<Import> {
        let parts: Vec<&str> = target.split('.').collect();
        for k in (1..=parts.len()).rev() {
            if let Some(&node) = self.java_qualified.get(parts[..k].join(".").as_str()) {
                let member = self.member(Target::Symbol(node), &parts[k..], ANY);
                return Some(Import::Symbol(if k == parts.len() {
                    node
                } else {
                    member.unwrap_or(node)
                }));
            }
        }
        self.java_packages
            .get(target)
            .map(|files| Import::Package(files.clone()))
    }

    /// The crate's `src/` prefix of a Rust file and the module path of `from` in it.
    fn rust_module(&self, f: usize, from: Option<u32>) -> (String, Vec<&'a str>) {
        let rel = self.files[f].rel.as_str();
        let parts: Vec<&str> = rel.split('/').collect();
        let (prefix, rest) = match parts.iter().rposition(|p| *p == "src") {
            Some(i) => (parts[..=i].join("/"), &parts[i + 1..]),
            None => (String::new(), &parts[..]),
        };
        let mut module: Vec<&str> = rest.to_vec();
        if let Some(last) = module.last_mut() {
            *last = last.strip_suffix(".rs").unwrap_or(last);
        }
        if module.last() == Some(&"mod") || matches!(module.as_slice(), ["lib"] | ["main"]) {
            module.pop();
        }
        // Inline `mod m { … }` blocks around the reference.
        let symbols = &self.files[f].facts.symbols;
        let mut current = from;
        for _ in 0..symbols.len() {
            let Some(index) = current else { break };
            let symbol = &symbols[index as usize];
            if symbol.kind == Module {
                module.extend(symbol.qualified.split("::"));
                break;
            }
            current = symbol.parent;
        }
        (prefix, module)
    }

    fn rust_file(&self, prefix: &str, module: &[&str]) -> Option<usize> {
        let candidates = if module.is_empty() {
            vec![join_path(prefix, "lib.rs"), join_path(prefix, "main.rs")]
        } else {
            let base = join_path(prefix, &module.join("/"));
            vec![format!("{base}.rs"), format!("{base}/mod.rs")]
        };
        candidates
            .iter()
            .find_map(|path| self.paths.get(path.as_str()).copied())
    }

    /// `crate::a::B`, `super::x`, `self::m::C` or a path starting with a child module.
    fn rust_path(&self, f: usize, from: Option<u32>, target: &str) -> Option<Import> {
        let parts: Vec<&str> = target.split("::").collect();
        let (prefix, mut base) = self.rust_module(f, from);
        let mut skip = 0;
        match parts[0] {
            "crate" => {
                base.clear();
                skip = 1;
            }
            "self" => skip = 1,
            "super" => {
                while parts.get(skip) == Some(&"super") {
                    base.pop()?;
                    skip += 1;
                }
            }
            _ => {}
        }
        let bare = skip == 0;
        let own = base.len();
        let mut full = base;
        full.extend(&parts[skip..]);
        for k in (0..=full.len()).rev() {
            let Some(file) = self.rust_file(&prefix, &full[..k]) else {
                continue;
            };
            let rest = &full[k..];
            let found = (1..=rest.len())
                .rev()
                .find_map(|j| self.by_qualified(file, &rest[..j].join("::"), ANY));
            return match found {
                Some(node) => Some(Import::Symbol(node)),
                // A bare path that is not a child module is an external crate.
                None if bare && k <= own => None,
                None if rest.is_empty() => Some(Import::Module(file)),
                None => Some(Import::FileOnly(file)),
            };
        }
        None
    }

    /// `#include "x.h"`: relative to the includer, else a unique file name.
    fn c_include(&self, f: usize, target: &str) -> Option<Import> {
        let relative = normalize(&join_path(parent_dir(&self.files[f].rel), target));
        if let Some(&file) = relative.as_deref().and_then(|p| self.paths.get(p)) {
            return Some(Import::Module(file));
        }
        let name = target.rsplit('/').next()?;
        match self.basenames.get(name)?.as_slice() {
            [file] => Some(Import::Module(*file)),
            _ => None,
        }
    }

    /// A relative specifier, with or without extension, or a directory's `index.*`.
    fn web_import(&self, f: usize, target: &str) -> Option<Import> {
        let relative = target == "."
            || target == ".."
            || target.starts_with("./")
            || target.starts_with("../");
        if !relative {
            return None;
        }
        let path = normalize(&join_path(parent_dir(&self.files[f].rel), target))?;
        const EXTENSIONS: &[&str] = &[
            "ts", "tsx", "d.ts", "js", "jsx", "mjs", "cjs", "mts", "cts", "astro",
        ];
        let mut candidates = vec![path.clone()];
        // TypeScript sources are imported by their compiled `.js` names.
        for (js, ts) in [("js", "ts"), ("jsx", "tsx"), ("mjs", "mts"), ("cjs", "cts")] {
            if let Some(stem) = path.strip_suffix(&format!(".{js}")) {
                candidates.push(format!("{stem}.{ts}"));
                if js == "js" {
                    candidates.push(format!("{stem}.tsx"));
                }
            }
        }
        candidates.extend(EXTENSIONS.iter().map(|ext| format!("{path}.{ext}")));
        candidates.extend(
            EXTENSIONS
                .iter()
                .map(|ext| join_path(&path, &format!("index.{ext}"))),
        );
        candidates
            .iter()
            .find_map(|c| self.paths.get(c.as_str()))
            .map(|&file| Import::Module(file))
    }

    /// Resolve a call, base or type reference of file `f` made inside `from`.
    /// `typed` allows `field.member` to go through the field's declared type.
    fn resolve(
        &self,
        f: usize,
        scope: &Scope,
        from: Option<u32>,
        target: &str,
        kinds: &[SymbolKind],
        typed: bool,
    ) -> Option<usize> {
        let lang = self.lang(f);
        let sep = separator(lang);
        // A Rust path through modules (`crate::a::f`, `store::load`, `super::X`).
        if lang == Lang::Rust
            && target.contains("::")
            && let Some(Import::Symbol(node)) = self.rust_path(f, from, target)
        {
            return Some(node);
        }
        let all = segments(target);
        let mut segs = all.as_slice();
        if segs.is_empty() {
            return None;
        }
        let owners = self.owners(f, from);
        let owner = owners.first().map(|(_, name)| *name);
        // `super.m()`: `m` of a type the enclosing type extends, else nothing.
        if target.starts_with("super.") {
            let Some(&(Some(index), _)) = owners.first() else {
                return None;
            };
            if segs.len() == 1 {
                return None;
            }
            return self.files[f]
                .facts
                .refs
                .iter()
                .filter(|r| r.kind == RefKind::Inherit && r.from == Some(index))
                .find_map(|r| {
                    let base = self.resolve(f, scope, Some(index), &r.target, BASE, false)?;
                    self.member(Target::Symbol(base), &segs[1..], kinds)
                });
        }
        let receiver = ["self.", "this.", "cls.", "Self::"]
            .iter()
            .any(|p| target.starts_with(p));
        if receiver {
            if segs.len() == 1 {
                return None;
            }
            if let Some(owner) = owner {
                let name = format!("{owner}{sep}{}", segs[1..].join(sep));
                if let Some(node) = self.by_qualified(f, &name, kinds) {
                    return Some(node);
                }
            }
            segs = &segs[1..];
        }
        // `field.member`: the member of the field's declared type, or nothing
        // when that type is not in the repository.
        if typed
            && segs.len() > 1
            && let Some(owner) = owner
            && let Some(ty) = self.field_types[f].get(format!("{owner}{sep}{}", segs[0]).as_str())
        {
            let ty = self.resolve(f, scope, from, ty, TYPE, false)?;
            return self.member(Target::Symbol(ty), &segs[1..], kinds);
        }
        // (1) The same file: the exact qualified name; in Java, where a bare
        // name means `this.name`, members of the enclosing types, innermost
        // first; then any qualified name ending with the target.
        let joined = segs.join(sep);
        let exact_kinds = if segs.len() == 1 { kinds } else { ANY };
        if let Some(node) = self.by_qualified(f, &joined, exact_kinds) {
            return Some(node);
        }
        if lang == Lang::Java
            && let Some(node) = owners.iter().find_map(|(_, owner)| {
                self.by_qualified(f, &format!("{owner}{sep}{joined}"), kinds)
            })
        {
            return Some(node);
        }
        if let Some(node) = self.in_file(f, segs, kinds) {
            return Some(node);
        }
        // (2) Names bound by imports, longest dotted prefix first. A member a
        // repository type or module lacks is not looked for elsewhere.
        for k in (1..=segs.len()).rev() {
            let Some(&bound) = scope.bindings.get(&segs[..k].join(".")) else {
                continue;
            };
            return match bound {
                Target::Symbol(node) if k == segs.len() => Some(node),
                _ if k == segs.len() => None,
                _ => self.member(bound, &segs[k..], kinds),
            };
        }
        if let [name] = segs {
            if let Some(node) = scope
                .visible
                .iter()
                .find_map(|&file| self.top_level(file, name, kinds))
            {
                return Some(node);
            }
        } else if let Some(head) = self.resolve(f, scope, from, segs[0], CONTAINER, false) {
            return self.member(Target::Symbol(head), &segs[1..], kinds);
        }
        // (3) A name unique in the repository.
        let candidates = self.global.get(&(family(lang), *segs.last()?))?;
        let mut matching = candidates.iter().filter(|n| self.kind_ok(**n, kinds));
        let first = *matching.next()?;
        matching.next().is_none().then_some(first)
    }

    /// The names file `f` imports, and the `Imports` edges it adds.
    fn scope(&self, f: usize, edges: &mut BTreeSet<(usize, usize, EdgeKind)>) -> (Scope, u32) {
        let file = &self.files[f];
        let lang = file.facts.lang;
        let mut scope = Scope::default();
        let mut unresolved = 0;
        if lang == Lang::Java {
            let package = self
                .java_packages
                .iter()
                .find(|(_, files)| files.contains(&f));
            if let Some((_, files)) = package {
                scope.visible.extend(files.iter().filter(|&&g| g != f));
            }
        }
        for reference in file.facts.refs.iter().filter(|r| r.kind == RefKind::Import) {
            let Some(import) = self.import(f, reference.from, &reference.target) else {
                unresolved += 1;
                continue;
            };
            let bound = match import {
                Import::Module(g) => {
                    scope.visible.insert(g);
                    Some((g, Target::File(g)))
                }
                Import::Symbol(node) => Some((self.symbols[&node].file, Target::Symbol(node))),
                Import::FileOnly(g) => {
                    if g != f {
                        edges.insert((self.file_node[f], self.file_node[g], EdgeKind::Imports));
                    }
                    None
                }
                Import::Package(files) => {
                    scope.visible.extend(files.into_iter().filter(|&g| g != f));
                    None
                }
            };
            let Some((g, target)) = bound else { continue };
            if g != f {
                edges.insert((self.file_node[f], self.file_node[g], EdgeKind::Imports));
            }
            if matches!(lang, Lang::Python | Lang::Java | Lang::Rust) {
                let last = reference
                    .target
                    .rsplit(['.', ':'])
                    .next()
                    .unwrap_or_default();
                for key in [last, reference.target.as_str()] {
                    if !key.is_empty() {
                        scope.bindings.entry(key.to_string()).or_insert(target);
                    }
                }
            }
        }
        scope.visible.remove(&f);
        (scope, unresolved)
    }
}

/// Build the graph of a worktree from the facts of its files (sorted by path).
pub fn assemble(files: &[SourceFacts]) -> Graph {
    let index = Index::new(files);
    let mut edges: BTreeSet<(usize, usize, EdgeKind)> = BTreeSet::new();
    let mut unresolved = 0;
    for (f, file) in files.iter().enumerate() {
        let source = |from: Option<u32>| match from {
            Some(symbol) => index.symbol_node[f][symbol as usize],
            None => index.file_node[f],
        };
        for (s, symbol) in file.facts.symbols.iter().enumerate() {
            let child = index.symbol_node[f][s];
            let parent = source(symbol.parent);
            if parent != child {
                edges.insert((parent, child, EdgeKind::Contains));
            }
        }
        let (scope, missing) = index.scope(f, &mut edges);
        unresolved += missing;
        for reference in &file.facts.refs {
            let (kinds, kind) = match reference.kind {
                RefKind::Import => continue,
                RefKind::Call => (CALLABLE, EdgeKind::Calls),
                RefKind::Inherit => (BASE, EdgeKind::Inherits),
                RefKind::TypeUse => (TYPE, EdgeKind::Uses),
            };
            let Some(target) =
                index.resolve(f, &scope, reference.from, &reference.target, kinds, true)
            else {
                unresolved += 1;
                continue;
            };
            let from = source(reference.from);
            if from != target {
                edges.insert((from, target, kind));
            }
        }
    }
    let nodes = &index.nodes;
    let mut edges: Vec<Edge> = edges
        .into_iter()
        .map(|(from, to, kind)| Edge {
            from: nodes[from].id.clone(),
            to: nodes[to].id.clone(),
            kind,
        })
        .collect();
    edges.sort();
    let mut nodes = index.nodes;
    nodes.sort_by(|a, b| a.id.cmp(&b.id));
    Graph {
        nodes,
        edges,
        unresolved,
    }
}
