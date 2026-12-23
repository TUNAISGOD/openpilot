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

/// The limit Carrot Web has for a branch change: a whole tree on a depth-1 clone.
const BRANCH_CHANGE_SECONDS: u64 = 300;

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

/// On a shallow clone, deepens until `before` is linked to `expected`, at most
/// 64 commits.
pub(super) fn link_history(
    repository: &Repository<'_>,
    remote: &str,
    source: &str,
    expected: &str,
    before: &str,
) -> Result<(), Failure> {
    for increment in [1, 3, 12, 48] {
        if is_ancestor(repository, before, expected)? {
            break;
        }
        if is_ancestor(repository, expected, before)? || !is_shallow(repository)? {
            break;
        }
        // Count the first-parent history already present so a retry cannot
        // keep downloading history after reaching the same limit.
        let depth = git(
            repository,
            &[
                "rev-list",
                "--first-parent",
                "--count",
                "--max-count=65",
                expected,
            ],
            Options::default(),
        )?
        .parse::<u32>()
        .map_err(|_| Failure::Caught("Unable to measure shallow history.".into()))?;
        let deepen = increment.min(65u32.saturating_sub(depth));
        if deepen == 0 {
            break;
        }
        let depth = format!("--deepen={deepen}");
        fetch(repository, remote, source, expected, (Some(&depth), 45))?;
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
    let object = format!("{expected}^{{commit}}");
    if run(
        repository,
        &["cat-file", "-e", &object],
        Deadline::Integer(15),
    )?
    .code
        != 0
    {
        let depth = is_shallow(repository)?.then_some("--depth=1");
        let seconds = match (before, depth) {
            (None, _) => BRANCH_CHANGE_SECONDS,
            (Some(_), Some(_)) => 45,
            (Some(_), None) => 180,
        };
        fetch(repository, remote, &source, expected, (depth, seconds))?;
    }
    if let Some(before) = before {
        link_history(repository, remote, &source, expected, before)?;
        if !is_ancestor(repository, before, expected)? {
            return Err(Failure::Caught(format!(
                "Cannot fast-forward to {remote}/{branch}: local HEAD is ahead, has diverged, or is beyond the shallow history limit. Local HEAD was preserved."
            )));
        }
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
