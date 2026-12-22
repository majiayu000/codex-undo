#![cfg(unix)]
use std::fs;
use std::path::Path;
use std::process::Command;

fn status(project: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codex-undo"));
    cmd.env_clear()
        .current_dir(project)
        .args(["status", "--all"]);
    cmd
}

#[test]
fn invalid_xdg_does_not_create_a_project_local_store() {
    for xdg in ["", "relative/share"] {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        let home = tmp.path().join("home");
        fs::create_dir(&project).unwrap();
        fs::create_dir(&home).unwrap();
        let out = status(&project)
            .env("HOME", &home)
            .env("XDG_DATA_HOME", xdg)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(fs::read_dir(&project).unwrap().next().is_none(), "{xdg:?}");
        let platform = if cfg!(target_os = "macos") {
            "Library/Application Support"
        } else {
            ".local/share"
        };
        assert!(home.join(platform).join("codex-undo/sessions").is_dir());
    }
}

#[test]
fn relative_xdg_without_home_cannot_silently_switch_stores() {
    let tmp = tempfile::tempdir().unwrap();
    let out = status(tmp.path())
        .env("XDG_DATA_HOME", "relative")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("HOME is unset")
    );
    assert!(!tmp.path().join("relative").exists());
}

#[test]
fn valid_xdg_and_explicit_old_store_paths_remain_usable_without_home() {
    let tmp = tempfile::tempdir().unwrap();
    let absolute = tmp.path().join("valid data");
    let out = status(tmp.path())
        .env("XDG_DATA_HOME", &absolute)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(absolute.join("codex-undo/sessions").is_dir());

    let legacy = "relative/share/codex-undo";
    for flag in [false, true] {
        let mut cmd = status(tmp.path());
        cmd.env("XDG_DATA_HOME", "relative/share");
        if flag {
            cmd.env("CODEX_UNDO_DATA_DIR", "unused")
                .args(["--data-dir", legacy]);
        } else {
            cmd.env("CODEX_UNDO_DATA_DIR", legacy);
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let directory = tmp.path().join(legacy).canonicalize().unwrap();
        assert!(
            String::from_utf8(out.stdout)
                .unwrap()
                .contains(directory.to_str().unwrap())
        );
        assert!(!tmp.path().join("unused").exists());
    }
}
