"""The report step publishes one node set: graph.json, its communities and GRAPH_REPORT.md agree."""
import json

import pytest

from graphify_worktree import extract, publish, upstream
from graphify_worktree.errors import GraphError

# Upstream's own extraction output for a monorepo that imports both the stdlib
# `logging` module and a workspace package `@jo/logging`. Re-running
# build_from_json on it merges `logging` into `jo_logging` (graphifyy 0.9.93 to 0.9.124,
# Pass 2b ghost merge), although upstream published and clustered both.
GRAPH = {
    "directed": False, "multigraph": False, "graph": {},
    "nodes": [
        {"id": "logging", "label": "logging", "external": True, "file_type": "concept",
         "norm_label": "logging", "source_file": "", "type": "external", "community": 0},
        {"id": "jo_logging", "label": "@jo/logging", "_origin": "ast", "file_type": "code",
         "norm_label": "@jo/logging", "source_file": "@jo/logging", "type": "module", "community": 0},
        {"id": "app_ts", "label": "app.ts", "_origin": "ast", "file_type": "code",
         "norm_label": "app.ts", "source_file": "src/app.ts", "type": "module", "community": 0},
    ],
    "links": [
        {"source": "app_ts", "target": "logging", "relation": "imports"},
        {"source": "app_ts", "target": "jo_logging", "relation": "imports"},
    ],
}
ANALYSIS = {"communities": {"0": ["logging", "jo_logging", "app_ts"]}, "cohesion": {"0": 1.0},
            "gods": [], "surprises": []}
BEFORE = {"scope": ".", "manifest": {"src/app.ts": "0"}, "head": "0" * 40}


def stage(tmp_path, graph=GRAPH, analysis=ANALYSIS):
    root = tmp_path / "repo"
    root.mkdir()
    staged = tmp_path / "scratch" / "graphify-out"
    staged.mkdir(parents=True)
    (staged / "graph.json").write_text(json.dumps(graph))
    (staged / ".graphify_analysis.json").write_text(json.dumps(analysis))
    return root, staged


def test_report_keeps_an_external_node_upstream_would_merge_into_a_package(tmp_path):
    root, staged = stage(tmp_path)
    extract._report(staged, root, root, BEFORE)
    published = {node["id"] for node in json.loads((staged / "graph.json").read_text())["nodes"]}
    members = {member for group in json.loads((staged / ".graphify_analysis.json").read_text())["communities"].values()
               for member in group}
    assert published == members == {"logging", "jo_logging", "app_ts"}
    assert "- 3 nodes · 2 edges · 1 communities" in (staged / "GRAPH_REPORT.md").read_text()


def test_report_names_community_members_absent_from_the_graph(tmp_path):
    root, staged = stage(tmp_path, analysis={**ANALYSIS, "communities": {"0": ["app_ts", "vanished"]}})
    with pytest.raises(GraphError, match="'vanished'"):
        extract._report(staged, root, root, BEFORE)


def test_incomplete_output_names_the_exception_without_claiming_a_previous_graph(tmp_path, monkeypatch):
    root, staged = stage(tmp_path, analysis={key: value for key, value in ANALYSIS.items() if key != "cohesion"})
    monkeypatch.setattr(extract, "run_graphify", lambda arguments, scoped: None)
    with pytest.raises(GraphError) as raised:
        extract.extract(root, root, staged.parent, {**BEFORE, "excludes": []})
    assert "KeyError" in str(raised.value) and "'cohesion'" in str(raised.value)
    assert "previous graph retained" not in str(raised.value)


@pytest.mark.parametrize("previous", [False, True])
def test_a_failed_build_says_previous_graph_retained_only_when_there_is_one(repo, tmp_path, monkeypatch, previous):
    (repo / "a.py").write_text("x = 1\n")
    output = tmp_path / "out"
    output.mkdir()
    if previous:
        (output / "graph.json").write_text(json.dumps(GRAPH))
    scratch = tmp_path / "work"
    scratch.mkdir()

    def fail(*arguments):
        raise GraphError("Graphify output is incomplete (KeyError: 'logging')")

    monkeypatch.setattr(publish, "_extract", fail)
    with pytest.raises(GraphError) as raised:
        try:
            publish.refresh(repo, output, scratch, ".")
        finally:
            upstream.release_stat_index(scratch)
    assert str(raised.value).startswith("Graphify output is incomplete (KeyError: 'logging')")
    assert str(raised.value).endswith("; previous graph retained") is previous
