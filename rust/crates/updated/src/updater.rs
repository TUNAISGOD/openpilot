use crate::{
    agnos::Agnos,
    params::Params,
    paths::Paths,
    process::{args, Commands},
    report, Error,
};
use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use openpilot_hardware_info::HardwareInfo;
use openpilot_logging::producer::Logger;
use openpilot_timed::clock::Clock;
use std::path::Path;

pub struct Context<'a> {
    pub paths: &'a Paths,
    pub commands: &'a mut dyn Commands,
    pub hardware: &'a dyn HardwareInfo,
    pub agnos: &'a mut dyn Agnos,
    pub clock: &'a dyn Clock,
    pub logger: &'a mut Logger,
    pub is_agnos: bool,
}
impl Context<'_> {
    pub fn now(&self) -> Result<DateTime<Utc>, Error> {
        let nanos = self.clock.wall_nanos()?;
        DateTime::from_timestamp(
            i64::try_from(nanos / 1_000_000_000)
                .map_err(|_| Error::Contract("wall clock range"))?,
            ((nanos % 1_000_000_000) / 1000 * 1000) as u32,
        )
        .ok_or(Error::Contract("wall clock range"))
    }
}
pub struct Updater<'a> {
    pub params: Params,
    pub context: Context<'a>,
    pub branches: IndexMap<String, Option<String>>,
    pub has_internet: bool,
    default_none: bool,
}
impl<'a> Updater<'a> {
    pub fn new(params: Params, context: Context<'a>) -> Self {
        Self {
            params,
            context,
            branches: IndexMap::new(),
            has_internet: false,
            default_none: false,
        }
    }
    pub fn target_branch(&mut self) -> Result<String, Error> {
        let branch = match self
            .params
            .text("UpdaterTargetBranch", self.context.logger)?
        {
            Some(branch) => branch,
            None => self.get_branch(&self.context.paths.base.clone())?,
        };
        Ok(
            if self.context.hardware.get_device_type()? == "tizi" && branch == "release3" {
                "release-tizi".into()
            } else {
                branch
            },
        )
    }
    fn branch_hash(&mut self, branch: &str) -> Option<String> {
        self.branches
            .entry(branch.into())
            .or_insert_with(|| {
                if self.default_none {
                    None
                } else {
                    Some(String::new())
                }
            })
            .clone()
    }
    pub fn get_branch(&mut self, path: &Path) -> Result<String, Error> {
        Ok(self
            .context
            .commands
            .run(
                &args(&["git", "rev-parse", "--abbrev-ref", "HEAD"]),
                Some(path),
            )?
            .trim_end()
            .into())
    }
    pub fn get_commit_hash(&mut self, path: &Path) -> Result<String, Error> {
        Ok(self
            .context
            .commands
            .run(&args(&["git", "rev-parse", "HEAD"]), Some(path))?
            .trim_end()
            .into())
    }
    pub fn update_ready(&mut self) -> Result<bool, Error> {
        let finalized = self.context.paths.finalized();
        if !crate::common::get_consistent_flag(&finalized) {
            return Ok(false);
        }
        if finalized.join(".runtime-update-ready.json").try_exists()? {
            return Ok(true);
        }
        let base = self.context.paths.base.clone();
        let current_hash = self.get_commit_hash(&base)?;
        let target = self.target_branch()?;
        let hash_mismatch = Some(current_hash) != self.branch_hash(&target);
        let current_branch = self.get_branch(&base)?;
        let target = self.target_branch()?;
        let branch_mismatch = current_branch != target;
        let staged_branch = self.get_branch(&finalized)?;
        let target = self.target_branch()?;
        Ok((hash_mismatch || branch_mismatch) && staged_branch == target)
    }
    pub fn update_available(&mut self) -> Result<bool, Error> {
        let merged = self.context.paths.merged();
        if !merged.is_dir() || self.branches.is_empty() {
            return Ok(false);
        }
        let current_hash = self.get_commit_hash(&merged)?;
        let target = self.target_branch()?;
        let hash_mismatch = Some(current_hash) != self.branch_hash(&target);
        let current_branch = self.get_branch(&merged)?;
        let target = self.target_branch()?;
        Ok(hash_mismatch || current_branch != target)
    }
    pub fn setup_git_options(&mut self, path: &Path) -> Result<(), Error> {
        for (key, value) in [
            ("core.trustctime", "false"),
            ("core.checkStat", "minimal"),
            ("protocol.version", "2"),
            ("gc.auto", "0"),
            ("gc.autoDetach", "false"),
        ] {
            self.context
                .commands
                .run(&args(&["git", "config", key, value]), Some(path))?;
        }
        Ok(())
    }
    pub fn check_for_update(&mut self) -> Result<(), Error> {
        report::info(self.context.logger, "checking for updates")?;
        let merged = self.context.paths.merged();
        match self.context.commands.run(
            &args(&["git", "ls-remote", "origin", "HEAD"]),
            Some(&merged),
        ) {
            Ok(_) => self.has_internet = true,
            Err(Error::Command { .. }) => self.has_internet = false,
            Err(error) => return Err(error),
        }
        self.setup_git_options(&merged)?;
        let output = self
            .context
            .commands
            .run(&args(&["git", "ls-remote", "--heads"]), Some(&merged))?;
        self.branches.clear();
        self.default_none = true;
        for line in output.split('\n') {
            if let Some((hash, branch)) = remote_head(line) {
                self.branches.insert(branch.into(), Some(hash.into()));
            }
        }
        let current_branch = self.get_branch(&merged)?;
        let current_hash = self.get_commit_hash(&merged)?;
        let target = self.target_branch()?;
        let hash = self.branch_hash(&target);
        if current_branch != target || Some(&current_hash) != hash.as_ref() {
            report::info(
                self.context.logger,
                &format!(
                    "update available, {current_branch} ({}) -> {target} ({})",
                    short(&current_hash),
                    short(hash.as_deref().unwrap_or("None"))
                ),
            )?;
        } else {
            report::info(
                self.context.logger,
                &format!("up to date on {current_branch} ({})", short(&current_hash)),
            )?;
        }
        Ok(())
    }
    pub fn fetch_update(&mut self) -> Result<(), Error> {
        report::info(
            self.context.logger,
            "attempting git fetch inside staging overlay",
        )?;
        self.params.put("UpdaterState", b"downloading...")?;
        if !self
            .context
            .paths
            .finalized()
            .join(".runtime-update-ready.json")
            .try_exists()?
        {
            crate::common::set_consistent_flag(
                self.context.paths,
                &self.context.paths.finalized(),
                false,
            )?;
            self.params.put_bool("UpdateAvailable", false)?;
        }
        let merged = self.context.paths.merged();
        self.setup_git_options(&merged)?;
        self.context.commands.run(
            &args(&[
                "git",
                "config",
                "--replace-all",
                "remote.origin.fetch",
                "+refs/heads/*:refs/remotes/origin/*",
            ]),
            Some(&merged),
        )?;
        let branch = self.target_branch()?;
        let output = self
            .context
            .commands
            .run(&fetch_command(&branch), Some(&merged))?;
        report::info(self.context.logger, &format!("git fetch success: {output}"))?;
        report::info(self.context.logger, "git reset in progress")?;
        let commands = [
            checkout_command(&branch),
            args(&[
                "git",
                "branch",
                "--set-upstream-to",
                &format!("origin/{branch}"),
            ]),
            args(&["git", "reset", "--hard"]),
            args(&["git", "clean", "-xdff"]),
            args(&["git", "submodule", "sync"]),
            args(&["git", "submodule", "update", "--init", "--recursive"]),
            args(&[
                "git",
                "submodule",
                "foreach",
                "--recursive",
                "git",
                "reset",
                "--hard",
            ]),
        ];
        let mut outputs = Vec::new();
        for command in commands {
            outputs.push(self.context.commands.run(&command, Some(&merged))?);
        }
        report::info(
            self.context.logger,
            &format!("git reset success: {}", outputs.join("\n")),
        )?;
        if self.context.is_agnos {
            self.handle_agnos_update()?;
        }
        self.params.put("UpdaterState", b"finalizing update...")?;
        self.finalize_update()?;
        report::info(self.context.logger, "finalize success!")?;
        Ok(())
    }
}
/// The one branch that is staged, without tags: Git adds every tag whose commit
/// is here. No --depth, unlike a branch change: the comma 4 installer goes back
/// to the installed source only when that is an ancestor of the new one.
fn fetch_command(branch: &str) -> Vec<String> {
    args(&["git", "fetch", "--no-tags", "origin", branch])
}
/// AGNOS 20.8 has no git-lfs: the hook it left would fail this step.
fn checkout_command(branch: &str) -> Vec<String> {
    args(&[
        "git",
        "-c",
        "core.hooksPath=/dev/null",
        "checkout",
        "--force",
        "--no-recurse-submodules",
        "-B",
        branch,
        "FETCH_HEAD",
    ])
}
fn short(value: &str) -> String {
    value.chars().take(7).collect()
}
pub fn remote_head(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_matches(|c: char| c.is_whitespace() || matches!(c, '\x1c'..='\x1f'));
    let (hash, rest) =
        line.split_once(|c: char| c.is_whitespace() || matches!(c, '\x1c'..='\x1f'))?;
    if !(5..=40).contains(&hash.len())
        || !hash
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return None;
    }
    let branch = rest
        .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '\x1c'..='\x1f'))
        .strip_prefix("refs/heads/")?;
    if matches!(branch, "release2" | "release2-staging") {
        return None;
    }
    Some((hash, branch))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn run(directory: &Path, argv: &[String]) -> std::process::Output {
        Command::new(&argv[0])
            .args(&argv[1..])
            .current_dir(directory)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap()
    }
    fn git(directory: &Path, values: &[&str]) -> String {
        let identity = [
            "git",
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
        ];
        let output = run(directory, &args(&[&identity[..], values].concat()));
        assert!(output.status.success(), "git {values:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().into()
    }

    /// AGNOS 20.8: the hook git-lfs left in the clone fails without git-lfs.
    #[test]
    fn a_failing_post_checkout_hook_does_not_fail_the_staged_checkout() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let (seed, merged) = (root.path().join("seed"), root.path().join("merged"));
        std::fs::create_dir(&seed).unwrap();
        git(&seed, &["init", "-q", "-b", "TUNA-RUST"]);
        git(&seed, &["commit", "-q", "--allow-empty", "-m", "one"]);
        git(root.path(), &["clone", "-q", "seed", "merged"]);
        git(&seed, &["commit", "-q", "--allow-empty", "-m", "two"]);
        git(&seed, &["tag", "prebuilt-two"]);
        git(&seed, &["switch", "-q", "-c", "other"]);
        git(&seed, &["commit", "-q", "--allow-empty", "-m", "three"]);
        let hook = merged.join(".git/hooks/post-checkout");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(
            &hook,
            "#!/bin/sh\ncommand -v no-such-git-lfs >/dev/null 2>&1 || exit 2\n",
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

        let fetched = run(&merged, &fetch_command("TUNA-RUST"));
        assert!(fetched.status.success(), "{fetched:?}");
        assert_eq!(git(&merged, &["tag"]), "", "tags are not fetched");
        let refs = git(
            &merged,
            &["for-each-ref", "--format=%(refname)", "refs/remotes"],
        );
        assert!(!refs.contains("other"), "{refs}");

        let checkout = checkout_command("TUNA-RUST");
        let hooked: Vec<_> = [&checkout[..1], &checkout[3..]].concat();
        assert!(!run(&merged, &hooked).status.success());
        let staged = run(&merged, &checkout);
        assert!(staged.status.success(), "{staged:?}");
        assert_eq!(
            git(&merged, &["rev-parse", "HEAD"]),
            git(&seed, &["rev-parse", "TUNA-RUST"])
        );
    }
}
