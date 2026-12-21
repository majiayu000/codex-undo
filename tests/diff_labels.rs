#![cfg(unix)]
use codex_undo::{Entry, Manifest, Store, Turn, hash};
use std::fs;
use std::process::Command;

// Create the minimal checksummed journal directly. No hooks or file restores.
fn diff(name: &str, content: &[u8], mode_only: bool) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("data");
    let store = Store::open(root.clone()).unwrap();
    let path = tmp.path().join(name);
    let blob = hash(content);
    let dir = root.join("blobs").join(&blob[..2]);
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join(&blob), content).unwrap();
    let manifest = |entry| {
        store
            .save_manifest(&Manifest::from([(path.clone(), entry)]))
            .unwrap()
    };
    let turn = Turn {
        id: "t1".into(),
        number: 1,
        time: 1,
        prompt: "example".into(),
        start: manifest(if mode_only {
            Entry::File {
                blob: blob.clone(),
                mode: 0o755,
                size: content.len() as u64,
            }
        } else {
            Entry::Absent
        }),
        end: Some(manifest(Entry::File {
            blob,
            mode: 0o644,
            size: content.len() as u64,
        })),
        interrupted: false,
        finished: true,
    };
    let mut journal = String::new();
    for record in [
        format!(
            r#"{{"event":"Session","id":"demo","cwd":{},"source":"test"}}"#,
            serde_json::to_string(tmp.path()).unwrap()
        ),
        format!(
            r#"{{"event":"Turn","turn":{},"paths":[]}}"#,
            serde_json::to_string(&turn).unwrap()
        ),
    ] {
        let checksum = hash(record.as_bytes());
        journal.push_str(&format!(
            "{{\"record\":{record},\"checksum\":\"{checksum}\"}}\n"
        ));
    }
    let journal_path = root
        .join("sessions")
        .join(format!("{}.jsonl", hash(b"demo")));
    fs::write(&journal_path, &journal).unwrap();
    drop(store);
    let result = Command::new(env!("CARGO_BIN_EXE_codex-undo"))
        .env_clear()
        .current_dir(tmp.path())
        .arg("--data-dir")
        .arg(&root)
        .args(["--session", "demo", "diff", "1"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(fs::read_to_string(journal_path).unwrap(), journal);
    String::from_utf8(result.stdout)
        .unwrap()
        .replace(tmp.path().to_str().unwrap(), "PROJECT")
}

#[test]
fn unusual_file_names_stay_in_one_unambiguous_diff_label() {
    for name in [
        "first\nsecond.txt",
        "columns\ttwo.txt",
        r#"quote"and\slash"#,
    ] {
        let out = diff(name, b"added\n", false);
        let label = serde_json::to_string(&format!("PROJECT/{name}")).unwrap();
        assert!(out.starts_with(&format!("{label}: ")), "{out}");
        assert!(
            out.contains(&format!("\n--- /dev/null\n+++ {label}\n@@ ")),
            "{out}"
        );
        assert_eq!(out.lines().count(), 5);
        assert!(out.ends_with("+added\n"));
    }
}

#[test]
fn plain_unicode_and_spaced_names_retain_their_original_label() {
    let out = diff("简报 v2.txt", b"added\n", false);
    assert!(out.starts_with("PROJECT/简报 v2.txt: "));
    assert!(out.contains("\n--- /dev/null\n+++ PROJECT/简报 v2.txt\n@@ "));
}

#[test]
fn binary_mode_only_diff_does_not_report_content_changes() {
    let binary = b"\x00binary";
    let out = diff("fixture.bin", binary, true);
    assert!(out.starts_with("PROJECT/fixture.bin: "), "{out}");
    assert!(!out.contains("Binary contents differ."), "{out}");
    let added = diff("fixture.bin", binary, false);
    assert!(added.contains("Binary contents differ."), "{added}");
}
