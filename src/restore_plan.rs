//! Recovery evidence scoped to a single restore preview.
use super::{Entry, Manifest, Restore, Store};
use anyhow::Result;
use std::path::Path;

/// Load immutable recovery manifests only when a change needs the evidence.
/// Each new plan verifies them afresh.
#[derive(Default)]
pub(super) struct Recovery(Option<(Manifest, Manifest)>);

impl Recovery {
    pub(super) fn matches(
        &mut self,
        store: &Store,
        restore: &Restore,
        path: &Path,
        current: &Entry,
    ) -> Result<bool> {
        if self.0.is_none() {
            self.0 = Some((
                store.manifest(&restore.safety)?,
                store.manifest(&restore.applied)?,
            ));
        }
        let (safety, applied) = self.0.as_ref().expect("recovery manifests loaded");
        Ok(safety.get(path) == Some(current) || applied.get(path) == Some(current))
    }
}
