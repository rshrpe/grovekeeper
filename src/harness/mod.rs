//! The coding-agent harnesses grovekeeper knows: where each keeps its home,
//! rules file, skills and session files.

use crate::state;
use anyhow::Result;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Harness {
    pub name: &'static str,
    /// Present when the harness is installed.
    pub home_marker: PathBuf,
    pub rules_file: PathBuf,
    pub skill_dirs: Vec<PathBuf>,
    /// Directories holding the harness's own session files.
    pub session_roots: Vec<PathBuf>,
}

pub const NAMES: [&str; 4] = ["claude", "codex", "omp", "antigravity"];

pub fn all() -> Result<Vec<Harness>> {
    let home = state::home()?;
    let claude = home.join(".claude");
    let codex = home.join(".codex");
    let omp = home.join(".omp/agent");
    let codex_skills = codex.join("skills");
    Ok(vec![
        Harness {
            name: "claude",
            rules_file: claude.join("CLAUDE.md"),
            skill_dirs: vec![claude.join("skills")],
            session_roots: vec![claude.join("projects")],
            home_marker: claude,
        },
        Harness {
            name: "codex",
            rules_file: codex.join("AGENTS.md"),
            skill_dirs: if codex_skills.is_dir() {
                vec![codex_skills]
            } else {
                Vec::new()
            },
            session_roots: vec![codex.join("sessions")],
            home_marker: codex,
        },
        Harness {
            name: "omp",
            rules_file: omp.join("RULES.md"),
            // OMP loads only the skill directories configured in its own settings.
            skill_dirs: Vec::new(),
            session_roots: vec![omp.join("sessions")],
            home_marker: omp,
        },
        Harness {
            name: "antigravity",
            home_marker: home.join(".gemini/antigravity-cli"),
            rules_file: home.join(".gemini/AGENTS.md"),
            skill_dirs: Vec::new(),
            session_roots: Vec::new(),
        },
    ])
}
