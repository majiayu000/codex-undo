use codex_undo::{Manifest, Store, Turn, hash};
use std::{fs, process::Command};

#[test]
fn list_omits_a_separator_when_no_next_character_fits() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("store");
    let store = Store::open(root.clone()).unwrap();
    let start = store.save_manifest(&Manifest::new()).unwrap();
    let session = format!(
        r#"{{"event":"Session","id":"fixture","cwd":{},"source":"test"}}"#,
        serde_json::to_string(temp.path()).unwrap()
    );
    let first = "界".repeat(59);
    let prompts = [
        (1, format!("{first} next")),
        (2, format!("{} next", "界".repeat(58))),
    ];
    let mut records = vec![session];
    for (number, prompt) in prompts {
        let turn = Turn {
            id: format!("turn-{number}"),
            number,
            time: 1,
            prompt,
            start: start.clone(),
            end: None,
            interrupted: false,
            finished: false,
        };
        records.push(format!(
            r#"{{"event":"Turn","turn":{},"paths":[]}}"#,
            serde_json::to_string(&turn).unwrap()
        ));
    }
    let body: String = records
        .iter()
        .map(|r| {
            format!(
                "{{\"record\":{r},\"checksum\":\"{}\"}}\n",
                hash(r.as_bytes())
            )
        })
        .collect();
    fs::write(
        root.join("sessions")
            .join(format!("{}.jsonl", hash(b"fixture"))),
        body,
    )
    .unwrap();
    drop(store);
    let output = Command::new(env!("CARGO_BIN_EXE_codex-undo"))
        .env_clear()
        .current_dir(temp.path())
        .arg("--data-dir")
        .arg(root)
        .args(["--session", "fixture", "list"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.contains(&format!("1 1 {first} files=? [unfinished]\n")),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("2 1 {} n files=? [unfinished]\n", "界".repeat(58))),
        "{stdout}"
    );
}

#[test]
fn list_keeps_multiline_working_directory_in_one_header() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("store");
    let store = Store::open(root.clone()).unwrap();
    let cwd = temp.path().join("two\nlines");
    fs::create_dir(&cwd).unwrap();
    let path = serde_json::to_string(&cwd).unwrap();
    let record = format!(r#"{{"event":"Session","id":"fixture","cwd":{path},"source":"test"}}"#);
    fs::write(
        root.join("sessions")
            .join(format!("{}.jsonl", hash(b"fixture"))),
        format!(
            "{{\"record\":{record},\"checksum\":\"{}\"}}\n",
            hash(record.as_bytes())
        ),
    )
    .unwrap();
    drop(store);
    let output = Command::new(env!("CARGO_BIN_EXE_codex-undo"))
        .env_clear()
        .current_dir(temp.path())
        .arg("--data-dir")
        .arg(root)
        .args(["--session", "fixture", "list"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("Session fixture {path} gaps=0\n")
    );
}
