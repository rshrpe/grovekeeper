//! Per-worktree code graphs, assembled from cached per-file facts.

pub mod facts;
pub mod files;
pub mod lang;

/// Version of the facts and graph formats; a mismatch means rebuild.
pub const ENGINE_VERSION: u32 = 1;
