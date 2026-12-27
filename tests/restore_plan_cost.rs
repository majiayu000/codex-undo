use codex_undo::{Change, Entry, Manifest, Restore, Session, Store};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::fs;

thread_local! {
    static TRACK: Cell<Option<(usize, usize, usize)>> = const { Cell::new(None) };
}
struct Measure;
fn record(size: usize) {
    TRACK.with(|track| {
        if let Some((a, b, count)) = track.get() {
            track.set(Some((a, b, count + usize::from(size == a || size == b))));
        }
    });
}
unsafe impl GlobalAlloc for Measure {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record(layout.size());
        unsafe { System.alloc(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        record(size);
        unsafe { System.realloc(ptr, layout, size) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}
#[global_allocator]
static ALLOC: Measure = Measure;

#[test]
fn interrupted_restore_plans_read_each_recovery_manifest_once() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().canonicalize().unwrap().join("workspace");
    fs::create_dir(&cwd).unwrap();
    let mut store = Store::open(tmp.path().join("store")).unwrap();
    let mut target = Manifest::new();
    let mut safety = Manifest::new();
    let mut applied = Manifest::new();
    let mut expected = Vec::new();
    for n in 0..128 {
        let path = cwd.join(format!("file-{n:03}"));
        fs::write(&path, format!("current-{n}")).unwrap();
        let current = store.capture(&path, false).unwrap();
        let absent = Entry::Absent;
        target.insert(path.clone(), absent.clone());
        safety.insert(
            path.clone(),
            if n % 3 == 0 {
                current.clone()
            } else {
                absent.clone()
            },
        );
        applied.insert(
            path.clone(),
            if n % 3 == 1 {
                current.clone()
            } else {
                absent.clone()
            },
        );
        expected.push(Change {
            path,
            from: current,
            to: absent,
            conflict: n % 3 == 2,
        });
    }
    let target_id = store.save_manifest(&target).unwrap();
    let safety_id = store.save_manifest(&safety).unwrap();
    let applied_id = store.save_manifest(&applied).unwrap();
    let a = serde_json::to_vec(&safety).unwrap().len();
    let b = serde_json::to_vec(&applied).unwrap().len();
    assert_ne!(a, b);
    let mut session = Session {
        cwd,
        tracked: target.keys().cloned().collect(),
        latest: Some(target_id.clone()),
        restore: Some(Restore {
            safety: safety_id.clone(),
            target: target_id.clone(),
            applied: applied_id,
            time: 0,
            complete: false,
        }),
        ..Session::default()
    };
    TRACK.with(|t| t.set(Some((a, b, 0))));
    let result = store.plan(&session, &target_id);
    let (_, _, count) = TRACK.with(|t| t.replace(None).unwrap());
    assert_eq!(result.unwrap(), expected);
    eprintln!(
        "recovery manifest-sized allocations={count}, bytes={a}+{b}, changed={}",
        expected.len()
    );
    // No repeated full reads/deserialization of immutable recovery objects.
    assert!(count <= 2, "{count} recovery manifest allocations");

    session.restore.as_mut().unwrap().complete = true;
    assert!(
        store
            .plan(&session, &target_id)
            .unwrap()
            .iter()
            .all(|c| c.conflict)
    );
    session.restore.as_mut().unwrap().complete = false;
    fs::write(store.root.join("manifests").join(safety_id), b"corrupt").unwrap();
    // Corruption must still fail as soon as recovery evidence is needed.
    assert!(
        store
            .plan(&session, &target_id)
            .unwrap_err()
            .to_string()
            .contains("corrupt manifest")
    );
    // No changes: preserve lazy validation and do not need the recovery evidence.
    for change in &expected {
        fs::remove_file(&change.path).unwrap();
    }
    assert!(store.plan(&session, &target_id).unwrap().is_empty());
}
