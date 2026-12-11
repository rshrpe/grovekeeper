//! Memory notes on disk: the frontmatter format, note validation and
//! confined, locked I/O. Every note is `<uuid>.md` in a memory directory
//! reached without following any symlink.

use super::{Repo, fail, is_space};
use crate::state;
use anyhow::Result;
use serde_json::{Map, Value};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

pub const KINDS: [&str; 3] = ["decision", "fact", "lesson"];
pub const ACTORS: [&str; 5] = ["omp", "claude", "codex", "antigravity", "manual"];
pub const STATUSES: [&str; 3] = ["proposed", "accepted", "superseded"];
pub const ORIGIN: [&str; 11] = [
    "date",
    "created_at",
    "repository",
    "common_git_dir",
    "worktree",
    "branch",
    "commit",
    "source",
    "recorded_by",
    "pr",
    "confirmation",
];
const AUDIT: [&str; 8] = [
    "action",
    "at",
    "recorded_by",
    "source",
    "confirmation",
    "worktree",
    "branch",
    "commit",
];
/// Review dates; absent unless set.
pub const REVIEW: [&str; 2] = ["verify_by", "stale_after"];
const AUDIT_ACTIONS: [&str; 4] = ["save", "accept", "supersede", "verify"];

pub type Metadata = Map<String, Value>;

// Values ---------------------------------------------------------------------

/// A nonempty string without NUL characters.
pub fn text<'a>(value: &'a Value, name: &str) -> Result<&'a str> {
    match value.as_str() {
        Some(s) if !s.trim_matches(is_space).is_empty() && !s.contains('\0') => Ok(s),
        _ => Err(fail(format!(
            "{name} must be a nonempty string without NUL characters"
        ))),
    }
}

/// A `YYYY-MM-DD` calendar date.
pub fn iso_date(value: &Value, name: &str) -> Result<time::Date> {
    value
        .as_str()
        .and_then(parse_date)
        .ok_or_else(|| fail(format!("{name} must be a date (YYYY-MM-DD)")))
}

pub fn parse_date(s: &str) -> Option<time::Date> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let number = |range: std::ops::Range<usize>| -> Option<u32> {
        let part = &s[range];
        part.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| part.parse().ok())?
    };
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    if year == 0 {
        return None;
    }
    let month = time::Month::try_from(u8::try_from(month).ok()?).ok()?;
    time::Date::from_calendar_date(year as i32, month, u8::try_from(day).ok()?).ok()
}

/// A canonical lowercase UUID string. Ids name files, so this is also what
/// keeps `/`, `..` and leading dots out of note paths.
pub fn note_id<'a>(value: &'a Value, name: &str) -> Result<&'a str> {
    match value.as_str() {
        Some(s) if is_uuid(s) => Ok(s),
        _ => Err(fail(format!(
            "{name} must be a canonical lowercase UUID string"
        ))),
    }
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == b'-',
            _ => c.is_ascii_digit() || (b'a'..=b'f').contains(&c),
        })
}

/// A random (version 4) UUID.
pub fn new_id() -> Result<String> {
    let mut b = [0u8; 16];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .map_err(|e| fail(format!("memory storage error: {e}")))?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    ))
}

