use super::VersionSource;

/// Finds the last commit before a UTC date ("2019-02-06").
pub type CommitAt<'a> = &'a dyn Fn(&str) -> anyhow::Result<String>;

/// Docs versions taken from a repo's history: for each (version, date), the repo as it stood just
/// before that date.
pub fn snapshot_sources<V: AsRef<str>>(
    snapshots: impl IntoIterator<Item = (V, &'static str)>,
    commit_at: CommitAt,
    to_source: impl Fn(&str, &str) -> VersionSource,
) -> anyhow::Result<Vec<VersionSource>> {
    snapshots.into_iter().map(|(version, before)| Ok(to_source(version.as_ref(), &commit_at(before)?))).collect()
}
