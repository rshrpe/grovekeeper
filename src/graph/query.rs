//! The graph query tools and the gate every one of them passes through:
//! consent, an up-to-date graph, the query, then consent and sources checked
//! again so an answer is withheld if either changed while it ran.

use super::store::{self, Stored};
use super::{Edge, EdgeKind, Graph, Node, NodeKind, State};
use crate::policy::{self, Denied, SessionMode};
use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;
use std::io::{BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};

pub const TOOLS: [&str; 11] = [
    "query_graph",
    "get_node",
    "get_neighbors",
    "get_community",
    "god_nodes",
    "graph_stats",
    "shortest_path",
    "import_cycles",
    "affected",
    "get_section",
    "diff",
];

const MAX_NEIGHBOURS_PER_HIT: usize = 10;
const MAX_COMMUNITY_MEMBERS: usize = 200;
const MAX_LIMIT: usize = 200;
pub const MAX_SECTION_LINES: usize = 400;
const MAX_SECTION_BYTES: u64 = 1 << 20;
pub const MAX_AFFECTED_DEPTH: usize = 10;
pub const MAX_PATH_DEPTH: usize = 50;
pub const MAX_NEIGHBOUR_DEPTH: usize = 2;

/// A failure reported as `{"error": kind, "reason": text}` (exit status 1).
#[derive(Debug)]
pub struct Failure {
    pub kind: &'static str,
    pub reason: String,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for Failure {}

fn fail(kind: &'static str, reason: impl Into<String>) -> anyhow::Error {
    Failure {
        kind,
        reason: reason.into(),
    }
    .into()
}

fn withheld(reason: &str) -> anyhow::Error {
    fail("withheld", reason)
}

fn parse<T: DeserializeOwned>(args: Value) -> Result<T> {
    let args = if args.is_null() { json!({}) } else { args };
    serde_json::from_value(args).map_err(|e| fail("bad_args", e.to_string()))
}

/// Run `tool` for the worktree containing `path`. Denied by consent ⇒ `Denied`.
pub fn run(
    tool: &str,
    path: &Path,
    args: Value,
    session: SessionMode,
    once: bool,
) -> Result<Value> {
    if !TOOLS.contains(&tool) {
        return Err(fail("bad_args", format!("unknown tool {tool}")));
    }
    gated(path, session, once, |root, stored| {
        if tool == "diff" {
            diff(root, stored, parse(args)?, session)
        } else {
            execute(tool, root, stored, args)
        }
    })
}

/// The gate: consent, `ensure`, load, `f`, then consent and sources again.
fn gated<T>(
    path: &Path,
    session: SessionMode,
    once: bool,
    f: impl FnOnce(&Path, &Stored) -> Result<T>,
) -> Result<T> {
    let root = policy::require_graph(path, session, once)?.worktree_root;
    // `ensure` refuses a tracked `.grovekeeper/` before it touches anything.
    if let Err(error) = super::ensure(&root, None) {
        if error.downcast_ref::<super::SourcesChanged>().is_some() {
            return Err(withheld("sources kept changing while the graph was built"));
        }
        return Err(error);
    }
    let stored = store::load(&root).ok_or_else(|| anyhow!("no graph after ensure"))?;
    let result = f(&root, &stored);
    // Checked on the error path too: a consent change or an edit mid-query wins.
    match policy::require_graph(path, session, once) {
        Ok(policy) if policy.worktree_root == root => {}
        _ => return Err(withheld("consent changed while the query ran")),
    }
    if store::check_untracked(&root).is_err() {
        return Err(withheld("the graph directory became tracked"));
    }
    if super::compare(&root, &stored)?.state != State::Fresh {
        return Err(withheld("sources changed while the query ran"));
    }
    result
}

/// One tool against an already loaded graph. `diff` is handled by `run`.
pub fn execute(tool: &str, root: &Path, stored: &Stored, args: Value) -> Result<Value> {
    let ix = Index::new(&stored.graph);
    match tool {
        "query_graph" => query_graph(&ix, parse(args)?),
        "get_node" => get_node(&ix, parse(args)?),
        "get_neighbors" => get_neighbors(&ix, parse(args)?),
        "get_community" => get_community(&ix, stored, parse(args)?),
        "god_nodes" => god_nodes(&ix, stored, parse(args)?),
        "graph_stats" => {
            parse::<NoArgs>(args)?;
            Ok(graph_stats(root, stored))
        }
        "shortest_path" => shortest_path(&ix, parse(args)?),
        "import_cycles" => {
            parse::<NoArgs>(args)?;
            Ok(json!({ "cycles": stored.analysis.import_cycles }))
        }
        "affected" => affected(&ix, root, parse(args)?),
        "get_section" => get_section(&ix, root, parse(args)?),
        other => Err(fail("bad_args", format!("unknown tool {other}"))),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

/// The graph with adjacency by edge index.
struct Index<'a> {
    graph: &'a Graph,
    pos: HashMap<&'a str, usize>,
    out: Vec<Vec<usize>>,
    inc: Vec<Vec<usize>>,
    degree: Vec<u32>,
}

impl<'a> Index<'a> {
    fn new(graph: &'a Graph) -> Self {
        let pos: HashMap<&str, usize> = graph
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.id.as_str(), i))
            .collect();
        let n = graph.nodes.len();
        let (mut out, mut inc) = (vec![Vec::new(); n], vec![Vec::new(); n]);
        let mut degree = vec![0u32; n];
        for (e, edge) in graph.edges.iter().enumerate() {
            let (Some(&a), Some(&b)) = (pos.get(edge.from.as_str()), pos.get(edge.to.as_str()))
            else {
                continue;
            };
            out[a].push(e);
            inc[b].push(e);
            if edge.kind != EdgeKind::Contains && a != b {
                degree[a] += 1;
                degree[b] += 1;
            }
        }
        Index {
            graph,
            pos,
            out,
            inc,
            degree,
        }
    }

