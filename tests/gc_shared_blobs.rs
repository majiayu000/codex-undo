use codex_undo::{Entry, Manifest, Store, hash};
use std::alloc::{GlobalAlloc, Layout, System};
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

const PAYLOAD: usize = 131_101;
static COUNT: AtomicUsize = AtomicUsize::new(0);
struct Measure;
unsafe impl GlobalAlloc for Measure {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() == PAYLOAD {
            COUNT.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}
#[global_allocator]
static ALLOC: Measure = Measure;

#[test]
fn gc_verifies_each_live_blob_once_before_removing_orphans() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("store");
    let mut store = Store::open(root.clone()).unwrap();
    let payload = vec![42; PAYLOAD];
    let blob = hash(&payload);
    let path = root.join("blobs").join(&blob[..2]).join(&blob);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, &payload).unwrap();
    let make_manifest = |count| {
        (0..count)
            .map(|i| {
                (
                    format!("/fixture/{i}").into(),
                    Entry::File {
                        blob: blob.clone(),
                        size: PAYLOAD as u64,
                        mode: 0o644,
                    },
                )
            })
            .collect::<Manifest>()
    };
    let first = store.save_manifest(&make_manifest(64)).unwrap();
    let second = store.save_manifest(&make_manifest(65)).unwrap();
    let record =
        format!(r#"{{"event":"Checkpoint","number":1,"hash":"{first}","paths":[],"stage":"pre"}}"#);
    let record2 = format!(
        r#"{{"event":"Checkpoint","number":1,"hash":"{second}","paths":[],"stage":"stop"}}"#
    );
    let encode = |record: &str| {
        format!(
            "{{\"record\":{record},\"checksum\":\"{}\"}}\n",
            hash(record.as_bytes())
        )
    };
    fs::write(
        root.join("sessions/fixture.jsonl"),
        encode(&record) + &encode(&record2),
    )
    .unwrap();
    let orphan = root.join("blobs/unused");
    fs::write(&orphan, b"orphan").unwrap();
    COUNT.store(0, Ordering::Relaxed);
    assert_eq!(store.gc().unwrap(), (1, 0));
    let count = COUNT.load(Ordering::Relaxed);
    eprintln!("payload-sized allocations: {count}");
    assert_eq!(count, 1);
    assert_eq!(fs::read(&path).unwrap(), payload);
    assert!(!orphan.exists());
    assert_eq!(store.gc().unwrap(), (0, 0));
    fs::write(&orphan, b"orphan").unwrap();
    fs::write(&path, b"corrupt").unwrap();
    assert!(store.gc().unwrap_err().to_string().contains("corrupt blob"));
    assert!(orphan.exists());
    fs::remove_file(&path).unwrap();
    assert!(store.gc().is_err());
    assert!(orphan.exists());
}
