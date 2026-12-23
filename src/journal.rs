use super::{Line, Record, Session, hash, libc_no_follow};
use anyhow::{Context, Result};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const RECOVERED_TAIL: &str = "recovered incomplete journal tail; previous durable records retained";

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
    let mut old = Vec::new();
    f.read_to_end(&mut old)?;
    let mut recovery = None;
    if !old.is_empty() && old.last() != Some(&b'\n') {
        // The incomplete-tail warning in read_log is transient. Keep a
        // durable warning when normal recording trims the tail, so the next
        // status still reports incomplete historical coverage.
        let end = old.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        if !session.gaps.iter().any(|g| g == RECOVERED_TAIL) {
            let gap = Record::Gap {
                message: RECOVERED_TAIL.into(),
            };
            let bytes = encode(&gap)?;
            f.set_len(end as u64)?;
            f.write_all(&bytes)?;
            recovery = Some(gap);
        } else {
            f.set_len(end as u64)?;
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