    fn node(&self, i: usize) -> &'a Node {
        &self.graph.nodes[i]
    }

    fn edge(&self, e: usize) -> &'a Edge {
        &self.graph.edges[e]
    }

    fn other(&self, e: usize, from: usize) -> usize {
        let edge = self.edge(e);
        let to = self.pos[edge.to.as_str()];
        if to == from {
            self.pos[edge.from.as_str()]
        } else {
            to
        }
    }

    /// A node by id, else by a name that is unique.
    fn find(&self, key: &str) -> Result<usize> {
        if let Some(&i) = self.pos.get(key) {
            return Ok(i);
        }
        let named: Vec<usize> = (0..self.graph.nodes.len())
            .filter(|&i| self.node(i).name == key)
            .collect();
        match named.as_slice() {
            [] => Err(fail("not_found", format!("no node {key}"))),
            [one] => Ok(*one),
            many => {
                let ids: Vec<&str> = many
                    .iter()
                    .take(10)
                    .map(|&i| self.node(i).id.as_str())
                    .collect();
                Err(fail(
                    "ambiguous",
                    format!("{} nodes are named {key}: {}", many.len(), ids.join(", ")),
                ))
            }
        }
    }

    fn brief(&self, i: usize) -> Value {
        let n = self.node(i);
        json!({ "id": n.id, "kind": n.kind, "name": n.name, "file": n.file })
    }
}

fn cap(limit: usize) -> usize {
    limit.clamp(1, MAX_LIMIT)
}

// --- query_graph ---

