//! Checkpoint store persistence and operations.
use super::{
    Change, Entry, Line, Manifest, Policy, Record, Restore, Session, Turn, atomic, coverage,
    discover_paths, hash, journal, libc_no_follow, private_dir, timestamp, tool_paths,
};
use anyhow::{Context, Result, ensure};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Stat {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: i64,
    mtime_ns: i64,
    ctime: i64,
    ctime_ns: i64,
    mode: u32,
}
impl Stat {
    fn new(m: &fs::Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
            size: m.len(),
            mtime: m.mtime(),
            mtime_ns: m.mtime_nsec(),
            ctime: m.ctime(),
            ctime_ns: m.ctime_nsec(),
            mode: m.mode() & 0o777,
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
struct Cached {
    stat: Stat,
    entry: Entry,
    sampled: u64,
}
pub struct Store {
    pub root: PathBuf,
    _lock: File,
    cache: BTreeMap<PathBuf, Cached>,
    cache_dirty: bool,
    cache_loaded: bool,
}
impl Store {
    pub fn open(root: PathBuf) -> Result<Self> {
        private_dir(&root)?;
        let root = root.canonicalize()?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc_no_follow())
            .open(root.join("lock"))?;
        let start = Instant::now();
        loop {
            match lock.try_lock_exclusive() {
                Ok(()) => break,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        && start.elapsed() < Duration::from_secs(2) =>
                {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(e) => {
                    return Err(e).context("checkpoint store busy; retry while Codex is idle");
                }
            }
        }
        for name in ["blobs", "manifests", "sessions", "statcache"] {
            private_dir(&root.join(name))?;
        }
        Ok(Self {
            root,
            _lock: lock,
            cache: BTreeMap::new(),
            cache_dirty: false,
            cache_loaded: false,
        })
    }
    fn object_path(&self, kind: &str, id: &str) -> Result<PathBuf> {
        ensure!(
            id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid object hash"
        );
        Ok(if kind == "blobs" {
            self.root.join(kind).join(&id[..2]).join(id)
        } else {
            self.root.join(kind).join(id)
        })
    }
    pub(super) fn object(&self, kind: &str, data: &[u8]) -> Result<String> {
        let id = hash(data);
        let p = self.object_path(kind, &id)?;
        if p.exists() {
            ensure!(
                hash(&fs::read(&p)?) == id,
                "corrupt existing {kind} object {id}"
            );
        } else {
            private_dir(p.parent().context("object parent")?)?;
            atomic(&p, data, 0o600)?;
        }
        Ok(id)
    }
    pub fn manifest(&self, id: &str) -> Result<Manifest> {
        let b = fs::read(self.object_path("manifests", id)?)?;
        ensure!(hash(&b) == id, "corrupt manifest {id}");
        Ok(serde_json::from_slice(&b)?)
    }
    pub fn save_manifest(&self, m: &Manifest) -> Result<String> {
        self.object("manifests", &serde_json::to_vec(m)?)
    }
    pub(super) fn logpath(&self, id: &str) -> PathBuf {
        self.root
            .join("sessions")
            .join(format!("{}.jsonl", hash(id.as_bytes())))
    }
    pub fn load(&self, id: &str) -> Result<Session> {
        self.read_log(&self.logpath(id))
    }
    fn read_log(&self, p: &Path) -> Result<Session> {
        let mut s = Session::default();
        let file = match File::open(p) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(s),
            Err(e) => return Err(e.into()),
        };
        // A killed append can leave an incomplete tail. Completed records are checksummed.
        // Reuse the record buffer instead of allocating the entire journal before replay.
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 {
                break;
            }
            if line.last() != Some(&b'\n') {
                s.gaps
                    .push("incomplete journal tail; previous durable records retained".into());
                break;
            }
            let l: Line = serde_json::from_slice(&line)
                .context("corrupt completed journal record; do not restore")?;
            ensure!(
                hash(&serde_json::to_vec(&l.record)?) == l.checksum,
                "journal checksum mismatch"
            );
            s.apply(l.record);
        }
        Ok(s)
    }
    pub(super) fn append(&self, s: &mut Session, r: Record) -> Result<()> {
        journal::append(&self.logpath(&s.id), s, r)
    }
    pub fn gap(&self, s: &mut Session, message: String) -> Result<()> {
        if !s.gaps.contains(&message) {
            self.append(s, Record::Gap { message })?;
        }
        Ok(())
    }
    pub fn sessions(&self) -> Result<Vec<Session>> {
        let mut out = Vec::new();
        for e in fs::read_dir(self.root.join("sessions"))? {
            let p = e?.path();
            if p.extension().is_some_and(|x| x == "jsonl") {
                out.push(self.read_log(&p)?);
            }
        }
        Ok(out)
    }
    pub fn select(&self, id: Option<&str>, cwd: &Path) -> Result<Session> {
        if let Some(id) = id {
            let s = self.load(id)?;
            ensure!(!s.id.is_empty(), "session not recorded");
            return Ok(s);
        }
        let mut sessions = self
            .sessions()?
            .into_iter()
            .filter(|s| s.cwd == cwd)
            .collect::<Vec<_>>();
        ensure!(
            sessions.len() == 1,
            "found {} sessions for this workspace; pass --session ID (status --all lists IDs)",
            sessions.len()
        );
        Ok(sessions.remove(0))
    }
    pub fn safe_path(&self, p: &Path) -> Result<()> {
        self.safe_path_checked(p, &mut BTreeSet::new())
    }
    fn safe_path_checked(&self, p: &Path, directories: &mut BTreeSet<PathBuf>) -> Result<()> {
        self.safe_path_through(p, directories, true)
    }
    fn safe_path_through(
        &self,
        p: &Path,
        directories: &mut BTreeSet<PathBuf>,
        leaf: bool,
    ) -> Result<()> {
        ensure!(
            p.is_absolute() && !p.starts_with(&self.root),
            "refusing protected store path"
        );
        ensure!(
            !p.components()
                .any(|c| c.as_os_str() == ".git" || matches!(c, Component::ParentDir)),
            "refusing Git metadata or non-normalized path"
        );
        if !leaf
            && p.parent()
                .is_some_and(|parent| directories.contains(parent))
        {
            return Ok(());
        }
        let mut cur = PathBuf::new();
        for c in p.components() {
            cur.push(c);
            if cur == p && !leaf {
                break;
            }
            if cur != p && directories.contains(&cur) {
                continue;
            }
            match fs::symlink_metadata(&cur) {
                Ok(m) => {
                    ensure!(!m.file_type().is_symlink(), "symbolic link path skipped");
                    if cur != p && m.is_dir() {
                        directories.insert(cur.clone());
                    }
                    if cur == p && m.is_file() {
                        ensure!(m.nlink() == 1, "hard-linked file skipped");
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
    pub fn capture(&mut self, p: &Path, cache: bool) -> Result<Entry> {
        self.capture_checked(p, cache, &mut BTreeSet::new())
    }
    fn capture_checked(
        &mut self,
        p: &Path,
        cache: bool,
        directories: &mut BTreeSet<PathBuf>,
    ) -> Result<Entry> {
        if cache && !self.cache_loaded {
            // Structured incremental checkpoints need no global stat-cache parse.
            // Cache is disposable; malformed entries cause complete rehashing.
            let mut cached: BTreeMap<PathBuf, Cached> =
                fs::read(self.root.join("statcache/files.json"))
                    .ok()
                    .and_then(|b| serde_json::from_slice(&b).ok())
                    .unwrap_or_default();
            cached.extend(std::mem::take(&mut self.cache));
            self.cache = cached;
            self.cache_loaded = true;
        }
        if let Err(e) = self.safe_path_through(p, directories, false) {
            return Ok(Entry::Skipped {
                reason: e.to_string(),
            });
        }
        let m = match fs::symlink_metadata(p) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Entry::Absent),
            Err(e) => return Err(e).with_context(|| format!("inspect {}", p.display())),
        };
        if !m.is_file() || m.nlink() != 1 {
            return Ok(Entry::Skipped {
                reason: "not a regular single-link file".into(),
            });
        }
        let stat = Stat::new(&m);
        if cache
            && let Some(c) = self.cache.get(p)
            && c.stat == stat
            && timestamp().saturating_sub(c.sampled) > 2
            && timestamp().saturating_sub(stat.ctime.max(0) as u64) > 2
        {
            return Ok(c.entry.clone());
        }
        let mut f = OpenOptions::new()
            .read(true)
            .custom_flags(libc_no_follow())
            .open(p)?;
        ensure!(
            Stat::new(&f.metadata()?) == stat,
            "file changed before snapshot: {}",
            p.display()
        );
        let mut b = Vec::new();
        f.read_to_end(&mut b)?;
        ensure!(
            Stat::new(&f.metadata()?) == stat && Stat::new(&fs::symlink_metadata(p)?) == stat,
            "file changed during snapshot: {}",
            p.display()
        );
        let blob = self.object("blobs", &b)?;
        let entry = Entry::File {
            blob,
            mode: stat.mode,
            size: stat.size,
        };
        self.cache_dirty = true;
        self.cache.insert(
            p.to_path_buf(),
            Cached {
                stat,
                entry: entry.clone(),
                sampled: timestamp(),
            },
        );
        Ok(entry)
    }
    pub fn snapshot(
        &mut self,
        paths: &BTreeSet<PathBuf>,
        policy: &Policy,
        cache: bool,
    ) -> Result<String> {
        let mut m = Manifest::new();
        // Directory checks are shared only within this one checkpoint. Leaves are
        // always inspected; restores do not use this optimization.
        let mut directories = BTreeSet::new();
        for p in paths {
            if !policy.ignored(p) {
                m.insert(p.clone(), self.capture_checked(p, cache, &mut directories)?);
            }
        }
        let id = self.save_manifest(&m)?;
        if self.cache_dirty {
            atomic(
                &self.root.join("statcache/files.json"),
                &serde_json::to_vec(&self.cache)?,
                0o600,
            )?;
            self.cache_dirty = false;
        }
        Ok(id)
    }
    fn checkpoint(
        &mut self,
        s: &mut Session,
        number: usize,
        stage: &str,
        discover: bool,
    ) -> Result<String> {
        let policy = Policy::new(&s.cwd)?;
        let mut paths = s.tracked.clone();
        if discover {
            let (new, gaps) = discover_paths(&s.cwd, &policy)?;
            paths.extend(new);
            for g in gaps {
                self.gap(s, g)?;
            }
        }
        let added = paths.difference(&s.tracked).cloned().collect();
        let id = self.snapshot(&paths, &policy, true)?;
        coverage::report_skipped(self, s, &id)?;
        self.append(
            s,
            Record::Checkpoint {
                number,
                hash: id.clone(),
                paths: added,
                stage: stage.into(),
            },
        )?;
        Ok(id)
    }
    pub fn hook(&mut self, v: &serde_json::Value) -> Result<serde_json::Value> {
        let started = Instant::now();
        let id = v["session_id"]
            .as_str()
            .context("hook session_id missing")?;
        let cwd = PathBuf::from(v["cwd"].as_str().context("hook cwd missing")?).canonicalize()?;
        let event = v["hook_event_name"]
            .as_str()
            .context("hook_event_name missing")?;
        let mut s = self.load(id)?;
        if s.id.is_empty() {
            s.id = id.into();
            self.append(
                &mut s,
                Record::Session {
                    id: id.into(),
                    cwd: cwd.clone(),
                    source: v["source"].as_str().unwrap_or("hook").into(),
                },
            )?;
        }
        ensure!(
            s.cwd == cwd,
            "session workspace changed; select original workspace"
        );
        let turn = v["turn_id"].as_str().unwrap_or("");
        let child = v["agent_id"].is_string();
        if event == "SessionStart" {
            self.gap(&mut s,"coverage limited to recorded hook events; fork ancestry unavailable from SessionStart payload".into())?;
            return Ok(serde_json::json!({}));
        }
        let mut output = serde_json::json!({});
        if event == "UserPromptSubmit" && !child {
            if let Some(last) = s.turns.last()
                && !last.finished
            {
                self.gap(
                    &mut s,
                    "previous turn lacks Stop/Interrupt checkpoint".into(),
                )?;
            }
            let policy = Policy::new(&cwd)?;
            let (new, gaps) = discover_paths(&cwd, &policy)?;
            for g in gaps {
                self.gap(&mut s, g)?;
            }
            let mut paths = s.tracked.clone();
            paths.extend(new);
            let start = self.snapshot(&paths, &policy, true)?;
            coverage::report_skipped(self, &mut s, &start)?;
            let number = s.turns.len() + 1;
            let prompt = v["prompt"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(200)
                .collect();
            let t = Turn {
                id: turn.into(),
                number,
                time: timestamp(),
                prompt,
                start,
                end: None,
                interrupted: false,
                finished: false,
            };
            let added = paths.difference(&s.tracked).cloned().collect();
            self.append(
                &mut s,
                Record::Turn {
                    turn: t,
                    paths: added,
                },
            )?;
            if let Some(notice) = s.notice.clone() {
                output = serde_json::json!({"hookSpecificOutput":{"hookEventName":"UserPromptSubmit","additionalContext":notice}});
                self.append(&mut s, Record::NoticeClear)?;
            }
        } else if matches!(
            event,
            "PreToolUse" | "PostToolUse" | "Stop" | "Interrupt" | "SubagentStop"
        ) {
            if s.turns.is_empty() {
                self.gap(
                    &mut s,
                    "tool/stop observed without UserPromptSubmit; no turn-start coverage".into(),
                )?;
                return Ok(output);
            }
            let number = if child {
                s.turns.last().context("parent turn")?.number
            } else {
                s.turns
                    .iter()
                    .find(|t| t.id == turn)
                    .context("unrecognized turn_id; no checkpoint attribution")?
                    .number
            };
            if event == "PreToolUse" {
                let paths = tool_paths(v, &cwd)?;
                let policy = Policy::new(&cwd)?;
                let mut start: Option<Manifest> = None;
                let mut added = Vec::new();
                for p in &paths {
                    if policy.ignored(p) {
                        continue;
                    }
                    if !s.tracked.contains(p) {
                        if start.is_none() {
                            start = Some(self.manifest(&s.turns[number - 1].start)?);
                        }
                        start
                            .as_mut()
                            .context("baseline missing")?
                            .entry(p.clone())
                            .or_insert(self.capture(p, false)?);
                        added.push(p.clone());
                    }
                }
                if !added.is_empty() {
                    let hash = self.save_manifest(start.as_ref().context("baseline missing")?)?;
                    self.append(
                        &mut s,
                        Record::Checkpoint {
                            number,
                            hash,
                            paths: added,
                            stage: "start".into(),
                        },
                    )?;
                }
                if matches!(
                    v["tool_name"].as_str(),
                    Some("apply_patch" | "Edit" | "Write")
                ) {
                    // Structured pre-tool checkpoints refresh only declared paths.
                    // Full boundaries and opaque tools still inspect the tracked set.
                    let hash = if paths.is_empty() {
                        s.latest.clone().context("latest checkpoint missing")?
                    } else {
                        let mut manifest = self
                            .manifest(s.latest.as_deref().context("latest checkpoint missing")?)?;
                        for p in &paths {
                            if !policy.ignored(p) {
                                manifest.insert(p.clone(), self.capture(p, false)?);
                            }
                        }
                        self.save_manifest(&manifest)?
                    };
                    self.append(
                        &mut s,
                        Record::Checkpoint {
                            number,
                            hash,
                            paths: Vec::new(),
                            stage: "pre".into(),
                        },
                    )?;
                } else {
                    self.checkpoint(&mut s, number, "pre", false)?;
                }
                if let Some(tool) = v["tool_use_id"].as_str() {
                    self.append(
                        &mut s,
                        Record::Tool {
                            id: tool.into(),
                            active: true,
                        },
                    )?;
                }
                if v["tool_name"] != "apply_patch" {
                    self.gap(&mut s,"shell/MCP/opaque tool: workspace-external edits and uncaptured new-file absence cannot be inferred".into())?;
                }
            } else {
                self.checkpoint(
                    &mut s,
                    number,
                    if event == "Interrupt" {
                        "interrupt"
                    } else if event == "Stop" {
                        "stop"
                    } else {
                        "end"
                    },
                    true,
                )?;
                if let Some(tool) = v["tool_use_id"].as_str() {
                    self.append(
                        &mut s,
                        Record::Tool {
                            id: tool.into(),
                            active: false,
                        },
                    )?;
                }
                if matches!(event, "Stop" | "Interrupt") {
                    for id in s.active_tools.clone() {
                        self.gap(&mut s,"PreToolUse without PostToolUse: denied/failed tool or interruption; intermediate checkpoint coverage unavailable".into())?;
                        self.append(&mut s, Record::Tool { id, active: false })?;
                    }
                }
                if event == "Interrupt" {
                    self.gap(
                        &mut s,
                        "interrupted turn; verify tool completion before restore".into(),
                    )?;
                }
            }
        }
        if started.elapsed() > Duration::from_secs(2) {
            self.gap(
                &mut s,
                "slow checkpoint (>2 seconds); narrow .codexundoignore to reduce hook timeouts"
                    .into(),
            )?;
        }
        Ok(output)
    }
    pub fn plan(&mut self, s: &Session, target: &str) -> Result<Vec<Change>> {
        ensure!(
            s.active_tools.is_empty(),
            "tools still active or missing PostToolUse; wait for completion and inspect status"
        );
        let policy = Policy::new(&s.cwd)?;
        let m = self.manifest(target)?;
        let expected = match &s.latest {
            Some(id) => self.manifest(id)?,
            None => Manifest::new(),
        };
        let mut out = Vec::new();
        for (p, to) in m {
            if policy.ignored(&p) || !s.tracked.contains(&p) || matches!(to, Entry::Skipped { .. })
            {
                continue;
            }
            self.safe_path(&p)?;
            let from = self.capture(&p, false)?;
            ensure!(
                !matches!(from, Entry::Skipped { .. }),
                "unsafe restore path: {}",
                p.display()
            );
            if from != to {
                let mut conflict = expected.get(&p) != Some(&from);
                if let Some(r) = &s.restore
                    && !r.complete
                {
                    let safety = self.manifest(&r.safety)?;
                    let applied = self.manifest(&r.applied)?;
                    if safety.get(&p) == Some(&from) || applied.get(&p) == Some(&from) {
                        conflict = false;
                    }
                }
                out.push(Change {
                    path: p,
                    from,
                    to,
                    conflict,
                });
            }
        }
        Ok(out)
    }
    pub fn restore(
        &mut self,
        s: &mut Session,
        target: &str,
        force: bool,
        preview: &[Change],
    ) -> Result<usize> {
        // Recompute after confirmation; an external edit during preview must not be overwritten.
        let changes = self.plan(s, target)?;
        ensure!(
            changes == preview,
            "workspace changed after preview; run again"
        );
        ensure!(
            force || !changes.iter().any(|c| c.conflict),
            "conflicts present; inspect and use --force to override"
        );
        if changes.is_empty() {
            return Ok(0);
        }
        let policy = Policy::new(&s.cwd)?;
        let mut paths = s.tracked.clone();
        paths.extend(self.manifest(target)?.into_keys());
        let safety = self.snapshot(&paths, &policy, false)?;
        // Validate every source blob before any mutation.
        for c in &changes {
            if let Entry::File { blob, .. } = &c.to {
                self.blob(blob)?;
            }
        }
        let mut applied = self.manifest(&safety)?;
        for c in &changes {
            applied.insert(c.path.clone(), c.to.clone());
        }
        let applied = self.save_manifest(&applied)?;
        let notice="The user restored workspace files with codex-undo. Earlier file changes may no longer be on disk. Re-read affected files before continuing. Conversation history was not restored.".into();
        self.append(
            s,
            Record::Restore {
                restore: Restore {
                    safety,
                    target: target.into(),
                    applied,
                    time: timestamp(),
                    complete: false,
                },
                notice,
            },
        )?;
        for c in &changes {
            self.safe_path(&c.path)?;
            ensure!(
                self.capture(&c.path, false)? == c.from,
                "concurrent file edit; restore stopped; redo safety snapshot retained"
            );
            match &c.to {
                Entry::File { blob, mode, .. } => atomic(&c.path, &self.blob(blob)?, *mode)?,
                Entry::Absent => {
                    fs::remove_file(&c.path)?;
                    File::open(c.path.parent().context("file parent")?)?.sync_all()?;
                }
                Entry::Skipped { .. } => unreachable!("plan filters skipped files"),
            }
            self.cache.remove(&c.path);
        }
        self.append(s, Record::Restored)?;
        Ok(changes.len())
    }
    pub fn blob(&self, id: &str) -> Result<Vec<u8>> {
        let b = fs::read(self.object_path("blobs", id)?)?;
        ensure!(hash(&b) == id, "corrupt blob {id}");
        Ok(b)
    }
    pub fn bytes(&self) -> Result<u64> {
        let mut bytes = 0;
        for e in walkdir::WalkDir::new(&self.root) {
            let e = e?;
            if e.file_type().is_file() {
                bytes += e.metadata()?.len();
            }
        }
        Ok(bytes)
    }
    pub fn gc(&mut self) -> Result<(usize, usize)> {
        let mut manifests = BTreeSet::new();
        // Retain historical restore records too: interrupted operations remain recoverable.
        for e in fs::read_dir(self.root.join("sessions"))? {
            let p = e?.path();
            if p.extension().is_none_or(|x| x != "jsonl") {
                continue;
            }
            self.read_log(&p)?;
            let bytes = fs::read(p)?;
            for l in bytes.split_inclusive(|b| *b == b'\n') {
                if l.last() != Some(&b'\n') {
                    continue;
                }
                let l: Line = serde_json::from_slice(l)?;
                match l.record {
                    Record::Turn { turn, .. } => {
                        manifests.insert(turn.start);
                        if let Some(e) = turn.end {
                            manifests.insert(e);
                        }
                    }
                    Record::Checkpoint { hash, .. } => {
                        manifests.insert(hash);
                    }
                    Record::Restore { restore, .. } => {
                        manifests.insert(restore.safety);
                        manifests.insert(restore.target);
                        manifests.insert(restore.applied);
                    }
                    _ => {}
                }
            }
        }
        let mut blobs = BTreeSet::new();
        for id in &manifests {
            for e in self.manifest(id)?.into_values() {
                if let Entry::File { blob, .. } = e
                    && !blobs.contains(&blob)
                {
                    self.blob(&blob)?;
                    blobs.insert(blob);
                }
            }
        }
        let mut counts = (0, 0);
        for (kind, live) in [("manifests", &manifests), ("blobs", &blobs)] {
            for e in walkdir::WalkDir::new(self.root.join(kind)) {
                let e = e?;
                if e.file_type().is_file()
                    && !live.contains(e.file_name().to_str().context("invalid object name")?)
                {
                    fs::remove_file(e.path())?;
                    if kind == "blobs" {
                        counts.0 += 1;
                    } else {
                        counts.1 += 1;
                    }
                }
            }
        }
        // Cached blobs may have been orphaned by interrupted checkpoints.
        self.cache.clear();
        self.cache_dirty = false;
        atomic(&self.root.join("statcache/files.json"), b"{}", 0o600)?;
        Ok(counts)
    }
}
