use codex_undo::hash;
use serde_json::json;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn command(cwd: &Path, store: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codex-undo"));
    command
        .env_clear()
        .current_dir(cwd)
        .arg("--data-dir")
        .arg(store)
        .args(["--session", "fixture"]);
    command
}

fn hook(cwd: &Path, store: &Path, event: &str, turn: &str) {
    let mut child = command(cwd, store)
        .args(["hook", event])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let input = json!({"session_id":"fixture", "cwd":cwd, "hook_event_name":event,
        "turn_id":turn, "prompt":"synthetic turn"});
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.to_string().as_bytes())
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);
    assert!(result.stderr.is_empty(), "{:?}", result.stderr);
}

fn status(cwd: &Path, store: &Path) -> String {
    let result = command(cwd, store).arg("status").output().unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);
    String::from_utf8(result.stdout).unwrap()
}

fn append_torn(path: &Path) {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    file.write_all(b"{partial").unwrap();
    file.sync_all().unwrap();
}

#[test]
fn later_torn_append_remains_visible_after_recording_resumes() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("workspace");
    fs::create_dir(&cwd).unwrap();
    let store = tmp.path().join("store");
    let journal = store
        .join("sessions")
        .join(format!("{}.jsonl", hash(b"fixture")));
    hook(&cwd, &store, "UserPromptSubmit", "1");
    hook(&cwd, &store, "Stop", "1");
    let durable = fs::read(&journal).unwrap();
    append_torn(&journal);
    assert!(status(&cwd, &store).contains("incomplete journal tail"));
    hook(&cwd, &store, "UserPromptSubmit", "2");
    hook(&cwd, &store, "Stop", "2");
    let recovered = fs::read(&journal).unwrap();
    assert!(recovered.starts_with(&durable));
    assert!(recovered.ends_with(b"\n"));
    let result = status(&cwd, &store);
    assert!(result.contains("2 turns"));
    assert!(
        result.contains("GAP:") && result.contains("incomplete journal tail"),
        "{result}"
    );
    // Another torn suffix should keep one durable warning, not accumulate
    // identical messages each time the journal resumes.
    append_torn(&journal);
    hook(&cwd, &store, "UserPromptSubmit", "3");
    hook(&cwd, &store, "Stop", "3");
    let result = status(&cwd, &store);
    assert!(result.contains("3 turns"));
    assert_eq!(
        result.matches("incomplete journal tail").count(),
        1,
        "{result}"
    );
}

#[test]
fn initial_torn_append_is_reported_after_first_complete_session_record() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("workspace");
    fs::create_dir(&cwd).unwrap();
    let store = tmp.path().join("store");
    let journals = store.join("sessions");
    fs::create_dir_all(&journals).unwrap();
    let journal = journals.join(format!("{}.jsonl", hash(b"fixture")));
    append_torn(&journal);
    hook(&cwd, &store, "UserPromptSubmit", "1");
    hook(&cwd, &store, "Stop", "1");
    let result = status(&cwd, &store);
    assert!(result.contains("1 turns"));
    assert!(
        result.contains("GAP:") && result.contains("incomplete journal tail"),
        "{result}"
    );
    assert!(fs::read(&journal).unwrap().ends_with(b"\n"));
}
