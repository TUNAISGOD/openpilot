//! Shared by Carrot Web and native 6999 recovery. The caller holds the repo lock.
//!
//! Only what is needed is fetched, on a full clone too: the branch list comes
//! from ls-remote and a branch change fetches its one branch. device_cleanup.sh
//! keeps only the current branch, so a fetch of every branch downloaded the
//! others again (GBs, past the 180 s limit) each time the list was opened.
use super::{
    commands::{git, run, Deadline, Options},
    text, Failure, Repository,
};
use std::{collections::HashSet, time::Instant};

/// The limit Carrot Web has for a branch change: a whole tree on a depth-1 clone.
const BRANCH_CHANGE_SECONDS: u64 = 300;
/// All fetches of one pull together.
const PULL_SECONDS: u64 = 180;
/// As many commits as the web's git log can show to go back to.
const KEPT: usize = 50;

pub(super) fn is_shallow(repository: &Repository<'_>) -> Result<bool, Failure> {
    Ok(git(
        repository,
        &["rev-parse", "--is-shallow-repository"],
        Options::default(),
    )? == "true")
}

pub(super) fn is_ancestor(
    repository: &Repository<'_>,
    before: &str,
    target: &str,
) -> Result<bool, Failure> {
    let args = [
        "--no-replace-objects",
        "merge-base",
        "--is-ancestor",
        before,
        target,
    ];
    let result = run(repository, &args, Deadline::Integer(15))?;
    match result.code {
        0 => Ok(true),
        1 => Ok(false),
        _ => Err(Failure::Caught(result.stderr)),
    }
}

pub(super) fn excluded(specs: &[String], source: &str) -> bool {
    specs.iter().any(|spec| {
        spec.strip_prefix('^').is_some_and(|pattern| {
            if let Some((prefix, suffix)) = pattern.split_once('*') {
                source.starts_with(prefix) && source.ends_with(suffix)
            } else {
                pattern == source
            }
        })
    })
}

/// (branch, commit) of the remote's heads, or of `source` alone.
pub(super) fn remote_heads(
    repository: &Repository<'_>,
    remote: &str,
    source: Option<&str>,
) -> Result<Vec<(String, String)>, Failure> {
    let mut args = vec!["ls-remote", "--heads", "--", remote];
    args.extend(source);
    // Not `git`: it adds stderr (host key and credential notices) to the list.
    let listed = run(repository, &args, Deadline::Integer(45))?;
    if listed.code != 0 {
        return Err(Failure::Caught(if listed.stderr.is_empty() {
            format!("git ls-remote {remote} failed ({})", listed.code)
        } else {
            listed.stderr
        }));
    }
    Ok(text::lines(&listed.stdout)
        .iter()
        .filter_map(|line| line.split_once('\t'))
        .filter_map(|(commit, reference)| {
            let branch = reference.strip_prefix("refs/heads/")?;
            Some((branch.to_owned(), commit.to_owned()))
        })
        .collect())
}

/// Every remote's branches as its server lists them.
#[derive(Default)]
pub struct ServerRefs {
    /// "<remote>/<branch>"
    pub names: Vec<String>,
    pub answered: Vec<String>,
    /// (remote, error): a remote that cannot be asked does not hide the others.
    pub failed: Vec<(String, String)>,
}

pub(super) fn server_refs(
    repository: &Repository<'_>,
    only: Option<&str>,
) -> Result<ServerRefs, Failure> {
    let mut listed = ServerRefs::default();
    let remotes = match only {
        Some(remote) => vec![remote.to_owned()],
        None => text::lines(&git(repository, &["remote"], Options::default())?),
    };
    for remote in remotes {
        match remote_heads(repository, &remote, None) {
            Ok(heads) => {
                listed
                    .names
                    .extend(heads.iter().map(|(name, _)| format!("{remote}/{name}")));
                listed.answered.push(remote);
            }
            Err(Failure::Caught(message)) => listed.failed.push((remote, message)),
            Err(error) => return Err(error),
        }
    }
    Ok(listed)
}

