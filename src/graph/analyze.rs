//! Whole-graph analysis: communities (Louvain), hub nodes and import cycles.
//! Deterministic: nodes are visited in id order and nothing depends on hash order.

use super::store::{Analysis, Community};
use super::{EdgeKind, Graph, NodeKind};
use std::collections::{BTreeMap, HashMap};

/// Stop adding Louvain levels when a level improves modularity by less than this.
const MIN_GAIN: f64 = 1e-6;
const GOD_NODES: usize = 20;

/// Fill `Node.community` and return the communities, hub nodes and import cycles.
/// Nodes without a non-`Contains` edge belong to no community.
pub fn analyze(graph: &mut Graph) -> Analysis {
    let index: HashMap<&str, usize> = graph
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id.as_str(), i))
        .collect();
    let n = graph.nodes.len();

    // Undirected weight-1 adjacency over distinct pairs; degree counts every edge.
    let mut pairs: Vec<BTreeMap<usize, f64>> = vec![BTreeMap::new(); n];
    let mut degree = vec![0u32; n];
    let mut imports: Vec<Vec<usize>> = vec![Vec::new(); n];
    for edge in &graph.edges {
        let (Some(&a), Some(&b)) = (index.get(edge.from.as_str()), index.get(edge.to.as_str()))
        else {
            continue;
        };
        if edge.kind == EdgeKind::Imports
            && graph.nodes[a].kind == NodeKind::File
            && graph.nodes[b].kind == NodeKind::File
        {
            imports[a].push(b);
        }
        if edge.kind == EdgeKind::Contains || a == b {
            continue;
        }
        degree[a] += 1;
        degree[b] += 1;
        pairs[a].insert(b, 1.0);
        pairs[b].insert(a, 1.0);
    }
    let adj: Vec<Vec<(usize, f64)>> = pairs.into_iter().map(|m| m.into_iter().collect()).collect();

    let membership = louvain(&adj);

    // Communities by size (largest first), ties by their first node; singletons
    // without edges are left out.
    let mut members: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (node, &c) in membership.iter().enumerate() {
        if degree[node] > 0 {
            members.entry(c).or_default().push(node);
        }
    }
    let mut groups: Vec<Vec<usize>> = members.into_values().collect();
    groups.sort_by_key(|g| (std::cmp::Reverse(g.len()), g[0]));
    let mut communities = Vec::with_capacity(groups.len());
    for (id, group) in groups.iter().enumerate() {
        // `max_by_key` keeps the last maximum, so iterate in reverse to keep the lowest id.
        let hub = group
            .iter()
            .rev()
            .max_by_key(|&&i| degree[i])
            .copied()
            .unwrap_or(group[0]);
        communities.push(Community {
            id: id as u32,
            label: graph.nodes[hub].name.clone(),
            size: group.len() as u32,
        });
        for &i in group {
            graph.nodes[i].community = Some(id as u32);
        }
    }

    let mut hubs: Vec<usize> = (0..n)
        .filter(|&i| graph.nodes[i].kind != NodeKind::File && degree[i] > 0)
        .collect();
    hubs.sort_by_key(|&i| (std::cmp::Reverse(degree[i]), i));
    let god_nodes = hubs
        .into_iter()
        .take(GOD_NODES)
        .map(|i| graph.nodes[i].id.clone())
        .collect();

    let mut import_cycles: Vec<Vec<String>> = tarjan(&imports)
        .into_iter()
        .filter(|scc| scc.len() > 1)
        .map(|scc| {
            let mut ids: Vec<String> = scc.into_iter().map(|i| graph.nodes[i].id.clone()).collect();
            ids.sort();
            ids
        })
        .collect();
    import_cycles.sort();

    Analysis {
        communities,
        god_nodes,
        import_cycles,
    }
}

/// Community of each node of an undirected weighted graph (self entries hold
/// twice the internal weight). Levels repeat until modularity gains < `MIN_GAIN`.
fn louvain(base: &[Vec<(usize, f64)>]) -> Vec<usize> {
    let mut membership: Vec<usize> = (0..base.len()).collect();
    let mut adj = base.to_vec();
    let mut quality = modularity(&adj, &(0..adj.len()).collect::<Vec<_>>());
    loop {
        let (level, moved) = local_moving(&adj);
        if !moved {
            break;
        }
        let gain = modularity(&adj, &level) - quality;
        for c in &mut membership {
            *c = level[*c];
        }
        quality += gain;
        let count = level.iter().max().map_or(0, |m| m + 1);
        if gain < MIN_GAIN || count == adj.len() {
            break;
        }
        // Aggregate: one node per community.
        let mut merged: Vec<BTreeMap<usize, f64>> = vec![BTreeMap::new(); count];
        for (i, row) in adj.iter().enumerate() {
            for &(j, w) in row {
                *merged[level[i]].entry(level[j]).or_insert(0.0) += w;
            }
        }
        adj = merged
            .into_iter()
            .map(|m| m.into_iter().collect())
            .collect();
    }
    membership
}

