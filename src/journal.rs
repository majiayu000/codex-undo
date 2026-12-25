use super::{Line, Record, Session, hash, libc_no_follow};
use anyhow::{Context, Result};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const RECOVERED_TAIL: &str = "recovered incomplete journal tail; previous durable records retained";

// Search only the incomplete suffix, using constant scratch space even
// when the completed history is large.
fn complete_boundary(mut reader: impl Read + Seek, mut end: u64) -> Result<u64> {
    let mut block = [0u8; 8192];
    while end != 0 {
        let start = end.saturating_sub(block.len() as u64);
        let chunk = &mut block[..(end - start) as usize];
        reader.seek(SeekFrom::Start(start))?;
        reader.read_exact(chunk)?;
        if let Some(index) = chunk.iter().rposition(|b| *b == b'\n') {
            return Ok(start + index as u64 + 1);
        }
        end = start;
    }
    Ok(0)
}

fn encode(record: &Record) -> Result<Vec<u8>> {
    let checksum = hash(&serde_json::to_vec(record)?);
    let mut bytes = serde_json::to_vec(&Line {
        record: record.clone(),
        checksum,
    })?;
    bytes.push(b'\n');
    Ok(bytes)
}

pub(super) fn append(path: &Path, session: &mut Session, record: Record) -> Result<()> {
    let next = encode(&record)?;
    let mut f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc_no_follow())
        .open(path)?;
    let mut recovery = None;
    let len = f.seek(SeekFrom::End(0))?;
    let mut last = *b"\n";
    if len != 0 {
        f.seek(SeekFrom::End(-1))?;
        f.read_exact(&mut last)?;
    }
    if last[0] != b'\n' {
        let end = complete_boundary(&mut f, len)?;
        // The incomplete-tail warning in read_log is transient. Keep a
        // durable warning when normal recording trims the tail, so the next
        // status still reports incomplete historical coverage.
        if !session.gaps.iter().any(|g| g == RECOVERED_TAIL) {
            let gap = Record::Gap {
                message: RECOVERED_TAIL.into(),
            };
            let bytes = encode(&gap)?;
            f.set_len(end)?;
            f.write_all(&bytes)?;
            recovery = Some(gap);
        } else {
            f.set_len(end)?;
        }
    }
    f.write_all(&next)?;
    f.sync_all()?;
    File::open(path.parent().context("journal parent")?)?.sync_all()?;
    if let Some(gap) = recovery {
        session.apply(gap);
    }
    session.apply(record);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn boundary_matches_last_newline_across_blocks() {
        for prefix in [0, 1, 8191, 8192, 8193, 16384] {
            for suffix in [0, 1, 8191, 8192, 8193, 16384] {
                let mut data = vec![b'x'; prefix];
                if prefix != 0 {
                    data[prefix - 1] = b'\n';
                }
                data.extend(std::iter::repeat_n(b'y', suffix));
                assert_eq!(
                    complete_boundary(Cursor::new(&data), data.len() as u64).unwrap(),
                    prefix as u64
                );
            }
        }
    }
}