fn d20() -> usize {
    20
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueryGraph {
    question: String,
    #[serde(default = "d20")]
    limit: usize,
}

/// Lowercase terms from words, snake_case and camelCase.
fn terms(question: &str) -> Vec<String> {
    let mut out = BTreeSet::new();
    for word in question.split(|c: char| !c.is_alphanumeric()) {
        let mut part = String::new();
        let mut prev: Option<char> = None;
        let chars: Vec<char> = word.chars().collect();
        for (k, &c) in chars.iter().enumerate() {
            let boundary = c.is_uppercase()
                && (prev.is_some_and(|p| p.is_lowercase() || p.is_ascii_digit())
                    || (prev.is_some_and(char::is_uppercase)
                        && chars.get(k + 1).is_some_and(|n| n.is_lowercase())));
            if boundary && !part.is_empty() {
                out.insert(std::mem::take(&mut part).to_lowercase());
            }
            part.push(c);
            prev = Some(c);
        }
        if !part.is_empty() {
            out.insert(part.to_lowercase());
        }
    }
    out.into_iter().collect()
}

fn query_graph(ix: &Index, args: QueryGraph) -> Result<Value> {
    let terms = terms(&args.question);
    let mut hits: Vec<(u32, usize)> = Vec::new();
    for (i, node) in ix.graph.nodes.iter().enumerate() {
        let (name, file) = (node.name.to_lowercase(), node.file.to_lowercase());
        let score: u32 = terms
            .iter()
            .map(|t| {
                3 * u32::from(name.contains(t.as_str())) + u32::from(file.contains(t.as_str()))
            })
            .sum();
        if score > 0 {
            hits.push((score, i));
        }
    }
    hits.sort_by(|a, b| {
        (b.0, ix.degree[b.1])
            .cmp(&(a.0, ix.degree[a.1]))
            .then_with(|| ix.node(a.1).id.cmp(&ix.node(b.1).id))
    });
    let results: Vec<Value> = hits
        .into_iter()
        .take(cap(args.limit))
        .map(|(score, i)| {
            let mut neighbours: Vec<usize> = Vec::new();
            for &e in ix.out[i].iter().chain(&ix.inc[i]) {
                let other = ix.other(e, i);
                if other != i && !neighbours.contains(&other) {
                    neighbours.push(other);
                }
            }
            neighbours.sort_by_key(|&j| (std::cmp::Reverse(ix.degree[j]), j));
            let neighbours: Vec<Value> = neighbours
                .into_iter()
                .take(MAX_NEIGHBOURS_PER_HIT)
                .map(|j| ix.brief(j))
                .collect();
            let mut v = ix.brief(i);
            v["score"] = json!(score);
            v["degree"] = json!(ix.degree[i]);
            v["neighbors"] = json!(neighbours);
            v
        })
        .collect();
    Ok(json!({ "terms": terms, "results": results }))
}

// --- get_node ---

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetNode {
    id_or_name: String,
}

fn edge_view(ix: &Index, i: usize, edges: &[usize], limit: usize) -> Vec<Value> {
    edges
        .iter()
        .take(limit)
        .map(|&e| {
            let other = ix.other(e, i);
            json!({ "kind": ix.edge(e).kind, "node": ix.brief(other) })
        })
        .collect()
}

fn get_node(ix: &Index, args: GetNode) -> Result<Value> {
    let i = ix.find(&args.id_or_name)?;
    Ok(json!({
        "node": ix.node(i),
        "degree": ix.degree[i],
        "out": edge_view(ix, i, &ix.out[i], 50),
        "in": edge_view(ix, i, &ix.inc[i], 50),
        "out_count": ix.out[i].len(),
        "in_count": ix.inc[i].len(),
    }))
}

// --- get_neighbors ---

fn d1() -> usize {
    1
}
fn d50() -> usize {
    50
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetNeighbors {
    id: String,
    direction: Option<String>,
    edge_kinds: Option<Vec<String>>,
    #[serde(default = "d1")]
    depth: usize,
    #[serde(default = "d50")]
    limit: usize,
}

fn edge_kind(name: &str) -> Result<EdgeKind> {
    [
        EdgeKind::Contains,
        EdgeKind::Imports,
        EdgeKind::Calls,
        EdgeKind::Inherits,
        EdgeKind::Uses,
    ]
    .into_iter()
    .find(|k| format!("{k:?}").eq_ignore_ascii_case(name))
    .ok_or_else(|| fail("bad_args", format!("unknown edge kind {name}")))
}

fn get_neighbors(ix: &Index, args: GetNeighbors) -> Result<Value> {
    let (follow_out, follow_in) = match args.direction.as_deref().unwrap_or("both") {
        "both" => (true, true),
        "out" => (true, false),
        "in" => (false, true),
        other => {
            return Err(fail(
                "bad_args",
                format!("direction is {other}; use both, in or out"),
            ));
        }
    };
    let kinds: Option<Vec<EdgeKind>> = args
        .edge_kinds
        .as_ref()
        .map(|names| names.iter().map(|n| edge_kind(n)).collect())
        .transpose()?;
    let start = ix.find(&args.id)?;
    let depth = args.depth.clamp(1, MAX_NEIGHBOUR_DEPTH);
    let limit = cap(args.limit);
    let mut seen = HashSet::from([start]);
    let mut frontier = vec![start];
    let mut found = Vec::new();
    'levels: for level in 1..=depth {
        let mut next = Vec::new();
        for &from in &frontier {
            let mut edges: Vec<(usize, bool)> = Vec::new();
            if follow_out {
                edges.extend(ix.out[from].iter().map(|&e| (e, true)));
            }
            if follow_in {
                edges.extend(ix.inc[from].iter().map(|&e| (e, false)));
            }
            for (e, outgoing) in edges {
                let kind = ix.edge(e).kind;
                if kinds.as_ref().is_some_and(|k| !k.contains(&kind)) {
                    continue;
                }
                let other = ix.other(e, from);
                if !seen.insert(other) {
                    continue;
                }
                if found.len() >= limit {
                    break 'levels;
                }
                let mut v = ix.brief(other);
                v["depth"] = json!(level);
                v["edge"] = json!(kind);
                v["direction"] = json!(if outgoing { "out" } else { "in" });
                v["via"] = json!(ix.node(from).id);
                found.push(v);
                next.push(other);
            }
        }
        frontier = next;
    }
    Ok(json!({ "id": ix.node(start).id, "neighbors": found }))
}

// --- get_community ---

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetCommunity {
    id_or_node: Value,
}

fn get_community(ix: &Index, stored: &Stored, args: GetCommunity) -> Result<Value> {
    let community = match &args.id_or_node {
        Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
        Value::String(key) => match ix.find(key) {
            Ok(i) => Some(
                ix.node(i)
                    .community
                    .ok_or_else(|| fail("not_found", format!("{key} belongs to no community")))?,
            ),
            Err(error) => match key.parse::<u32>() {
                Ok(n) => Some(n),
                Err(_) => return Err(error),
            },
        },
        _ => None,
    }
    .ok_or_else(|| fail("bad_args", "id_or_node is a community number or a node"))?;
    let info = stored
        .analysis
        .communities
        .iter()
        .find(|c| c.id == community)
        .ok_or_else(|| fail("not_found", format!("no community {community}")))?;
    let mut members: Vec<usize> = (0..ix.graph.nodes.len())
        .filter(|&i| ix.node(i).community == Some(community))
        .collect();
    members.sort_by_key(|&i| (std::cmp::Reverse(ix.degree[i]), i));
    let total = members.len();
    let members: Vec<Value> = members
        .into_iter()
        .take(MAX_COMMUNITY_MEMBERS)
        .map(|i| ix.brief(i))
        .collect();
    Ok(json!({
        "id": info.id,
        "label": info.label,
        "size": info.size,
        "truncated": total > MAX_COMMUNITY_MEMBERS,
        "members": members,
    }))
}

// --- god_nodes ---

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GodNodes {
    #[serde(default = "d20")]
    limit: usize,
}

fn god_nodes(ix: &Index, stored: &Stored, args: GodNodes) -> Result<Value> {
    let nodes: Vec<Value> = stored
        .analysis
        .god_nodes
        .iter()
        .take(cap(args.limit))
        .filter_map(|id| ix.pos.get(id.as_str()))
        .map(|&i| {
            let mut v = ix.brief(i);
            v["degree"] = json!(ix.degree[i]);
            v
        })
        .collect();
    Ok(json!({ "god_nodes": nodes }))
}

// --- graph_stats ---

fn graph_stats(root: &Path, stored: &Stored) -> Value {
    let graph = &stored.graph;
    let mut nodes: BTreeMap<NodeKind, usize> = BTreeMap::new();
    for n in &graph.nodes {
        *nodes.entry(n.kind).or_default() += 1;
    }
    let mut edges: BTreeMap<EdgeKind, usize> = BTreeMap::new();
    for e in &graph.edges {
        *edges.entry(e.kind).or_default() += 1;
    }
    let errors: Vec<Value> = graph
        .nodes
        .iter()
        .filter_map(|n| {
            n.error
                .as_ref()
                .map(|e| json!({ "file": n.id, "error": e }))
        })
        .collect();
    json!({
        "nodes": graph.nodes.len(),
        "edges": graph.edges.len(),
        "nodes_by_kind": nodes,
        "edges_by_kind": edges,
        "unresolved": graph.unresolved,
        "files_with_errors": errors.len(),
        "errors": errors.into_iter().take(50).collect::<Vec<_>>(),
        "communities": stored.analysis.communities.len(),
        "built_at": stored.built_at,
        "head": stored.head,
        "branch": stored.branch,
        "ignore_file": super::files::ignore_rules(root).1,
    })
}

// --- shortest_path ---

fn d8() -> usize {
    8
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShortestPath {
    from: String,
    to: String,
    #[serde(default = "d8")]
    max_depth: usize,
}

fn shortest_path(ix: &Index, args: ShortestPath) -> Result<Value> {
    let (from, to) = (ix.find(&args.from)?, ix.find(&args.to)?);
    let mut prev: HashMap<usize, (usize, usize)> = HashMap::new();
    let mut seen = HashSet::from([from]);
    let mut queue = VecDeque::from([(from, 0usize)]);
    while let Some((at, dist)) = queue.pop_front() {
        if at == to {
            break;
        }
        if dist >= args.max_depth.min(MAX_PATH_DEPTH) {
            continue;
        }
        for &e in ix.out[at].iter().chain(&ix.inc[at]) {
            if ix.edge(e).kind == EdgeKind::Contains {
                continue;
            }
            let other = ix.other(e, at);
            if seen.insert(other) {
                prev.insert(other, (at, e));
                queue.push_back((other, dist + 1));
            }
        }
    }
    if !seen.contains(&to) {
        return Ok(json!({ "found": false, "path": [], "edges": [] }));
    }
    let (mut nodes, mut edges) = (vec![to], Vec::new());
    let mut at = to;
    while let Some(&(before, e)) = prev.get(&at) {
        edges
            .push(json!({ "from": ix.edge(e).from, "to": ix.edge(e).to, "kind": ix.edge(e).kind }));
        nodes.push(before);
        at = before;
    }
    nodes.reverse();
    edges.reverse();
    Ok(json!({
        "found": true,
        "length": edges.len(),
        "path": nodes.into_iter().map(|i| ix.brief(i)).collect::<Vec<_>>(),
        "edges": edges,
    }))
}

// --- affected ---

fn d2() -> usize {
    2
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Affected {
    paths: Option<Vec<String>>,
    since: Option<String>,
    #[serde(default = "d2")]
    depth: usize,
}

fn git_names(root: &Path, args: &[&str]) -> Result<Vec<String>> {
    let output = crate::git::run(root, args)?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(output
        .stdout
        .split(|b| *b == 0)
        .filter(|name| !name.is_empty())
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect())
}

/// Files changed since `since` (when given) and uncommitted, relative to the root.
fn changed_files(root: &Path, since: Option<&str>) -> Result<Vec<String>> {
    let mut names = Vec::new();
    if let Some(since) = since {
        let sha = crate::git::verify_commit(root, since)
            .map_err(|_| fail("bad_ref", format!("{since} is not a commit")))?;
        let range = format!("{sha}...HEAD");
        names.extend(git_names(
            root,
            &[
                "diff",
                "--name-only",
                "-z",
                "--end-of-options",
                &range,
                "--",
            ],
        )?);
    }
    if crate::git::run(root, &["rev-parse", "--verify", "-q", "HEAD"])?
        .status
        .success()
    {
        names.extend(git_names(
            root,
            &["diff", "--name-only", "-z", "HEAD", "--"],
        )?);
    }
    names.extend(git_names(
        root,
        &["ls-files", "-z", "--others", "--exclude-standard"],
    )?);
    Ok(names)
}

/// A path as the graph spells it: relative to the root, `/`-separated.
/// `None` for anything with `..`, a root or a prefix left after the worktree
/// root is removed.
fn graph_path(root: &Path, given: &str) -> Option<String> {
    let path = Path::new(given);
    let relative = path.strip_prefix(root).unwrap_or(path);
    let parts: Option<Vec<String>> = relative
        .components()
        .filter(|c| !matches!(c, Component::CurDir))
        .map(|c| match c {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    parts.filter(|p| !p.is_empty()).map(|p| p.join("/"))
}

fn affected(ix: &Index, root: &Path, args: Affected) -> Result<Value> {
    let mut changed: BTreeSet<String> = BTreeSet::new();
    let mut rejected: Vec<String> = Vec::new();
    match (&args.paths, &args.since) {
        (Some(paths), _) => {
            for given in paths {
                match graph_path(root, given) {
                    Some(path) => {
                        changed.insert(path);
                    }
                    None => rejected.push(given.clone()),
                }
            }
        }
        (None, since) => changed.extend(changed_files(root, since.as_deref())?),
    }
    if let (Some(_), Some(since)) = (&args.paths, &args.since) {
        changed.extend(changed_files(root, Some(since))?);
    }
    let depth = args.depth.clamp(1, MAX_AFFECTED_DEPTH);
    let mut seeds = Vec::new();
    let mut unknown = rejected;
    for file in &changed {
        match ix.pos.get(file.as_str()) {
            Some(&i) => {
                seeds.push(i);
                for &e in &ix.out[i] {
                    if ix.edge(e).kind == EdgeKind::Contains {
                        seeds.push(ix.other(e, i));
                    }
                }
            }
            None => unknown.push(file.clone()),
        }
    }
    let mut distance: HashMap<usize, usize> = seeds.iter().map(|&i| (i, 0)).collect();
    let mut frontier = seeds;
    for level in 1..=depth {
        let mut next = Vec::new();
        for &at in &frontier {
            for &e in &ix.inc[at] {
                if ix.edge(e).kind == EdgeKind::Contains {
                    continue;
                }
                let dependent = ix.other(e, at);
                if let std::collections::hash_map::Entry::Vacant(slot) = distance.entry(dependent) {
                    slot.insert(level);
                    next.push(dependent);
                }
            }
        }
        frontier = next;
    }
    let mut by_file: BTreeMap<&str, (usize, Vec<&str>)> = BTreeMap::new();
    for (&i, &d) in &distance {
        let node = ix.node(i);
        let entry = by_file.entry(node.file.as_str()).or_insert((d, Vec::new()));
        entry.0 = entry.0.min(d);
        entry.1.push(node.id.as_str());
    }
    let mut files: Vec<(usize, &str, Vec<&str>)> = by_file
        .into_iter()
        .map(|(file, (d, mut ids))| {
            ids.sort();
            (d, file, ids)
        })
        .collect();
    files.sort();
    let files: Vec<Value> = files
        .into_iter()
        .map(|(d, file, ids)| {
            let total = ids.len();
            json!({
                "file": file,
                "distance": d,
                "nodes": ids.into_iter().take(20).collect::<Vec<_>>(),
                "node_count": total,
            })
        })
        .collect();
    let truncated =
        changed.len() > MAX_LIMIT || unknown.len() > MAX_LIMIT || files.len() > MAX_LIMIT;
    Ok(json!({
        "changed_count": changed.len(),
        "changed": changed.iter().take(MAX_LIMIT).collect::<Vec<_>>(),
        "not_in_graph": unknown.iter().take(MAX_LIMIT).collect::<Vec<_>>(),
        "depth": depth,
        "file_count": files.len(),
        "files": files.into_iter().take(MAX_LIMIT).collect::<Vec<_>>(),
        "truncated": truncated,
    }))
}

// --- get_section ---

fn d3() -> usize {
    3
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetSection {
    id: String,
    #[serde(default = "d3")]
    context: usize,
}

/// `file` of a node as a canonical path inside the canonical `root`.
fn confined(root: &Path, file: &str) -> Result<PathBuf> {
    let denied = || Denied(format!("{file} is outside the worktree"));
    let relative = Path::new(file);
    if !relative
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(denied().into());
    }
    let root = root.canonicalize().context("cannot resolve the worktree")?;
    let path = root
        .join(relative)
        .canonicalize()
        .map_err(|_| fail("not_found", format!("{file} is not readable")))?;
    if !path.starts_with(&root) {
        return Err(denied().into());
    }
    Ok(path)
}

fn get_section(ix: &Index, root: &Path, args: GetSection) -> Result<Value> {
    let node = ix.node(ix.find(&args.id)?);
    let path = confined(root, &node.file)?;
    let context = args.context.min(MAX_SECTION_LINES);
    let first = (node.line_start as usize).saturating_sub(context).max(1);
    let last = (node.line_end.max(node.line_start) as usize)
        .saturating_add(context)
        .min(first.saturating_add(MAX_SECTION_LINES - 1));
    let file = crate::state::open_regular(&path, false).map_err(|_| {
        fail(
            "not_found",
            format!("{} is not a readable regular file", node.file),
        )
    })?;
    let mut reader = BufReader::new(file.take(MAX_SECTION_BYTES));
    let (mut text, mut buffer) = (String::new(), Vec::new());
    let mut number = 0;
    while number < last {
        buffer.clear();
        if reader.read_until(b'\n', &mut buffer)? == 0 {
            break;
        }
        number += 1;
        if number >= first {
            text.push_str(&String::from_utf8_lossy(&buffer));
        }
    }
    Ok(json!({
        "id": node.id,
        "file": node.file,
        "start_line": first,
        "end_line": number.min(last),
        "text": text,
    }))
}

// --- diff ---

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Diff {
    other_path: PathBuf,
    #[serde(default = "d20")]
    limit: usize,
}

fn diff(root: &Path, mine: &Stored, args: Diff, session: SessionMode) -> Result<Value> {
    // Same clone first, before anything is built there. The other side is gated
    // without `once`: a one-operation permission covers one worktree only, so the
    // mode saved in the shared common directory must allow it.
    let other = crate::git::root(&args.other_path)
        .map_err(|_| fail("bad_args", "other_path is not a worktree"))?;
    if crate::git::common_dir(root)? != crate::git::common_dir(&other)? {
        return Err(fail(
            "different_repository",
            "the other path belongs to another clone",
        ));
    }
    gated(&other, session, false, |other_root, theirs| {
        let limit = cap(args.limit);
        let nodes = |s: &Stored| -> BTreeSet<(String, NodeKind)> {
            s.graph
                .nodes
                .iter()
                .map(|n| (n.id.clone(), n.kind))
                .collect()
        };
        let edges = |s: &Stored| -> BTreeSet<(String, String, EdgeKind)> {
            s.graph
                .edges
                .iter()
                .map(|e| (e.from.clone(), e.to.clone(), e.kind))
                .collect()
        };
        let (mine_nodes, their_nodes) = (nodes(mine), nodes(theirs));
        let (mine_edges, their_edges) = (edges(mine), edges(theirs));
        let node_list = |set: &BTreeSet<(String, NodeKind)>,
                         other: &BTreeSet<(String, NodeKind)>| {
            let items: Vec<&(String, NodeKind)> = set.difference(other).collect();
            let shown: Vec<Value> = items
                .iter()
                .take(limit)
                .map(|(id, kind)| json!({ "id": id, "kind": kind }))
                .collect();
            json!({ "count": items.len(), "items": shown })
        };
        let edge_list = |set: &BTreeSet<(String, String, EdgeKind)>,
                         other: &BTreeSet<(String, String, EdgeKind)>| {
            let items: Vec<&(String, String, EdgeKind)> = set.difference(other).collect();
            let shown: Vec<Value> = items
                .iter()
                .take(limit)
                .map(|(from, to, kind)| json!({ "from": from, "to": to, "kind": kind }))
                .collect();
            json!({ "count": items.len(), "items": shown })
        };
        // "added" = present in the other worktree and not in this one.
        Ok(json!({
            "other": other_root,
            "added_nodes": node_list(&their_nodes, &mine_nodes),
            "removed_nodes": node_list(&mine_nodes, &their_nodes),
            "added_edges": edge_list(&their_edges, &mine_edges),
            "removed_edges": edge_list(&mine_edges, &their_edges),
        }))
    })
}
