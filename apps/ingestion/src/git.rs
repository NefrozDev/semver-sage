use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, bail};
use semver_sage_core::js::{JsRegex, escape_regex, group, js_regex};

fn git(args: &[&str], dir: Option<&Path>) -> anyhow::Result<String> {
    let mut command = Command::new("git");
    // Windows refuses long paths without it.
    command.args(["-c", "core.longpaths=true"]).args(args);
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    let output = command.output().context("git could not be started")?;
    if !output.status.success() {
        bail!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Runs a git command in `dir` and returns its trimmed output.
pub fn git_in(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    git(args, Some(dir))
}

fn remote(repo: &str) -> String {
    format!("https://github.com/{repo}.git")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseTag {
    pub tag: String,
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

/// Stable release tags of a GitHub repo, no pre-releases: "v18.20.8", "17.3.12", or with a package
/// prefix in monorepos ("svelte@5.57.2" with prefix "svelte@").
pub fn list_release_tags(repo: &str, prefix: &str) -> anyhow::Result<Vec<ReleaseTag>> {
    Ok(parse_release_tags(&git(&["ls-remote", "--tags", "--refs", &remote(repo)], None)?, prefix))
}

fn parse_release_tags(ls_remote: &str, prefix: &str) -> Vec<ReleaseTag> {
    let release = js_regex(&format!(r"^{}v?(\d+)\.(\d+)\.(\d+)$", escape_regex(prefix)), "");
    ls_remote
        .lines()
        .filter_map(|line| {
            let tag = line.split_once("refs/tags/")?.1.trim();
            let captures = release.exec(tag)?;
            let part = |i| group(&captures, i).parse().ok();
            Some(ReleaseTag { tag: tag.to_owned(), major: part(1)?, minor: part(2)?, patch: part(3)? })
        })
        .collect()
}

pub fn list_branches(repo: &str) -> anyhow::Result<Vec<String>> {
    let output = git(&["ls-remote", "--heads", &remote(repo)], None)?;
    Ok(output.lines().filter_map(|line| Some(line.split_once("refs/heads/")?.1.trim().to_owned())).collect())
}

fn latest_per<K: Ord>(
    tags: &[ReleaseTag],
    keep: impl Fn(&ReleaseTag) -> bool,
    line: impl Fn(&ReleaseTag) -> K,
) -> Vec<ReleaseTag> {
    let mut latest: BTreeMap<K, &ReleaseTag> = BTreeMap::new();
    for tag in tags.iter().filter(|tag| keep(tag)) {
        let current = latest.entry(line(tag)).or_insert(tag);
        if (tag.minor, tag.patch) > (current.minor, current.patch) {
            *current = tag;
        }
    }
    latest.into_values().cloned().collect()
}

/// The newest release of each major version, ascending.
pub fn latest_per_major(tags: &[ReleaseTag], keep: impl Fn(&ReleaseTag) -> bool) -> Vec<ReleaseTag> {
    latest_per(tags, keep, |t| t.major)
}

/// The newest release of each major.minor line, ascending (for docs indexed per minor).
pub fn latest_per_minor(tags: &[ReleaseTag], keep: impl Fn(&ReleaseTag) -> bool) -> Vec<ReleaseTag> {
    latest_per(tags, keep, |t| (t.major, t.minor))
}

/// The last mainline commit of `branch` before `date` ("2019-02-06", UTC) in a history clone:
/// docs repos without release tags are indexed as they stood just before the next release.
pub fn commit_before(history_dir: &Path, branch: &str, date: &str) -> anyhow::Result<String> {
    let before = format!("--before={date}T00:00:00Z");
    let sha = git_in(history_dir, &["rev-list", "-1", "--first-parent", &before, branch])?;
    if sha.is_empty() {
        bail!("No commit on {branch} before {date}");
    }
    Ok(sha)
}

/// Commit history without file contents (a few MB even for big repos), for questions like
/// "which commit added this file?". Updated on every call.
pub fn history_clone(cache_dir: &Path, repo: &str, branch: &str) -> anyhow::Result<PathBuf> {
    let dir = cache_dir.join(format!("{}@history", repo.replace('/', "__")));
    if dir.join(".git").exists() || dir.join("HEAD").exists() {
        git_in(&dir, &["fetch", "--filter=blob:none", "origin", &format!("+{branch}:{branch}")])?;
    } else {
        let target = dir.to_string_lossy();
        git(
            &["clone", "--filter=blob:none", "--bare", "--single-branch", "--branch", branch, &remote(repo), &target],
            None,
        )?;
    }
    Ok(dir)
}

fn is_sha(reference: &str) -> bool {
    reference.len() == 40 && reference.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The commit `reference` names in `git ls-remote origin <ref> <ref>^{}` output: an annotated tag's
/// peeled commit, else the tag or branch head. `None` when the remote has no such ref.
fn commit_from_ls_remote(output: &str, reference: &str) -> Option<String> {
    let commit = |wanted: String| {
        output.lines().find_map(|line| {
            let (sha, name) = line.trim().split_once(char::is_whitespace)?;
            (name.trim() == wanted).then(|| sha.to_owned())
        })
    };
    commit(format!("refs/tags/{reference}^{{}}"))
        .or_else(|| commit(format!("refs/tags/{reference}")))
        .or_else(|| commit(format!("refs/heads/{reference}")))
}

/// Limits what a checkout writes to disk. Git expects folders and refuses the files it already knows
/// (`doc/api.markdown` in a cached checkout) without `--skip-checks`; they come with their folder.
fn narrow(dir: &Path, paths: &[String]) -> anyhow::Result<()> {
    let mut args = vec!["sparse-checkout", "set", "--skip-checks"];
    args.extend(paths.iter().map(String::as_str));
    git_in(dir, &args)?;
    Ok(())
}

/// Shallow, sparse checkout of `paths` at `reference` (branch, tag or commit SHA). Only the docs
/// folders are materialized, which keeps checkouts small and avoids Windows path-length failures on
/// unrelated files. Returns the checkout directory and the commit it points at.
pub fn checkout_docs(
    cache_dir: &Path,
    repo: &str,
    reference: &str,
    paths: &[String],
) -> anyhow::Result<(PathBuf, String)> {
    let label = if is_sha(reference) { &reference[..12] } else { reference };
    let dir = cache_dir.join(format!("{}@{label}", repo.replace('/', "__")));
    let cached = dir.join(".git").exists();
    if !cached {
        git(&["init", "-q", &dir.to_string_lossy()], None)?;
        git_in(&dir, &["remote", "add", "origin", &remote(repo)])?;
    }
    // Narrow the checkout before fetching, so nothing outside `paths` is ever written to disk.
    narrow(&dir, paths)?;

    // Fetching a commit the cache already holds can resend an identical pack, and git can't replace
    // its read-only twin on Windows ("unable to write file ... Permission denied"): skip the fetch.
    let wanted = if is_sha(reference) {
        Some(reference.to_owned())
    } else {
        let refs = git_in(&dir, &["ls-remote", "origin", reference, &format!("{reference}^{{}}")])?;
        commit_from_ls_remote(&refs, reference)
    };
    let head = if cached { git_in(&dir, &["rev-parse", "--verify", "--quiet", "HEAD"]).ok() } else { None };
    if wanted.is_some() && head == wanted {
        git_in(&dir, &["checkout", "--force", "HEAD"])?;
    } else {
        git_in(&dir, &["fetch", "--depth", "1", "--filter=blob:none", "origin", reference])?;
        git_in(&dir, &["checkout", "--force", "FETCH_HEAD"])?;
    }
    let commit = git_in(&dir, &["rev-parse", "HEAD"])?;
    Ok((dir, commit))
}

#[cfg(test)]
pub fn release(version: &str) -> ReleaseTag {
    parse_release_tags(&format!("sha\trefs/tags/v{version}"), "").remove(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_out_a_single_file_again_from_the_cache() {
        let repo = tempfile::tempdir().unwrap();
        let dir = repo.path();
        git_in(dir, &["init", "-q"]).unwrap();
        for path in ["doc/api.markdown", "lib/big/file.js"] {
            std::fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
            std::fs::write(dir.join(path), "x").unwrap();
        }
        git_in(dir, &["add", "."]).unwrap();
        git_in(dir, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "docs"]).unwrap();

        for _ in 0..2 {
            narrow(dir, &["doc/api.markdown".to_owned()]).unwrap();
            assert!(dir.join("doc/api.markdown").exists());
            assert!(!dir.join("lib").exists());
        }
    }

    #[test]
    fn peels_an_annotated_tag_to_its_commit() {
        let out = "aaa\trefs/tags/v16.14.0\nbbb\trefs/tags/v16.14.0^{}\n";
        assert_eq!(commit_from_ls_remote(out, "v16.14.0").as_deref(), Some("bbb"));
    }

    #[test]
    fn takes_a_lightweight_tag_or_a_branch_head_as_is() {
        assert_eq!(commit_from_ls_remote("aaa\trefs/tags/0.14.10\n", "0.14.10").as_deref(), Some("aaa"));
        assert_eq!(commit_from_ls_remote("ccc\trefs/heads/main\n", "main").as_deref(), Some("ccc"));
    }

    #[test]
    fn ignores_refs_that_only_end_with_the_same_name() {
        let out = "aaa\trefs/heads/dependabot/main\nccc\trefs/heads/main\n";
        assert_eq!(commit_from_ls_remote(out, "main").as_deref(), Some("ccc"));
        assert_eq!(commit_from_ls_remote("aaa\trefs/heads/dependabot/main\n", "main"), None);
        assert_eq!(commit_from_ls_remote("", "v99.0.0"), None);
    }

    #[test]
    fn reads_stable_release_tags_only() {
        let out = "a\trefs/tags/v18.2.0\nb\trefs/tags/17.3.12\nc\trefs/tags/v19.0.0-rc.1\nd\trefs/tags/svelte@5.1.2\ne\trefs/tags/x18.1.0";
        let tags = |prefix| parse_release_tags(out, prefix).into_iter().map(|t| t.tag).collect::<Vec<_>>();
        assert_eq!(tags(""), ["v18.2.0", "17.3.12"]);
        assert_eq!(tags("svelte@"), ["svelte@5.1.2"]);
    }

    fn tags() -> Vec<ReleaseTag> {
        ["0.14.8", "0.14.2", "0.3.3", "15.6.1", "15.6.2", "15.7.0", "15.10.0", "16.0.0"].map(release).to_vec()
    }

    fn names(tags: &[ReleaseTag]) -> Vec<&str> {
        tags.iter().map(|t| t.tag.as_str()).collect()
    }

    #[test]
    fn keeps_the_newest_patch_of_each_minor_line_sorted_numerically() {
        assert_eq!(
            names(&latest_per_minor(&tags(), |_| true)),
            ["v0.3.3", "v0.14.8", "v15.6.2", "v15.7.0", "v15.10.0", "v16.0.0"]
        );
        assert_eq!(names(&latest_per_minor(&tags(), |t| t.major == 15 && t.minor <= 6)), ["v15.6.2"]);
    }

    #[test]
    fn keeps_the_newest_release_of_each_major() {
        assert_eq!(names(&latest_per_major(&tags(), |_| true)), ["v0.14.8", "v15.10.0", "v16.0.0"]);
    }
}
