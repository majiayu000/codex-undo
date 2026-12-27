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
fn loading_completed_history_only_allocates_per_record_not_whole_file() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("workspace");
    fs::create_dir(&cwd).unwrap();
    let store_path = tmp.path().join("store");
    let mut store = Store::open(store_path.clone()).unwrap();
    store
        .hook(&serde_json::json!({
            "session_id": "fixture",
            "cwd": cwd,
            "hook_event_name": "SessionStart"
        }))
        .unwrap();
    let initial = store.load("fixture").unwrap();
    let path = store
        .root
        .join("sessions")
        .join(format!("{}.jsonl", hash(b"fixture")));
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
    // A complete record larger than the buffered reader must still be parsed.
    let message = "é".repeat(9216);
    let record = serde_json::json!({"event":"Gap","message":message});
    // Checksum is over the canonical Record field order, not Value's key order.
    let record = serde_json::to_string(&record).unwrap();
    writeln!(
        file,
        r#"{{"record":{record},"checksum":"{}"}}"#,
        hash(record.as_bytes())
    )
    .unwrap();
    file.write_all(b"{torn").unwrap();
    file.sync_all().unwrap();
    drop(file);
    let history_len = fs::metadata(&path).unwrap().len();
    assert!(history_len > 4 * 1024 * 1024);

    TRACK_MAX.with(|max| max.set(Some(0)));
    let result = store.load("fixture");
    let maximum = TRACK_MAX.with(|max| max.replace(None).unwrap());
    let session = result.unwrap();
    assert_eq!(session.id, "fixture");
    assert!(session.active_tools.is_empty());
    assert_eq!(session.gaps.len(), initial.gaps.len() + 2);
    assert!(session.gaps.starts_with(&initial.gaps));
    assert_eq!(session.gaps[initial.gaps.len()], message);
    assert_eq!(
        session.gaps[initial.gaps.len() + 1],
        "incomplete journal tail; previous durable records retained"
    );
    eprintln!("history={history_len} bytes, maximum load allocation={maximum} bytes");
    assert!(maximum <= 64 * 1024, "load allocated {maximum} bytes");
}