fn strengths(adj: &[Vec<(usize, f64)>]) -> Vec<f64> {
    adj.iter()
        .map(|row| row.iter().map(|e| e.1).sum())
        .collect()
}

fn modularity(adj: &[Vec<(usize, f64)>], comm: &[usize]) -> f64 {
    let k = strengths(adj);
    let two_m: f64 = k.iter().sum();
    if two_m == 0.0 {
        return 0.0;
    }
    let mut inside = vec![0.0; adj.len()];
    let mut total = vec![0.0; adj.len()];
    for (i, row) in adj.iter().enumerate() {
        total[comm[i]] += k[i];
        inside[comm[i]] += row
            .iter()
            .filter(|e| comm[e.0] == comm[i])
            .map(|e| e.1)
            .sum::<f64>();
    }
    inside
        .iter()
        .zip(&total)
        .map(|(a, t)| a / two_m - (t / two_m).powi(2))
        .sum()
}

/// One Louvain level: move nodes (in index order) to the neighbouring community
/// with the best gain until none moves. Returns communities numbered by first
/// appearance, and whether any node moved.
fn local_moving(adj: &[Vec<(usize, f64)>]) -> (Vec<usize>, bool) {
    let k = strengths(adj);
    let two_m: f64 = k.iter().sum();
    let mut comm: Vec<usize> = (0..adj.len()).collect();
    let mut total = k.clone();
    let mut moved = false;
    if two_m == 0.0 {
        return (comm, false);
    }
    loop {
        let mut improved = false;
        for i in 0..adj.len() {
            let mut links: BTreeMap<usize, f64> = BTreeMap::new();
            for &(j, w) in &adj[i] {
                if j != i {
                    *links.entry(comm[j]).or_insert(0.0) += w;
                }
            }
            let old = comm[i];
            total[old] -= k[i];
            let score = |c: usize, w: f64| w - total[c] * k[i] / two_m;
            let mut best = (old, score(old, links.get(&old).copied().unwrap_or(0.0)));
            for (&c, &w) in &links {
                let s = score(c, w);
                if s > best.1 + 1e-12 {
                    best = (c, s);
                }
            }
            total[best.0] += k[i];
            if best.0 != old {
                comm[i] = best.0;
                improved = true;
                moved = true;
            }
        }
        if !improved {
            break;
        }
    }
    let mut renumber: HashMap<usize, usize> = HashMap::new();
    for c in &mut comm {
        let next = renumber.len();
        *c = *renumber.entry(*c).or_insert(next);
    }
    (comm, moved)
}

/// Strongly connected components (iterative Tarjan).
fn tarjan(adj: &[Vec<usize>]) -> Vec<Vec<usize>> {
    const NONE: usize = usize::MAX;
    let n = adj.len();
    let (mut order, mut low) = (vec![NONE; n], vec![0; n]);
    let mut on_stack = vec![false; n];
    let (mut stack, mut sccs, mut counter) = (Vec::new(), Vec::new(), 0);
    for root in 0..n {
        if order[root] != NONE {
            continue;
        }
        let mut work = vec![(root, 0usize)];
        while let Some(&mut (v, ref mut next)) = work.last_mut() {
            if *next == 0 && order[v] == NONE {
                order[v] = counter;
                low[v] = counter;
                counter += 1;
                stack.push(v);
                on_stack[v] = true;
            }
            if let Some(&w) = adj[v].get(*next) {
                *next += 1;
                if order[w] == NONE {
                    work.push((w, 0));
                } else if on_stack[w] {
                    low[v] = low[v].min(order[w]);
                }
                continue;
            }
            work.pop();
            if let Some(&(parent, _)) = work.last() {
                low[parent] = low[parent].min(low[v]);
            }
            if low[v] == order[v] {
                let mut scc = Vec::new();
                while let Some(w) = stack.pop() {
                    on_stack[w] = false;
                    scc.push(w);
                    if w == v {
                        break;
                    }
                }
                sccs.push(scc);
            }
        }
    }
    sccs
}
