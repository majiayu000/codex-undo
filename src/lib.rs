//! Independent local checkpoints. Correctness ideas credited in docs/DESIGN.md.
#![cfg(unix)]
use anyhow::{Context, Result, ensure};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

mod atomic_write;
mod coverage;
mod journal;
mod restore_plan;
mod store;
pub use atomic_write::atomic;
pub use store::Store;

pub fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub fn hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}
pub fn default_data_dir() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("CODEX_UNDO_DATA_DIR") {
        return Ok(p.into());
    }
    if let Some(p) = std::env::var_os("XDG_DATA_HOME")
        && Path::new(&p).is_absolute()
    {
        return Ok(PathBuf::from(p).join("codex-undo"));
    }
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME is unset")?);
    Ok(if cfg!(target_os = "macos") {
        home.join("Library/Application Support/codex-undo")
    } else {
        home.join(".local/share/codex-undo")
    })
}
pub fn absolute(p: &Path, cwd: &Path) -> Result<PathBuf> {
    let input = if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    };
    let mut out = PathBuf::new();
    for c in input.components() {
        match c {
            Component::ParentDir => {
                ensure!(out.pop(), "path escapes root");
            }
            Component::CurDir => {}
            c => out.push(c.as_os_str()),
        }
    }
    ensure!(out.is_absolute(), "absolute path required");
    Ok(out)
}
fn private_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path)?;
    ensure!(
        fs::symlink_metadata(path)?.is_dir(),
        "store directory must be a real directory"
    );
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind")]
pub enum Entry {
    Absent,
    File { blob: String, mode: u32, size: u64 },
    Skipped { reason: String },
}
pub type Manifest = BTreeMap<PathBuf, Entry>;
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Turn {
    pub id: String,
    pub number: usize,
    pub time: u64,
    pub prompt: String,
    pub start: String,
    pub end: Option<String>,
    pub interrupted: bool,
    pub finished: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Restore {
    pub safety: String,
    pub target: String,
    pub applied: String,
    pub time: u64,
    pub complete: bool,
}
#[derive(Clone, Debug, Default)]
pub struct Session {
    pub id: String,
    pub cwd: PathBuf,
    pub source: String,
    pub turns: Vec<Turn>,
    pub tracked: BTreeSet<PathBuf>,
    pub gaps: Vec<String>,
    pub latest: Option<String>,
    pub restore: Option<Restore>,
    pub notice: Option<String>,
    pub active_tools: BTreeSet<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event")]
enum Record {
    Session {
        id: String,
        cwd: PathBuf,
        source: String,
    },
    Turn {
        turn: Turn,
        paths: Vec<PathBuf>,
    },
    Checkpoint {
        number: usize,
        hash: String,
        paths: Vec<PathBuf>,
        stage: String,
    },
    Gap {
        message: String,
    },
    Tool {
        id: String,
        active: bool,
    },
    Restore {
        restore: Restore,
        notice: String,
    },
    Restored,
    NoticeClear,
}
#[derive(Serialize, Deserialize)]
struct Line {
    record: Record,
    checksum: String,
}
impl Session {
    fn apply(&mut self, r: Record) {
        match r {
            Record::Session { id, cwd, source } => {
                self.id = id;
                self.cwd = cwd;
                self.source = source;
            }
            Record::Turn { turn, paths } => {
                self.latest = Some(turn.start.clone());
                self.turns.push(turn);
                self.tracked.extend(paths);
            }
            Record::Checkpoint {
                number,
                hash,
                paths,
                stage,
            } => {
                if stage != "start" {
                    self.latest = Some(hash.clone());
                }
                self.tracked.extend(paths);
                if let Some(t) = self.turns.iter_mut().find(|t| t.number == number) {
                    if stage == "start" {
                        t.start = hash;
                    } else if stage != "pre" {
                        t.end = Some(hash);
                        t.interrupted = stage == "interrupt";
                        t.finished = matches!(stage.as_str(), "stop" | "interrupt");
                    }
                }
            }
            Record::Gap { message } => self.gaps.push(message),
            Record::Tool { id, active } => {
                if active {
                    self.active_tools.insert(id);
                } else {
                    self.active_tools.remove(&id);
                }
            }
            Record::Restore { restore, notice } => {
                self.restore = Some(restore);
                self.notice = Some(notice);
            }
            Record::Restored => {
                if let Some(r) = &mut self.restore {
                    r.complete = true;
                    self.latest = Some(r.applied.clone());
                }
            }
            Record::NoticeClear => self.notice = None,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: PathBuf,
    pub from: Entry,
    pub to: Entry,
    pub conflict: bool,
}
#[derive(Clone)]
pub struct Policy {
    cwd: PathBuf,
    matcher: Gitignore,
}
impl Policy {
    pub fn new(cwd: &Path) -> Result<Self> {
        let mut builder = GitignoreBuilder::new(cwd);
        let p = cwd.join(".codexundoignore");
        if p.exists()
            && let Some(e) = builder.add(p)
        {
            return Err(e.into());
        }
        Ok(Self {
            cwd: cwd.into(),
            matcher: builder.build()?,
        })
    }
    pub fn ignored(&self, p: &Path) -> bool {
        if self.matcher.is_empty() {
            return false;
        }
        // External explicit paths use root-relative matching when inside the project;
        // outside paths can still match basename rules such as *.key.
        let candidate = match p.strip_prefix(&self.cwd) {
            Ok(relative) => relative,
            Err(_) => Path::new(p.file_name().unwrap_or_default()),
        };
        self.matcher
            .matched_path_or_any_parents(candidate, false)
            .is_ignore()
    }
}
fn libc_no_follow() -> i32 {
    #[cfg(target_os = "macos")]
    {
        0x100
    }
    #[cfg(not(target_os = "macos"))]
    {
        0x20000
    }
}
pub fn tool_paths(v: &serde_json::Value, cwd: &Path) -> Result<BTreeSet<PathBuf>> {
    let mut out = BTreeSet::new();
    if v["tool_name"] == "apply_patch" {
        let patch = v["tool_input"]["command"]
            .as_str()
            .context("apply_patch command missing")?;
        for line in patch.lines() {
            for prefix in [
                "*** Add File: ",
                "*** Update File: ",
                "*** Delete File: ",
                "*** Move to: ",
            ] {
                if let Some(p) = line.strip_prefix(prefix) {
                    out.insert(absolute(Path::new(p), cwd)?);
                }
            }
        }
    } else if matches!(v["tool_name"].as_str(), Some("Edit" | "Write"))
        && let Some(p) = v["tool_input"]["file_path"].as_str()
    {
        out.insert(absolute(Path::new(p), cwd)?);
    }
    Ok(out)
}
pub fn discover_paths(cwd: &Path, policy: &Policy) -> Result<(BTreeSet<PathBuf>, Vec<String>)> {
    let mut paths = BTreeSet::new();
    let mut gaps = Vec::new();
    // Read the nearest repository's index; worktree gitfiles resolve without Git commands.
    if let Some(root) = cwd.ancestors().find(|p| p.join(".git").exists()) {
        let dot = root.join(".git");
        let gitdir = if dot.is_file() {
            let b = fs::read_to_string(&dot)?;
            absolute(
                Path::new(
                    b.trim()
                        .strip_prefix("gitdir: ")
                        .context("invalid .git file")?,
                ),
                root,
            )?
        } else {
            dot
        };
        if gitdir.join("index").exists() {
            let config = fs::read_to_string(gitdir.join("config")).unwrap_or_default();
            ensure!(
                !config.contains("objectformat = sha256"),
                "SHA-256 Git index not supported yet"
            );
            let index = gix_index::File::at(
                gitdir.join("index"),
                gix_hash::Kind::Sha1,
                false,
                Default::default(),
            )
            .context("read Git index")?;
            ensure!(!index.is_sparse(), "sparse Git index coverage unavailable");
            for entry in index.entries() {
                let p = PathBuf::from(std::ffi::OsString::from_vec(entry.path(&index).to_vec()));
                let full = absolute(&p, root)?;
                if !p
                    .components()
                    .any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
                    && !policy.ignored(&full)
                {
                    paths.insert(full);
                }
            }
        }
    }
    let mut recent = Vec::new();
    let mut omitted = 0;
    let iter = walkdir::WalkDir::new(cwd)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let n = e.file_name().to_string_lossy();
            !n.starts_with('.')
                && !matches!(
                    n.as_ref(),
                    "node_modules" | "target" | "vendor" | "dist" | "build" | "__pycache__"
                )
                && !policy.ignored(e.path())
        });
    for e in iter {
        let e = e?;
        if !e.file_type().is_file() || paths.contains(e.path()) {
            continue;
        }
        let m = e.metadata()?;
        if m.len() > 16 * 1024 * 1024 {
            omitted += 1;
            continue;
        }
        recent.push((m.mtime(), m.mtime_nsec(), e.into_path()));
    }
    recent.sort_unstable_by(|a, b| b.cmp(a));
    if recent.len() > 100 {
        omitted += recent.len() - 100;
    }
    paths.extend(recent.into_iter().take(100).map(|(_, _, p)| p));
    if omitted > 0 {
        gaps.push(format!("recent-file coverage limit: {omitted} untracked candidates excluded (100 files / 16 MiB each)"));
    }
    Ok((paths, gaps))
}
use std::os::unix::ffi::OsStringExt;

#[cfg(test)]
mod crash_tests {
    use super::*;
    use serde_json::json;
    use std::fs::OpenOptions;
    use std::io::Write;
    fn fixture() -> (tempfile::TempDir, Store, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("workspace");
        fs::create_dir(&cwd).unwrap();
        let cwd = cwd.canonicalize().unwrap();
        let store = Store::open(tmp.path().join("store")).unwrap();
        (tmp, store, cwd)
    }
    #[test]
    fn incomplete_log_tail_is_recoverable_completed_corruption_is_rejected() {
        let (_tmp, mut store, cwd) = fixture();
        store.hook(&json!({"session_id":"s","cwd":cwd,"turn_id":"t","hook_event_name":"UserPromptSubmit","prompt":"test"})).unwrap();
        let p = store.logpath("s");
        let mut f = OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(b"{partial").unwrap();
        f.sync_all().unwrap();
        let mut s = store.load("s").unwrap();
        assert_eq!(s.turns.len(), 1);
        assert!(!s.gaps.is_empty());
        store.gap(&mut s, "recovered torn append".into()).unwrap();
        assert!(
            store
                .load("s")
                .unwrap()
                .gaps
                .contains(&"recovered torn append".into())
        );
        let mut f = OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(b"corrupt complete line\n").unwrap();
        f.sync_all().unwrap();
        assert!(store.load("s").is_err());
        assert!(store.gc().is_err());
    }
    #[test]
    fn partial_restore_can_redo_and_orphan_objects_are_collected() {
        let (_tmp, mut store, cwd) = fixture();
        fs::write(cwd.join("a"), b"before").unwrap();
        fs::write(cwd.join("b"), b"before").unwrap();
        store.hook(&json!({"session_id":"s","cwd":cwd,"turn_id":"t","hook_event_name":"UserPromptSubmit","prompt":"test"})).unwrap();
        fs::write(cwd.join("a"), b"after").unwrap();
        fs::write(cwd.join("b"), b"after").unwrap();
        store
            .hook(&json!({"session_id":"s","cwd":cwd,"turn_id":"t","hook_event_name":"Stop"}))
            .unwrap();
        let mut s = store.load("s").unwrap();
        let target = s.turns[0].start.clone();
        let safety = s.latest.clone().unwrap();
        let mut applied = store.manifest(&safety).unwrap();
        let target_manifest = store.manifest(&target).unwrap();
        applied.extend(target_manifest);
        let applied = store.save_manifest(&applied).unwrap();
        store
            .append(
                &mut s,
                Record::Restore {
                    restore: Restore {
                        safety: safety.clone(),
                        target,
                        applied,
                        time: timestamp(),
                        complete: false,
                    },
                    notice: "restore interrupted".into(),
                },
            )
            .unwrap();
        // Model a process death after the durable intent and only the first write.
        fs::write(cwd.join("a"), b"before").unwrap();
        let mut s = store.load("s").unwrap();
        let plan = store.plan(&s, &safety).unwrap();
        assert!(!plan.iter().any(|c| c.conflict));
        store.restore(&mut s, &safety, false, &plan).unwrap();
        assert_eq!(fs::read(cwd.join("a")).unwrap(), b"after");
        assert_eq!(fs::read(cwd.join("b")).unwrap(), b"after");
        store.object("blobs", b"unreferenced").unwrap();
        assert!(store.gc().unwrap().0 >= 1);
    }
}