/// Fetches the one branch a branch change needs and returns the ref to stage.
pub(super) fn fetch_for_checkout(
    repository: &Repository<'_>,
    remote: &str,
    branch: &str,
) -> Result<String, Failure> {
    let source = format!("refs/heads/{branch}");
    let target = format!("refs/remotes/{remote}/{branch}");
    let specs = text::lines(&git(
        repository,
        &["config", "--get-all", &format!("remote.{remote}.fetch")],
        Options {
            allowed: &[0, 1],
            ..Options::default()
        },
    )?);
    if excluded(&specs, &source) {
        return Err(Failure::Caught(format!(
            "Branch {source} is excluded by the fetch configuration."
        )));
    }
    let (_, expected) = remote_heads(repository, remote, Some(&source))?
        .into_iter()
        .find(|(name, _)| name == branch)
        .ok_or_else(|| {
            Failure::Caught(format!("Remote branch {remote}/{branch} is unavailable."))
        })?;
    let local = git(
        repository,
        &["rev-parse", "--quiet", "--verify", &source],
        Options {
            allowed: &[0, 1],
            ..Options::default()
        },
    )?;
    if !local.is_empty() {
        if local == expected {
            return Ok(source);
        }
        return Err(Failure::Caught(format!(
            "Local branch {branch} has a different commit; switch to it and pull separately."
        )));
    }
    fetch_branch(repository, remote, branch, &expected, None)?;
    // Depth-one/single-branch clones may have no mapping for the selected
    // branch. Add only that mapping so creating its local upstream works.
    let exact = format!("{source}:{target}");
    let wildcard = format!("refs/heads/*:refs/remotes/{remote}/*");
    if !specs.iter().any(|spec| {
        let spec = spec.trim_start_matches('+');
        spec == exact || spec == wildcard
    }) {
        git(
            repository,
            &[
                "config",
                "--local",
                "--add",
                &format!("remote.{remote}.fetch"),
                &format!("+{exact}"),
            ],
            Options::default(),
        )?;
    }
    Ok(target)
}

fn fetch(
    repository: &Repository<'_>,
    remote: &str,
    source: &str,
    expected: &str,
    (depth, seconds): (Option<&str>, u64),
) -> Result<(), Failure> {
    let mut args = vec![
        "fetch",
        "--no-tags",
        "--no-prune",
        "--no-prune-tags",
        "--no-recurse-submodules",
        "--refmap=",
    ];
    args.extend(depth);
    args.extend(["--", remote, source]);
    git(
        repository,
        &args,
        Options {
            deadline: Deadline::Integer(seconds),
            ..Options::default()
        },
    )?;
    let fetched = git(
        repository,
        &["rev-parse", "--verify", "FETCH_HEAD^{commit}"],
        Options::default(),
    )?;
    if fetched != expected {
        return Err(Failure::Caught(format!(
            "Remote branch {remote}/{source} changed during fetch; retry."
        )));
    }
    Ok(())
}

fn has_commit(repository: &Repository<'_>, commit: &str) -> Result<bool, Failure> {
    let object = format!("{commit}^{{commit}}");
    let args = ["cat-file", "-e", &object];
    Ok(run(repository, &args, Deadline::Integer(15))?.code == 0)
}

/// Whether the history of these revisions stops at a shallow boundary.
fn cut_off(repository: &Repository<'_>, revisions: &[&str]) -> Result<bool, Failure> {
    let path = git(
        repository,
        &["rev-parse", "--git-path", "shallow"],
        Options::default(),
    )?;
    let boundaries = match std::fs::read_to_string(repository.directory.join(path)) {
        Ok(boundaries) => boundaries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(Failure::Caught(format!("Git shallow: {error}"))),
    };
    let boundaries: HashSet<_> = boundaries.lines().collect();
    let mut args = vec!["rev-list"];
    args.extend(revisions);
    let commits = git(repository, &args, Options::default())?;
    Ok(commits.lines().any(|commit| boundaries.contains(commit)))
}

fn count(repository: &Repository<'_>, args: &[&str]) -> Result<usize, Failure> {
    git(repository, args, Options::default())?
        .parse()
        .map_err(|_| Failure::Caught("Unable to measure shallow history.".into()))
}

