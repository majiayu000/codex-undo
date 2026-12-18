use codex_undo::hash;
use std::fs;
use std::path::Path;
use std::process::Command;

fn journal(dir: &Path, workspace: &Path, id: &str) {
    let record = format!(
        r#"{{"event":"Session","id":{},"cwd":{},"source":"fixture"}}"#,
        serde_json::to_string(id).unwrap(),
        serde_json::to_string(workspace).unwrap()
    );
    let checksum = hash(record.as_bytes());
    fs::write(
        dir.join(format!("{}.jsonl", hash(id.as_bytes()))),
        format!("{{\"record\":{record},\"checksum\":\"{checksum}\"}}\n"),
    )
    .unwrap();
}

#[test]
fn status_labels_store_size_separately_from_the_selected_session() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().canonicalize().unwrap();
    let store = workspace.join("store");
    let journals = store.join("sessions");
    fs::create_dir_all(&journals).unwrap();
    let run = |args: &[&str]| {
        let result = Command::new(env!("CARGO_BIN_EXE_codex-undo"))
            .current_dir(&workspace)
            .arg("--data-dir")
            .arg(&store)
            .env_remove("CODEX_THREAD_ID")
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success(), "{:?}", result.stderr);
        String::from_utf8(result.stdout).unwrap()
    };
    journal(&journals, &workspace, "fixture-selected");
    let before = run(&["status", "--all"]);
    journal(&journals, &workspace, "fixture-other");
    let all = run(&["status", "--all"]);
    let single = run(&["status", "--session", "fixture-selected"]);
    let before_total = before
        .lines()
        .find(|line| line.starts_with("Store:"))
        .unwrap();
    let all_total = all.lines().find(|line| line.starts_with("Store:")).unwrap();
    assert_ne!(before_total, all_total);
    assert_eq!(
        single.lines().next(),
        Some("Session fixture-selected | 0 turns")
    );
    assert_eq!(
        single.lines().find(|line| line.starts_with("Store:")),
        Some(all_total)
    );
    assert!(!single.contains("fixture-other"));
}
