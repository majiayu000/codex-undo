use codex_undo::{Entry, Manifest};
use std::collections::HashSet;

// Keep the first path's position so the first reported error stays the same.
pub(super) fn blob_ids(manifest: &Manifest) -> impl Iterator<Item = &str> {
    let mut seen = HashSet::new();
    manifest.values().filter_map(move |entry| match entry {
        Entry::File { blob, .. } if seen.insert(blob.as_str()) => Some(blob.as_str()),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_blobs_are_checked_once_in_first_path_order() {
        let file = |id: &str, mode| Entry::File {
            blob: id.into(),
            mode,
            size: 1,
        };
        let manifest = Manifest::from([
            ("a".into(), file("z", 0o644)),
            ("b".into(), Entry::Absent),
            ("c".into(), file("a", 0o644)),
            ("d".into(), file("z", 0o755)),
            (
                "e".into(),
                Entry::Skipped {
                    reason: "skipped".into(),
                },
            ),
        ]);
        assert_eq!(blob_ids(&manifest).collect::<Vec<_>>(), ["z", "a"]);
    }
}
