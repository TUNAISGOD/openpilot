//! Git sync of Carrot Web: refreshes only the remote branches in use here.
use super::{
    commands::{git, Deadline, Options},
    shallow, text, Failure, Repository,
};

pub(super) fn tracked(repository: &Repository<'_>, remote: &str) -> Result<String, Failure> {
    let optional = || Options {
        allowed: &[0, 1],
        ..Options::default()
    };
    let heads = shallow::remote_heads(repository, remote, None)?;
    let locals = git(
        repository,
        &[
            "for-each-ref",
            "--format=%(refname:strip=2)%09%(objectname)",
            "refs/heads",
        ],
        Options::default(),
    )?;
    let mut messages = Vec::new();
    for line in text::lines(&locals) {
        let Some((local, commit)) = line.split_once('\t') else {
            continue;
        };
        let get = |field: &str| {
            let key = format!("branch.{local}.{field}");
            git(repository, &["config", "--get", &key], optional())
        };
        if get("remote")? != remote {
            continue;
        }
        let source = get("merge")?;
        let Some((branch, expected)) = heads
            .iter()
            .find(|(name, _)| source.strip_prefix("refs/heads/") == Some(name.as_str()))
        else {
            continue;
        };
        shallow::fetch_branch(repository, remote, branch, expected, None)?;
        // A depth-1 tip alone looks unrelated to the local branch. The sync is
        // done either way; a pull links them or says why it cannot.
        match shallow::link_history(repository, remote, &source, expected, commit) {
            Ok(()) | Err(Failure::Caught(_)) => {}
            Err(error) => return Err(error),
        }
        messages.push(format!("{remote}/{branch} -> {expected}"));
    }
    // Drops the refs of deleted branches without a download.
    let pruned = git(
        repository,
        &["remote", "prune", "--", remote],
        Options {
            deadline: Deadline::Integer(45),
            ..Options::default()
        },
    )?;
    messages.extend((!pruned.is_empty()).then_some(pruned));
    Ok(messages.join("\n"))
}
