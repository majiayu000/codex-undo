//! Coverage warnings shared by turn-start and subsequent checkpoints.
use super::{Entry, Session, Store};
use anyhow::Result;

pub(super) fn report_skipped(store: &Store, session: &mut Session, id: &str) -> Result<()> {
    for (path, entry) in store.manifest(id)? {
        if let Entry::Skipped { reason } = entry {
            store.gap(session, format!("skipped {}: {reason}", path.display()))?;
        }
    }
    Ok(())
}