/// `YYYY-MM-DD`, as Python's `date.isoformat`.
pub fn iso(date: time::Date) -> String {
    format!(
        "{:04}-{:02}-{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    )
}

/// The date of an ISO 8601 timestamp with a zero UTC offset (`…Z`, `…+00:00`);
/// `None` for anything else.
fn utc_date(stamp: &str) -> Option<time::Date> {
    let stamp = stamp.replace('Z', "+00:00");
    let date = parse_date(stamp.get(..10)?)?;
    let mut chars = stamp[10..].chars();
    chars.next()?; // the date/time separator
    let (clock, offset) = chars.as_str().split_at(chars.as_str().find(['+', '-'])?);
    if !matches!(
        &offset[1..],
        "00" | "0000" | "00:00" | "000000" | "00:00:00"
    ) {
        return None;
    }
    let two = |s: &str, max: u32| {
        (s.len() == 2 && s.bytes().all(|c| c.is_ascii_digit()))
            .then(|| s.parse::<u32>().ok().filter(|n| *n <= max))?
    };
    let mut fields = clock.splitn(3, ':');
    two(fields.next()?, 23)?;
    if let Some(minute) = fields.next() {
        two(minute, 59)?;
    }
    if let Some(second) = fields.next() {
        let (whole, fraction) = match second.split_once('.') {
            Some((whole, fraction)) => (whole, Some(fraction)),
            None => (second, None),
        };
        two(whole, 59)?;
        if fraction.is_some_and(|f| f.is_empty() || !f.bytes().all(|c| c.is_ascii_digit())) {
            return None;
        }
    }
    Some(date)
}

// Frontmatter ------------------------------------------------------------------

fn scalar(raw: &str) -> Result<Value> {
    if raw.is_empty() || raw == "~" {
        return Ok(Value::Null);
    }
    if raw.len() >= 2 && raw.starts_with('\'') && raw.ends_with('\'') {
        return Ok(Value::String(raw[1..raw.len() - 1].replace("''", "'")));
    }
    if raw == "'" {
        return Ok(Value::String(String::new()));
    }
    if let Ok(value) = serde_json::from_str(raw) {
        return Ok(value);
    }
    // Ordinary scalar edits made in Obsidian are fine; complex YAML fails explicitly.
    if raw.starts_with(['"', '\'', '[', '{', '&', '*', '!', '|', '>', '@', '`'])
        || raw.contains(" #")
        || raw.contains(": ")
    {
        return Err(fail(
            "unsupported frontmatter value; use JSON-quoted scalars or flat JSON lists",
        ));
    }
    Ok(Value::String(raw.to_string()))
}

/// Line breaks as Python's `str.splitlines` sees them.
fn is_line_break(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r'
            | '\u{0b}'
            | '\u{0c}'
            | '\u{1c}'
            | '\u{1d}'
            | '\u{1e}'
            | '\u{85}'
            | '\u{2028}'
            | '\u{2029}'
    )
}

pub fn parse_frontmatter(document: &str) -> Result<(Metadata, &str)> {
    let missing = || fail("missing Markdown YAML frontmatter");
    if !document.starts_with("---\n") || !document[3..].contains("\n---\n") {
        return Err(missing());
    }
    let (header, content) = document[4..].split_once("\n---\n").ok_or_else(missing)?;
    let mut metadata = Metadata::new();
    let mut key: Option<String> = None;
    for line in header.split(is_line_break) {
        let stripped = line.trim_start_matches(is_space);
        if line.trim_matches(is_space).is_empty() || stripped.starts_with('#') {
            continue;
        }
        if line.starts_with("  - ") || line.starts_with("- ") {
            let slot = key.as_ref().and_then(|k| metadata.get_mut(k));
            let Some(slot) = slot.filter(|v| v.is_null() || v.is_array()) else {
                return Err(fail("invalid frontmatter list"));
            };
            if slot.is_null() {
                *slot = Value::Array(Vec::new());
            }
            let item = scalar(stripped[2..].trim_matches(is_space))?;
            slot.as_array_mut().expect("a list").push(item);
            continue;
        }
        let Some((name, raw)) = line.split_once(':') else {
            return Err(fail("invalid or duplicate frontmatter property"));
        };
        if name.is_empty()
            || !name.bytes().all(|c| c.is_ascii_lowercase() || c == b'_')
            || metadata.contains_key(name)
        {
            return Err(fail("invalid or duplicate frontmatter property"));
        }
        metadata.insert(name.to_string(), scalar(raw.trim_matches(is_space))?);
        key = Some(name.to_string());
    }
    Ok((metadata, content))
}

