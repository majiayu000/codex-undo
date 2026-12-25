#![cfg(unix)]
use codex_undo::{Store, hash};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::fs;
use std::io::Write;

thread_local! {
    static TRACK_MAX: Cell<Option<usize>> = const { Cell::new(None) };
}

struct TrackingAllocator;

fn record(size: usize) {
    TRACK_MAX.with(|max| {
        if let Some(previous) = max.get() {
            max.set(Some(previous.max(size)));
        }
    });
}

unsafe impl GlobalAlloc for TrackingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        record(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, old: Layout, size: usize) -> *mut u8 {
        record(size);
        unsafe { System.realloc(ptr, old, size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
    }
}

#[global_allocator]
static ALLOCATOR: TrackingAllocator = TrackingAllocator;

#[test]
fn torn_tail_recovery_does_not_allocate_completed_history() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("workspace");
    fs::create_dir(&cwd).unwrap();
    let mut store = Store::open(tmp.path().join("store")).unwrap();
    store
        .hook(&serde_json::json!({
            "session_id": "fixture",
            "cwd": cwd,
            "hook_event_name": "SessionStart"
        }))
        .unwrap();
    let path = store
        .root
        .join("sessions")
        .join(format!("{}.jsonl", hash(b"fixture")));
    // Build a synthetic, checksummed history of tool pairs directly so the
    // regression measures one append, not the quadratic fixture construction.
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    for n in 0..16384 {
        for active in [true, false] {
            let record = format!(r#"{{"event":"Tool","id":"fixture-{n}","active":{active}}}"#);
            writeln!(
                file,
                r#"{{"record":{record},"checksum":"{}"}}"#,
                hash(record.as_bytes())
            )
            .unwrap();
        }
    }
    file.sync_all().unwrap();
    drop(file);
    let history = fs::read(&path).unwrap();
    assert!(history.len() > 4 * 1024 * 1024);
    let original = store.load("fixture").unwrap();
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(b"{torn").unwrap();
    drop(file);
    let mut session = store.load("fixture").unwrap();
    assert!(session.active_tools.is_empty());

    TRACK_MAX.with(|max| max.set(Some(0)));
    let result = store.gap(&mut session, "synthetic final gap".into());
    let maximum = TRACK_MAX.with(|max| max.replace(None).unwrap());
    result.unwrap();

    let appended = fs::read(&path).unwrap();
    assert!(appended.starts_with(&history));
    assert!(appended.ends_with(b"\n"));
    let reloaded = store.load("fixture").unwrap();
    assert_eq!(reloaded.gaps.len(), original.gaps.len() + 2);
    assert!(reloaded.gaps.starts_with(&original.gaps));
    assert!(reloaded.gaps[original.gaps.len()].contains("recovered incomplete journal tail"));
    assert_eq!(reloaded.gaps.last().unwrap(), "synthetic final gap");
    assert!(reloaded.active_tools.is_empty());
    eprintln!(
        "history={} bytes, maximum append allocation={maximum} bytes",
        history.len()
    );
    assert!(maximum <= 64 * 1024, "append allocated {maximum} bytes");
}
