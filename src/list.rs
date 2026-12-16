use anyhow::Result;
use codex_undo::Manifest;
use std::collections::BTreeSet;

pub(super) fn changed_files(
    start_id: &str,
    end_id: Option<&str>,
    mut load: impl FnMut(&str) -> Result<Manifest>,
) -> Result<Option<usize>> {
    // Verify the start object even for identical or unfinished checkpoints.
    let start = load(start_id)?;
    let Some(end_id) = end_id else {
        return Ok(None);
    };
    if end_id == start_id {
        return Ok(Some(0));
    }
    let end = load(end_id)?;
    let count = start
        .keys()
        .chain(end.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|p| start.get(*p) != end.get(*p))
        .count();
    Ok(Some(count))
}

#[cfg(test)]
mod tests {
    use super::*;
    use codex_undo::Entry;

    #[test]
    fn equal_ids_still_verify_the_manifest_once() {
        let mut calls = 0;
        let count = changed_files("same", Some("same"), |_| {
            calls += 1;
            Ok(Manifest::new())
        })
        .unwrap();
        assert_eq!(count, Some(0));
        assert_eq!(calls, 1);
        assert!(changed_files("same", Some("same"), |_| anyhow::bail!("missing")).is_err());
    }

    #[test]
    fn unfinished_or_distinct_manifests_keep_their_original_counts() {
        let load = |id: &str| Ok(Manifest::from([(id.into(), Entry::Absent)]));
        assert_eq!(changed_files("old", None, load).unwrap(), None);
        assert_eq!(changed_files("old", Some("new"), load).unwrap(), Some(2));
    }
}