/// A value as Python's `json.dumps(value, ensure_ascii=False)` writes it.
fn dumps(value: &Value) -> String {
    match value {
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(dumps).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(k, v)| format!("{}: {}", Value::String(k.clone()), dumps(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => other.to_string(),
    }
}

pub fn serialize(metadata: &Metadata, content: &str) -> String {
    let mut out = String::from("---\n");
    for (key, value) in metadata {
        out.push_str(&format!("{key}: {}\n", dumps(value)));
    }
    out.push_str("---\n");
    out.push_str(content);
    out
}

// Validation -------------------------------------------------------------------

fn fields() -> impl Iterator<Item = String> {
    [
        "schema_version",
        "id",
        "kind",
        "title",
        "status",
        "superseded_by",
    ]
    .into_iter()
    .chain(ORIGIN)
    .map(str::to_string)
    .chain(AUDIT.iter().map(|f| format!("audit_{f}")))
}

fn one_of(value: &Value, allowed: &[&str]) -> bool {
    value.as_str().is_some_and(|s| allowed.contains(&s))
}

/// A note read from `<expected_id>.md` in a memory directory of `scope`.
pub fn validate(
    metadata: &Metadata,
    content: &str,
    expected_id: &str,
    repo: &Repo,
    scope: &str,
) -> Result<()> {
    let required: Vec<String> = fields().collect();
    let allowed = |k: &String| required.contains(k) || REVIEW.contains(&k.as_str()) || k == "scope";
    if !required.iter().all(|k| metadata.contains_key(k)) || !metadata.keys().all(allowed) {
        return Err(fail("unexpected or missing frontmatter properties"));
    }
    let get = |k: &str| &metadata[k];
    for key in REVIEW {
        if let Some(value) = metadata.get(key) {
            iso_date(value, key)?;
        }
    }
    if get("schema_version").as_u64() != Some(1) {
        return Err(fail("unsupported memory schema version"));
    }
    if get("id").as_str() != Some(expected_id) {
        return Err(fail("note id does not match filename"));
    }
    if scope == "general" {
        // Shared across repositories: origin is recorded but not enforced.
        if metadata.get("scope").and_then(Value::as_str) != Some("general") {
            return Err(fail(
                "not a general note; repository notes never apply across repositories",
            ));
        }
        if !one_of(get("status"), &["accepted", "superseded"]) {
            return Err(fail("general notes must be accepted"));
        }
        text(get("repository"), "repository")?;
        text(get("common_git_dir"), "common_git_dir")?;
    } else if metadata.contains_key("scope") {
        return Err(fail(
            "general notes belong in General/Memory, not in a repository's memory",
        ));
    } else if get("repository").as_str() != Some(&repo.id)
        || get("common_git_dir").as_str() != Some(&repo.common_git_dir)
    {
        return Err(fail("note belongs to another repository"));
    }
    for key in [
        "title",
        "date",
        "created_at",
        "worktree",
        "source",
        "confirmation",
    ] {
        text(get(key), key)?;
    }
    if !one_of(get("kind"), &KINDS)
        || !one_of(get("status"), &STATUSES)
        || !one_of(get("recorded_by"), &ACTORS)
    {
        return Err(fail("invalid note kind, status, or recording harness"));
    }
    for key in ["branch", "commit", "pr"] {
        if !get(key).is_null() {
            text(get(key), key)?;
        }
    }
    let created = get("created_at").as_str().and_then(utc_date);
    if created.is_none_or(|d| get("date").as_str() != Some(&iso(d))) {
        return Err(fail("invalid UTC creation date"));
    }
    let replacement = get("superseded_by");
    if (get("status") == "superseded") == replacement.is_null() {
        return Err(fail("superseded status and replacement link disagree"));
    }
    if !replacement.is_null() && note_id(replacement, "superseded_by")? == expected_id {
        return Err(fail("a note cannot supersede itself"));
    }
    let mut lengths = Vec::new();
    for key in AUDIT {
        let name = format!("audit_{key}");
        let values = match get(&name).as_array() {
            Some(values) if !values.is_empty() => values,
            _ => return Err(fail("audit properties must be nonempty flat lists")),
        };
        lengths.push(values.len());
        for value in values {
            if !value.is_null() || !matches!(key, "branch" | "commit") {
                text(value, &name)?;
            }
        }
    }
    let actions = get("audit_action").as_array().expect("checked");
    if lengths.iter().any(|n| *n != lengths[0]) || actions[0] != "save" {
        return Err(fail("inconsistent audit history"));
    }
    let actors = get("audit_recorded_by").as_array().expect("checked");
    if !actors.iter().all(|a| one_of(a, &ACTORS)) {
        return Err(fail("invalid audit recording harness"));
    }
    if !actions.iter().all(|a| one_of(a, &AUDIT_ACTIONS)) {
        return Err(fail("invalid audit action"));
    }
    text(&Value::String(content.to_string()), "content")?;
    Ok(())
}

// Storage --------------------------------------------------------------------

/// An open memory (or project) directory, locked shared for reads and
/// exclusive for writes until dropped. The directory itself is the lock, so a
/// read of absent memory creates nothing.
pub struct Dir {
    /// Canonical path: the canonical vault joined with link-free components.
    /// Paths reported to agents are built from it, so they show the resolved
    /// vault when the configured vault path has a symlink above the root.
    pub path: PathBuf,
    _lock: File,
}

fn not_a_directory(path: &Path) -> std::io::Error {
    std::io::Error::other(format!(
        "{} is not a directory inside the vault (links are not followed)",
        path.display()
    ))
}

/// Open `<vault>/<sub>`. The configured vault location is trusted and
/// resolved; below it no symlink is followed, so a link inside the vault
/// cannot redirect note I/O outside it. With `create`, missing directories are
/// made `0700`; without, an absent directory is `None`.
pub fn open_dir(
    vault: &Path,
    sub: &Path,
    create: bool,
    writing: bool,
) -> std::io::Result<Option<Dir>> {
    open_dir_within(vault, sub, create, writing, None)
}

/// `open_dir`, but with `wait` the lock is only tried for that long: a busy
/// directory is an error of kind `WouldBlock`.
pub fn open_dir_within(
    vault: &Path,
    sub: &Path,
    create: bool,
    writing: bool,
    wait: Option<std::time::Duration>,
) -> std::io::Result<Option<Dir>> {
    let root = match vault.canonicalize() {
        Ok(root) => root,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !create => return Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(vault)?;
            vault.canonicalize()?
        }
        Err(e) => return Err(e),
    };
    let mut current = root.clone();
    for component in sub.components() {
        let Component::Normal(part) = component else {
            return Err(std::io::Error::other(
                "memory paths are relative to the vault",
            ));
        };
        current.push(part);
        if create {
            match fs::DirBuilder::new().mode(0o700).create(&current) {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e),
                _ => {}
            }
        }
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => return Err(not_a_directory(&current)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !create => return Ok(None),
            Err(e) => return Err(e),
        }
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(&current)?;
    // Confinement: the directory opened is the one its canonical path names,
    // and that path lies inside the vault.
    let opened = file.metadata()?;
    let resolved = current.canonicalize()?;
    let reached = fs::metadata(&resolved)?;
    if resolved != current
        || !resolved.starts_with(&root)
        || (opened.dev(), opened.ino()) != (reached.dev(), reached.ino())
    {
        return Err(not_a_directory(&current));
    }
    match wait {
        None if writing => file.lock()?,
        None => file.lock_shared()?,
        Some(wait) => {
            let deadline = std::time::Instant::now() + wait;
            loop {
                let tried = if writing {
                    file.try_lock()
                } else {
                    file.try_lock_shared()
                };
                match tried {
                    Ok(()) => break,
                    Err(std::fs::TryLockError::WouldBlock)
                        if std::time::Instant::now() < deadline =>
                    {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(std::fs::TryLockError::WouldBlock) => {
                        return Err(std::io::ErrorKind::WouldBlock.into());
                    }
                    Err(std::fs::TryLockError::Error(error)) => return Err(error),
                }
            }
        }
    }
    Ok(Some(Dir {
        path: current,
        _lock: file,
    }))
}

/// Open `name` in `dir` for reading: a regular file, never through a symlink.
pub fn read_file(dir: &Path, name: &str, what: &str) -> Result<String> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join(name))?;
    if !file.metadata()?.file_type().is_file() {
        return Err(fail(format!("{what} must be a regular file")));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(String::from_utf8(bytes)?)
}

/// Note `identifier` from `dir`, validated for `repo` and `scope`.
pub fn load(dir: &Dir, identifier: &Value, repo: &Repo, scope: &str) -> Result<(Metadata, String)> {
    let id = note_id(identifier, "id")?;
    let filename = format!("{id}.md");
    let read = || -> Result<(Metadata, String)> {
        let document = read_file(&dir.path, &filename, "note")?;
        let (metadata, content) = parse_frontmatter(&document)?;
        validate(&metadata, content, id, repo, scope)?;
        Ok((metadata, content.to_string()))
    };
    read().map_err(|e| fail(format!("cannot read memory note {filename}: {e:#}")))
}

/// A note as scanned: its filename and the note or why it is unreadable.
pub type Scanned = (String, std::result::Result<(Metadata, String), String>);

/// Every `.md` file of a memory directory in filename order. An unreadable
/// note is reported, not fatal, so one hand-edited or foreign note never hides
/// the rest. An absent directory has no notes.
pub fn scan(dir: Option<&Dir>, repo: &Repo, scope: &str) -> Result<Vec<Scanned>> {
    let Some(dir) = dir else {
        return Ok(Vec::new());
    };
    let mut names: Vec<String> = fs::read_dir(&dir.path)
        .and_then(|entries| {
            entries
                .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
                .collect()
        })
        .map_err(|e| fail(format!("memory storage error: {e}")))?;
    names.retain(|name| name.ends_with(".md"));
    names.sort();
    Ok(names
        .into_iter()
        .map(|name| {
            let id = Value::String(name[..name.len() - 3].to_string());
            let note = load(dir, &id, repo, scope).map_err(|e| e.to_string());
            (name, note)
        })
        .collect())
}

/// Replace the note atomically (`0600`, synced). A symlink or anything but a
/// regular file at the destination is refused, never replaced.
pub fn write(dir: &Dir, metadata: &Metadata, content: &str) -> Result<()> {
    let id = note_id(&metadata["id"], "id")?;
    let path = dir.path.join(format!("{id}.md"));
    match fs::symlink_metadata(&path) {
        Ok(meta) if !meta.file_type().is_file() => {
            return Err(fail(
                "note destination must be a regular file, not a symlink",
            ));
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(fail(format!("memory storage error: {e}")));
        }
        _ => {}
    }
    state::write_atomic_nofollow(&path, serialize(metadata, content).as_bytes(), true)
        .map_err(|e| fail(format!("memory storage error: {e:#}")))
}

/// Append one audit event (`action` by `args.recorded_by` with its source and confirmation).
pub fn append_event(
    metadata: &mut Metadata,
    action: &str,
    args: &Map<String, Value>,
    repo: &Repo,
    now: &str,
) {
    let entry = [
        ("action", Value::from(action)),
        ("at", Value::from(now)),
        ("recorded_by", args["recorded_by"].clone()),
        ("source", args["source"].clone()),
        ("confirmation", args["confirmation"].clone()),
        ("worktree", Value::from(repo.worktree.as_str())),
        ("branch", Value::from(repo.branch.clone())),
        ("commit", Value::from(repo.commit.clone())),
    ];
    for (key, value) in entry {
        let list = metadata
            .entry(format!("audit_{key}"))
            .or_insert_with(|| Value::Array(Vec::new()));
        if let Some(list) = list.as_array_mut() {
            list.push(value);
        }
    }
}
