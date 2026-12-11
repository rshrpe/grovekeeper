---
schema_version: 1
id: "<ID1>"
kind: "decision"
title: "Example note: \"quoted\" café"
status: "superseded"
date: "<DATE>"
created_at: "<TIME>"
repository: "<REPOSITORY>"
common_git_dir: "<WORKTREE>/.git"
worktree: "<WORKTREE>"
branch: "main"
commit: null
source: "Example source"
recorded_by: "manual"
pr: "#1"
confirmation: "Example confirmation"
superseded_by: "<ID2>"
verify_by: "2099-01-01"
stale_after: "2099-06-01"
audit_action: ["save", "accept", "supersede"]
audit_at: ["<TIME>", "<TIME>", "<TIME>"]
audit_recorded_by: ["manual", "codex", "omp"]
audit_source: ["Example source", "Example acceptance source", "Example supersede source"]
audit_confirmation: ["Example confirmation", "Example acceptance", "Example supersede approval"]
audit_worktree: ["<WORKTREE>", "<WORKTREE>", "<WORKTREE>"]
audit_branch: ["main", "main", "main"]
audit_commit: [null, null, null]
---
Example note content.

It has two paragraphs, a tab	here and a backslash \ too.
