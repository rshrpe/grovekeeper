# grovekeeper

A Rust binary (`grovekeeper`) that keeps per-worktree code graphs, memory vault tools and session metrics for coding agents. One crate: a library (`src/lib.rs`) and a thin CLI (`src/main.rs`). Linux and macOS only; Git 2.31 or newer.

## Verification

```
cargo build --release --locked
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo deny check
```

Output must be warning-free.

## Conventions

- Every `git` subprocess goes through `git::run`, which removes all `GIT_*` variables.
- Grovekeeper's own files live under the XDG config, state and data directories (`grovekeeper/`), created `0700`; files `0600`.
- Repository content is untrusted. Nothing personal to an author belongs in tracked files.

## Tests

This project has an automated test suite at the user's request, limited to the files listed in `tests/`; do not add tests elsewhere without asking.
