use codex_undo::hash;
use std::fs;
use std::path::Path;
use std::process::Command;

fn journal(dir: &Path, workspace: &Path, id: &str, torn_tail: bool) {
    let record = format!(
        r#"{{"event":"Session","id":{},"cwd":{},"source":"fixture"}}"#,
        serde_json::to_string(id).unwrap(),
        serde_json::to_string(workspace).unwrap()
    );
    let checksum = hash(record.as_bytes());
    let body = format!(
        "{{\"record\":{record},\"checksum\":\"{checksum}\"}}\n{}",
        if torn_tail { "{" } else { "" },
    );
    fs::write(dir.join(format!("{}.jsonl", hash(id.as_bytes()))), body).unwrap();
}

#[test]
fn overview_reports_unidentified_journals_without_inventing_session_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("project");
    fs::create_dir(&project).unwrap();
    let store = tmp.path().join("store");
    let journals = store.join("sessions");
    fs::create_dir_all(&journals).unwrap();
    // Simulate interrupted initial and later appends, using only synthetic logs.
    journal(&journals, &project, "fixture-b", true);
    fs::write(journals.join("incomplete.jsonl"), b"{").unwrap();
    fs::write(journals.join("empty.jsonl"), b"").unwrap();
    journal(&journals, &project, "fixture-a", false);

    let result = Command::new(env!("CARGO_BIN_EXE_codex-undo"))
        .current_dir(&project)
        .arg("--data-dir")
        .arg(&store)
        .args(["status", "--all"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);
    let stdout = String::from_utf8(result.stdout).unwrap();
    let rows: Vec<_> = stdout
        .lines()
        .filter(|line| !line.starts_with("Store:"))
        .collect();
    assert_eq!(
        rows,
        [
            format!(
                "fixture-a {} turns=0 gaps=0 unfinished=0",
                project.display()
            ),
            format!(
                "fixture-b {} turns=0 gaps=1 unfinished=0",
                project.display()
            )
        ]
    );
    let stderr = String::from_utf8(result.stderr).unwrap();
    assert_eq!(
        stderr.trim(),
        "GAP: 2 journal(s) have no complete session record and are not listed"
    );
    assert_eq!(fs::read(journals.join("incomplete.jsonl")).unwrap(), b"{");
}

#[test]
#[cfg(unix)]
fn overview_keeps_a_workspace_with_a_newline_on_one_row() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("first\nsecond");
    fs::create_dir(&project).unwrap();
    let store = tmp.path().join("store");
    let journals = store.join("sessions");
    fs::create_dir_all(&journals).unwrap();
    journal(&journals, &project, "fixture", false);

    let output = Command::new(env!("CARGO_BIN_EXE_codex-undo"))
        .current_dir(tmp.path())
        .arg("--data-dir")
        .arg(store)
        .args(["status", "--all"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let label = serde_json::to_string(&project.to_string_lossy()).unwrap();
    let rows: Vec<_> = stdout
        .lines()
        .filter(|s| !s.starts_with("Store:"))
        .collect();
    assert_eq!(
        rows,
        [format!("fixture {label} turns=0 gaps=0 unfinished=0")]
    );
}

#[test]
fn overview_counts_only_nonblank_hook_failures() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("store");
    fs::create_dir_all(&store).unwrap();
    let path = store.join("hook-failures.log");
    for (contents, expected) in [("\n \t\r\n", 0), ("failed once\n\n \t\nfailed twice", 2)] {
        fs::write(&path, contents).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_codex-undo"))
            .env_clear()
            .current_dir(tmp.path())
            .arg("--data-dir")
            .arg(&store)
            .args(["status", "--all"])
            .output()
            .unwrap();
        assert!(output.status.success());
        let stderr = String::from_utf8(output.stderr).unwrap();
        if expected == 0 {
            assert!(stderr.is_empty(), "{stderr}");
        } else {
            assert!(stderr.contains("GAP: 2 hook failure(s)"), "{stderr}");
        }
    }
}

#[test]
fn overview_keeps_multiline_store_path_on_one_summary_row() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("first\nsecond");
    fs::create_dir_all(store.join("sessions")).unwrap();
    journal(&store.join("sessions"), tmp.path(), "fixture", false);
    let label = serde_json::to_string(&store.canonicalize().unwrap().to_string_lossy()).unwrap();
    for args in [
        &["status", "--all"][..],
        &["--session", "fixture", "status"][..],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_codex-undo"))
            .env_clear()
            .current_dir(tmp.path())
            .arg("--data-dir")
            .arg(&store)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        let summary = stdout
            .lines()
            .find(|line| line.starts_with("Store:"))
            .unwrap();
        assert!(
            summary.starts_with(&format!("Store: {label} (")),
            "{stdout}"
        );
        assert!(summary.ends_with(" bytes)"), "{stdout}");
    }
}
