mod list;

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use codex_undo::*;
use std::fs;
use std::io::{self, Read, Write};
use std::path::PathBuf;

mod status;

#[derive(Parser)]
#[command(
    version,
    about = "Local file checkpoints for official Codex. Restore while agents are idle."
)]
struct Cli {
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[arg(long, global = true)]
    session: Option<String>,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    Hook {
        event: String,
    },
    List,
    Diff {
        turn: usize,
    },
    Undo {
        #[arg(long)]
        yes: bool,
        #[arg(long)]
        force: bool,
    },
    Rewind {
        turn: usize,
        #[arg(long)]
        yes: bool,
        #[arg(long)]
        force: bool,
    },
    Redo {
        #[arg(long)]
        yes: bool,
        #[arg(long)]
        force: bool,
    },
    Status {
        #[arg(long)]
        all: bool,
    },
    Gc,
    Install {
        #[arg(long)]
        hooks_file: Option<PathBuf>,
    },
    Uninstall {
        #[arg(long)]
        hooks_file: Option<PathBuf>,
    },
}
fn hooks_path(explicit: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        return Ok(p);
    }
    let home = match std::env::var_os("CODEX_HOME") {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(std::env::var_os("HOME").context("HOME unset")?).join(".codex"),
    };
    Ok(home.join("hooks.json"))
}
fn install(path: PathBuf, remove: bool) -> Result<()> {
    use fs2::FileExt;
    use std::os::unix::fs::OpenOptionsExt;
    if remove && fs::symlink_metadata(&path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        println!("No hooks file at {}", path.display());
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    ensure!(
        !fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()),
        "refusing symlink hooks file"
    );
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(path.with_extension("codex-undo.lock"))?;
    lock.lock_exclusive()?;
    let old = match fs::read(&path) {
        Ok(b) => Some(b),
        Err(e) if remove && e.kind() == io::ErrorKind::NotFound => {
            println!("No hooks file at {}", path.display());
            return Ok(());
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let mut doc: serde_json::Value = match &old {
        Some(b) => serde_json::from_slice(b).context("invalid hooks JSON; left untouched")?,
        None => serde_json::json!({"hooks":{}}),
    };
    ensure!(doc.is_object(), "hooks config must be an object");
    if doc.get("hooks").is_none() {
        doc["hooks"] = serde_json::json!({});
    }
    let hooks = doc["hooks"]
        .as_object_mut()
        .context("hooks must be object")?;
    for groups in hooks.values_mut() {
        let groups = groups.as_array_mut().context("hook event must be array")?;
        groups.retain_mut(|group| {
            let Some(handlers) = group["hooks"].as_array_mut() else {
                return true;
            };
            let before = handlers.len();
            handlers.retain(|h| h["statusMessage"] != "codex-undo: recording checkpoint");
            before == handlers.len() || !handlers.is_empty()
        });
    }
    if !remove {
        let exe = std::env::current_exe()?.canonicalize()?;
        let quoted = format!("'{}'", exe.display().to_string().replace('\'', "'\\''"));
        for event in [
            "SessionStart",
            "UserPromptSubmit",
            "PreToolUse",
            "PostToolUse",
            "Stop",
            "Interrupt",
            "SubagentStop",
        ] {
            let groups = hooks
                .entry(event)
                .or_insert_with(|| serde_json::json!([]))
                .as_array_mut()
                .context("event must be array")?;
            groups.push(serde_json::json!({"hooks":[{"type":"command","command":format!("{quoted} hook {event}"),"timeout":if event=="Interrupt" {3}else {10},"statusMessage":"codex-undo: recording checkpoint"}]}));
        }
    }
    if let Some(old) = old {
        let backup = path.with_extension(format!(
            "codex-undo-backup-{}.json",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        ensure!(!backup.exists(), "backup collision; retry in one second");
        atomic(&backup, &old, 0o600)?;
        println!("Original configuration backed up: {}", backup.display());
    }
    atomic(&path, &serde_json::to_vec_pretty(&doc)?, 0o600)?;
    println!(
        "{} hooks in {}",
        if remove {
            "Removed codex-undo"
        } else {
            "Installed codex-undo"
        },
        path.display()
    );
    if !remove {
        println!(
            "Restart/resume Codex, open /hooks and review/trust these hooks. Run codex-undo status after a turn to verify recording."
        );
    }
    Ok(())
}
fn prompt_preview<'a>(words: impl Iterator<Item = &'a str>) -> String {
    let mut preview = String::new();
    let mut remaining = 60;
    for (index, word) in words.enumerate() {
        if index != 0 {
            preview.push(' ');
            remaining -= 1;
        }
        let mut end = 0;
        for ch in word.chars().take(remaining) {
            end += ch.len_utf8();
            remaining -= 1;
        }
        preview.push_str(&word[..end]);
        if remaining == 0 {
            break;
        }
    }
    preview
}

type DiffEntry<'a> = (&'a std::path::Path, Option<&'a Entry>, Option<&'a Entry>);

// Both manifests are already path-sorted. Walk them once, without building a
// second tree or looking each path up again.
fn diff_entries<'a>(a: &'a Manifest, b: &'a Manifest) -> impl Iterator<Item = DiffEntry<'a>> {
    use std::cmp::Ordering;
    let mut a = a.iter().peekable();
    let mut b = b.iter().peekable();
    std::iter::from_fn(move || {
        loop {
            let order = match (a.peek(), b.peek()) {
                (Some((ap, _)), Some((bp, _))) => ap.cmp(bp),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => return None,
            };
            match order {
                Ordering::Less => {
                    let (p, before) = a.next()?;
                    return Some((p.as_path(), Some(before), None));
                }
                Ordering::Greater => {
                    let (p, after) = b.next()?;
                    return Some((p.as_path(), None, Some(after)));
                }
                Ordering::Equal => {
                    let (p, before) = a.next()?;
                    let (_, after) = b.next()?;
                    if before != after {
                        return Some((p.as_path(), Some(before), Some(after)));
                    }
                }
            }
        }
    })
}
fn changed_file_count(start: &Manifest, end: &Manifest) -> usize {
    diff_entries(start, end).count()
}

fn diff_label(path: &std::path::Path) -> serde_json::Result<std::borrow::Cow<'_, str>> {
    let label = path.to_string_lossy();
    if label.bytes().any(|b| matches!(b, 0..=31 | b'"' | b'\\')) {
        serde_json::to_string(&label).map(std::borrow::Cow::Owned)
    } else {
        Ok(label)
    }
}

fn show(changes: &[Change]) {
    for c in changes {
        println!(
            "{} {}{}",
            if matches!(c.to, Entry::Absent) {
                "DELETE"
            } else if matches!(c.from, Entry::Absent) {
                "CREATE"
            } else {
                "RESTORE"
            },
            c.path.display(),
            if c.conflict {
                " [CONFLICT: unexpected current content]"
            } else {
                ""
            }
        );
    }
    println!(
        "{} file(s); missing target entries are left untouched.",
        changes.len()
    );
}
fn execute(mut store: Store, mut s: Session, target: String, yes: bool, force: bool) -> Result<()> {
    let preview = store.plan(&s, &target)?;
    show(&preview);
    ensure!(
        force || !preview.iter().any(|c| c.conflict),
        "conflicts; no files changed. Review then pass --force"
    );
    if !preview.is_empty() && !yes {
        print!("Apply these changes after a safety snapshot? [y/N] ");
        io::stdout().flush()?;
        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        if !matches!(input.trim(), "y" | "Y" | "yes") {
            println!("Cancelled; no files changed.");
            return Ok(());
        }
    }
    let n = store.restore(&mut s, &target, force, &preview)?;
    println!(
        "Restored {n} file(s). Use redo to return to the safety snapshot. Conversation unchanged; use Codex's conversation fork UI separately. Turn numbers here are local checkpoint numbers, not menu indices."
    );
    Ok(())
}
fn run(cli: Cli) -> Result<()> {
    if let Command::Install { hooks_file } = cli.command {
        return install(hooks_path(hooks_file)?, false);
    }
    if let Command::Uninstall { hooks_file } = cli.command {
        return install(hooks_path(hooks_file)?, true);
    }
    let root = match cli.data_dir {
        Some(path) => path,
        None => default_data_dir()?,
    };
    if let Command::Hook { event } = cli.command {
        let mut input = String::new();
        io::stdin()
            .take(16 * 1024 * 1024)
            .read_to_string(&mut input)?;
        let v: serde_json::Value = serde_json::from_str(&input)?;
        ensure!(
            v["hook_event_name"] == event,
            "hook event argument/input mismatch"
        );
        let mut store = Store::open(root)?;
        let result = store.hook(&v);
        if let Err(e) = &result
            && let Some(id) = v["session_id"].as_str()
        {
            let mut s = store.load(id)?;
            if !s.id.is_empty() {
                store.gap(&mut s, format!("{event} failed: {e:#}"))?;
            }
        }
        println!("{}", result?);
        return Ok(());
    }
    let mut store = Store::open(root)?;
    let failure_log = store.root.join("hook-failures.log");
    if let Ok(failures) = fs::read_to_string(&failure_log) {
        let count = failures
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count();
        if count > 0 {
            eprintln!("GAP: {count} hook failure(s) in {}", failure_log.display());
        }
    }
    match cli.command {
        Command::Gc => {
            let (b, m) = store.gc()?;
            println!(
                "Removed {b} unreachable blobs and {m} manifests. All journal history and recovery snapshots retained."
            );
            return Ok(());
        }
        Command::Status { all: true } => {
            let mut sessions = store.sessions()?;
            let unidentified = sessions.iter().filter(|s| s.id.is_empty()).count();
            if unidentified > 0 {
                eprintln!(
                    "GAP: {unidentified} journal(s) have no complete session record and are not listed"
                );
                sessions.retain(|s| !s.id.is_empty());
            }
            sessions.sort_unstable_by(|a, b| a.cwd.cmp(&b.cwd).then_with(|| a.id.cmp(&b.id)));
            for s in sessions {
                let unfinished = s.turns.iter().filter(|turn| !turn.finished).count();
                println!(
                    "{} {} turns={} gaps={} unfinished={}",
                    s.id,
                    diff_label(&s.cwd)?,
                    s.turns.len(),
                    s.gaps.len(),
                    unfinished
                );
            }
            println!(
                "Store: {} ({} bytes)",
                diff_label(&store.root)?,
                store.bytes()?
            );
            return Ok(());
        }
        _ => {}
    }
    let cwd = std::env::current_dir()?.canonicalize()?;
    let session = cli
        .session
        .or_else(|| std::env::var("CODEX_THREAD_ID").ok());
    let s = store.select(session.as_deref(), &cwd)?;
    match cli.command {
        Command::List => {
            println!(
                "Session {} {} gaps={}",
                s.id,
                diff_label(&s.cwd)?,
                s.gaps.len()
            );
            for t in s.turns.iter().rev() {
                let count =
                    list::changed_files(&t.start, t.end.as_deref(), |id| store.manifest(id))?;
                println!(
                    "{} {} {} files={}{}",
                    t.number,
                    t.time,
                    prompt_preview(t.prompt.split_whitespace()).trim_end(),
                    count.map_or("?".into(), |n| n.to_string()),
                    if t.interrupted {
                        " [interrupted]"
                    } else if !t.finished {
                        " [unfinished]"
                    } else {
                        ""
                    }
                );
            }
        }
        Command::Status { .. } => {
            let store_bytes = store.bytes()?;
            println!("Session {} | {} turns", s.id, s.turns.len());
            println!(
                "Store: {} ({} bytes)",
                diff_label(&store.root)?,
                store_bytes
            );
            println!("Coverage is partial; status cannot detect hooks that never ran.");
            for gap in &s.gaps {
                println!("GAP: {gap}");
            }
            for t in &s.turns {
                if !t.finished {
                    println!("GAP: turn {} lacks final checkpoint", t.number);
                }
            }
            println!("Outstanding tools: {}", s.active_tools.len());
            if let Some(r) = s.restore {
                println!(
                    "Last restore complete={} safety={}; redo available",
                    r.complete, r.safety
                );
            }
            if let Some(latest) = s.latest {
                let manifest = store.manifest(&latest)?;
                for blob in status::blob_ids(&manifest) {
                    store.blob(blob)?;
                }
                println!("Latest checkpoint objects verified.");
            }
        }
        Command::Diff { turn } => {
            let t = s
                .turns
                .iter()
                .find(|t| t.number == turn)
                .context("turn not found")?;
            let a = store.manifest(&t.start)?;
            let b = store.manifest(t.end.as_deref().context("turn has no end checkpoint")?)?;
            for (p, before, after) in diff_entries(&a, &b) {
                // Keep a path on one line, including in the unified diff headers.
                let label = diff_label(p)?;
                println!("{label}: {:?} -> {:?}", before, after);
                let old = match before {
                    Some(Entry::File { blob, .. }) => Some(store.blob(blob)?),
                    Some(Entry::Absent) => Some(Vec::new()),
                    _ => None,
                };
                let new = match after {
                    Some(Entry::File { blob, .. }) => Some(store.blob(blob)?),
                    Some(Entry::Absent) => Some(Vec::new()),
                    _ => None,
                };
                if let (Some(old), Some(new)) = (old, new)
                    && old != new
                {
                    if let (Ok(old), Ok(new)) =
                        (std::str::from_utf8(&old), std::str::from_utf8(&new))
                    {
                        if !old.contains('\0') && !new.contains('\0') {
                            print!(
                                "{}",
                                similar::TextDiff::from_lines(old, new)
                                    .unified_diff()
                                    .context_radius(3)
                                    .header(
                                        if matches!(before, Some(Entry::Absent)) {
                                            "/dev/null"
                                        } else {
                                            &label
                                        },
                                        if matches!(after, Some(Entry::Absent)) {
                                            "/dev/null"
                                        } else {
                                            &label
                                        },
                                    )
                            );
                        } else {
                            println!("Binary contents differ.");
                        }
                    } else {
                        println!("Binary contents differ.");
                    }
                }
            }
        }
        Command::Undo { yes, force } => {
            let target = s.turns.last().context("no turns recorded")?.start.clone();
            execute(store, s, target, yes, force)?;
        }
        Command::Rewind { turn, yes, force } => {
            let target = s
                .turns
                .iter()
                .find(|t| t.number == turn)
                .context("turn not found")?
                .start
                .clone();
            execute(store, s, target, yes, force)?;
        }
        Command::Redo { yes, force } => {
            let target = s
                .restore
                .as_ref()
                .context("no restore safety snapshot")?
                .safety
                .clone();
            execute(store, s, target, yes, force)?;
        }
        _ => bail!("unsupported command"),
    }
    Ok(())
}
fn main() {
    let cli = Cli::parse();
    let hook = matches!(cli.command, Command::Hook { .. });
    let root = cli.data_dir.clone().or_else(|| default_data_dir().ok());
    if let Err(e) = run(cli) {
        if hook {
            // Hook failures must never become a Codex blocking decision. Persist a
            // generic warning without input/tool arguments or credential-bearing output.
            if let Some(root) = root {
                let p = root.join("hook-failures.log");
                if fs::create_dir_all(&root).is_ok() {
                    use std::os::unix::fs::OpenOptionsExt;
                    if let Ok(mut f) = fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .mode(0o600)
                        .open(p)
                    {
                        let _ = writeln!(
                            f,
                            "{} checkpoint hook failed; inspect session gaps and rerun status",
                            timestamp()
                        );
                        let _ = f.sync_all();
                    }
                }
            }
            eprintln!(
                "codex-undo: checkpoint failed; coverage gap recorded (hook permits tool execution)"
            );
            println!("{{}}");
        } else {
            eprintln!("codex-undo: {e:#}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod prompt_tests {
    use super::prompt_preview;
    use std::cell::Cell;

    #[test]
    fn list_preview_only_consumes_words_that_fit() {
        let seen = Cell::new(0);
        let words = std::iter::repeat_n("東京", 4096).inspect(|_| seen.set(seen.get() + 1));
        let preview = prompt_preview(words);
        assert_eq!(preview, "東京 ".repeat(20));
        assert_eq!(seen.get(), 21);
        assert_eq!(
            prompt_preview(
                "  first	second
 third "
                    .split_whitespace()
            ),
            "first second third"
        );
        assert_eq!(prompt_preview(std::iter::empty()), "");
    }
}

#[cfg(test)]
mod diff_entries_tests {
    use super::*;

    #[test]
    fn sorted_diff_matches_union_for_all_small_manifest_pairs() {
        use std::collections::BTreeSet;
        let manifest = |mut code: usize| -> Manifest {
            ["a", "b", "c", "d"]
                .into_iter()
                .filter_map(|path| {
                    let entry = match code % 3 {
                        0 => None,
                        1 => Some(Entry::Absent),
                        _ => Some(Entry::File {
                            blob: "synthetic".into(),
                            mode: 0o644,
                            size: 9,
                        }),
                    };
                    code /= 3;
                    entry.map(|entry| (PathBuf::from(path), entry))
                })
                .collect()
        };
        for left in 0..81 {
            for right in 0..81 {
                let a = manifest(left);
                let b = manifest(right);
                let reference = a
                    .keys()
                    .chain(b.keys())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .filter_map(|p| {
                        let (before, after) = (a.get(p), b.get(p));
                        (before != after).then_some((p.as_path(), before, after))
                    })
                    .collect::<Vec<_>>();
                assert_eq!(diff_entries(&a, &b).collect::<Vec<_>>(), reference);
            }
        }
    }
}

#[cfg(test)]
mod diff_label_tests {
    use super::diff_label;
    use std::borrow::Cow;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    #[test]
    fn only_plain_valid_paths_can_borrow_their_original_label() {
        let plain = "folder/简报 v2.txt";
        assert!(matches!(diff_label(Path::new(plain)).unwrap(), Cow::Borrowed(s) if s == plain));
        let quoted = "folder/a\nb";
        assert!(
            matches!(diff_label(Path::new(quoted)).unwrap(), Cow::Owned(s)
            if s == serde_json::to_string(quoted).unwrap())
        );
        let bytes = OsStr::from_bytes(b"folder/invalid-\xff");
        assert!(
            matches!(diff_label(Path::new(bytes)).unwrap(), Cow::Owned(s)
            if s == "folder/invalid-�")
        );
    }
}

#[cfg(test)]
mod list_count_tests {
    use super::*;
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    struct CountAlloc;
    thread_local! { static COUNT: Cell<Option<usize>> = const { Cell::new(None) }; }
    #[global_allocator]
    static ALLOC: CountAlloc = CountAlloc;

    unsafe impl GlobalAlloc for CountAlloc {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let _ = COUNT.try_with(|count| {
                if let Some(value) = count.get() {
                    count.set(Some(value + 1));
                }
            });
            unsafe { System.alloc(layout) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) };
        }
    }

    #[test]
    fn list_counts_changed_paths_without_allocating_a_union() {
        let before: Manifest = (0..128)
            .map(|i| (PathBuf::from(format!("file-{i:03}")), Entry::Absent))
            .collect();
        let mut after = before.clone();
        after.remove(std::path::Path::new("file-000"));
        after.insert(
            PathBuf::from("file-001"),
            Entry::File {
                blob: "synthetic".into(),
                mode: 0o644,
                size: 9,
            },
        );
        after.insert(PathBuf::from("file-new"), Entry::Absent);
        COUNT.with(|count| count.set(Some(0)));
        let changed = changed_file_count(&before, &after);
        let allocations = COUNT.with(|count| count.replace(None).unwrap());
        assert_eq!(changed, 3);
        assert_eq!(allocations, 0);
    }
    #[test]
    fn list_preview_allocates_once_for_one_long_word() {
        for word in ["a".repeat(4096), "界".repeat(4096), "🐈".repeat(4096)] {
            COUNT.with(|count| count.set(Some(0)));
            let preview = prompt_preview(std::iter::once(word.as_str()));
            let allocations = COUNT.with(|count| count.replace(None).unwrap());
            assert_eq!(preview, word.chars().take(60).collect::<String>());
            assert_eq!(allocations, 1, "preview allocations");
        }
        assert_eq!(prompt_preview(["ab", "界", "🐈x"].into_iter()), "ab 界 🐈x");
    }
}
