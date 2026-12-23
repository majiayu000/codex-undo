use codex_undo::{Entry, Manifest};
use std::collections::HashSet;
use std::io::{self, BufRead, BufReader, Read};

// Retain only a line of text while counting potentially long failure logs.
// An invalid UTF-8 line still rejects the entire count.
pub(super) fn hook_failure_count(reader: impl Read) -> io::Result<usize> {
    let mut reader = BufReader::new(reader);
    let mut line = String::new();
    let mut count = 0;
    while reader.read_line(&mut line)? != 0 {
        if !line.trim().is_empty() {
            count += 1;
        }
        line.clear();
    }
    Ok(count)
}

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

#[cfg(test)]
mod failure_count_tests {
    use super::*;

    #[test]
    fn failure_count_streams_short_lines_and_keeps_utf8_validation() {
        struct Measured<'a> {
            remaining: &'a [u8],
            max_requested: usize,
        }
        impl Read for Measured<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.max_requested = self.max_requested.max(buf.len());
                self.remaining.read(buf)
            }
        }
        let text = "failure\r\n  \n界\n".repeat(65536);
        let mut reader = Measured {
            remaining: text.as_bytes(),
            max_requested: 0,
        };
        assert_eq!(hook_failure_count(&mut reader).unwrap(), 131072);
        eprintln!("Largest read request: {}", reader.max_requested);
        assert!(
            reader.max_requested <= 8192,
            "largest read request {}",
            reader.max_requested
        );
        assert_eq!(hook_failure_count(" \nlast".as_bytes()).unwrap(), 1);
        assert!(hook_failure_count(&b"valid\n\xff"[..]).is_err());
    }
}