/// How many commits, `before` included, a fetch must keep behind it: all of a
/// complete history, else up to `KEPT` or the first merge (a depth counts
/// along every parent, so past a merge it could download old history).
fn kept_history(repository: &Repository<'_>, before: &str) -> Result<usize, Failure> {
    if !cut_off(repository, &[before])? {
        // One more, or the root commit itself becomes a boundary.
        return Ok(1 + count(repository, &["rev-list", "--count", before])?);
    }
    let limit = format!("--max-count={KEPT}");
    let args = ["rev-list", "--first-parent", "--parents", &limit, before];
    let commits = git(repository, &args, Options::default())?;
    let mut commits = commits.lines();
    let mut kept = 0;
    // A merge is listed with two parents or more.
    while commits.next().is_some_and(|commit| {
        kept += 1;
        commit.split(' ').count() <= 2
    }) {}
    Ok(kept)
}

/// Fetches `expected` with the commits that link it to `before`; on a shallow
/// clone it looks for `before` up to 64 commits away.
///
/// Always an absolute `--depth`, counted from `expected`. `--deepen` moves
/// every boundary in .git/shallow that the server knows: 50 old releases and
/// branches were downloaded one commit further, past the time limit, for an
/// update of two commits. A depth also makes the server drop a boundary whose
/// parents are already here. Counting in the history behind `before` leaves
/// that history and its boundary where they are.
pub(super) fn link_history(
    repository: &Repository<'_>,
    remote: &str,
    source: &str,
    expected: &str,
    before: &str,
) -> Result<(), Failure> {
    if has_commit(repository, expected)? && is_ancestor(repository, before, expected)? {
        return Ok(());
    }
    let started = Instant::now();
    let kept = kept_history(repository, before)?;
    // A release is two commits.
    for distance in [2, 4, 8, 16, 32, 64] {
        if has_commit(repository, expected)? {
            if is_ancestor(repository, before, expected)?
                || is_ancestor(repository, expected, before)?
                || !cut_off(repository, &[expected, &format!("^{before}")])?
            {
                break;
            }
            // `before` is further away than the commits already here: a retry
            // does not download them again.
            let args = ["rev-list", "--first-parent", "--count", expected];
            if distance < count(repository, &args)? {
                continue;
            }
        }
        let depth = format!("--depth={}", kept + distance);
        let depth = is_shallow(repository)?.then_some(depth.as_str());
        let left = PULL_SECONDS.saturating_sub(started.elapsed().as_secs());
        let limits = (depth, left.max(1));
        fetch(repository, remote, source, expected, limits)?;
    }
    Ok(())
}

pub(super) fn fetch_branch(
    repository: &Repository<'_>,
    remote: &str,
    branch: &str,
    expected: &str,
    before: Option<&str>,
) -> Result<(), Failure> {
    let source = format!("refs/heads/{branch}");
    let target = format!("refs/remotes/{remote}/{branch}");
    if let Some(before) = before {
        link_history(repository, remote, &source, expected, before)?;
        if !is_ancestor(repository, before, expected)? {
            return Err(Failure::Caught(format!(
                "Cannot fast-forward to {remote}/{branch}: local HEAD is ahead, has diverged, or is beyond the shallow history limit. Local HEAD was preserved."
            )));
        }
    } else if !has_commit(repository, expected)? {
        // Adds this branch's boundary and moves no other.
        let depth = is_shallow(repository)?.then_some("--depth=1");
        let limits = (depth, BRANCH_CHANGE_SECONDS);
        fetch(repository, remote, &source, expected, limits)?;
    }
    // Publish the advertised tip only after the fetch and any ancestry check.
    let publish = ["update-ref", target.as_str(), expected];
    if let Err(Failure::Caught(_)) = git(repository, &publish, Options::default()) {
        // A stale ref of a deleted branch can be in the way (a -> a/b). This
        // downloads nothing.
        git(
            repository,
            &["remote", "prune", "--", remote],
            Options {
                deadline: Deadline::Integer(45),
                ..Options::default()
            },
        )?;
        git(repository, &publish, Options::default())?;
    }
    Ok(())
}
