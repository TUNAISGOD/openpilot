#[path = "../../../carrot-server/src/repo_update/packs.rs"]
mod packs;
pub(super) mod startup;
use super::{git_config, process};
use crate::{config::Config, Error};
use num_traits::ToPrimitive;
use openpilot_process_supervision::CapturedCommand;
use std::{
    ffi::OsString,
    fs::{self, File, Metadata, OpenOptions, TryLockError},
    os::{
        fd::AsFd,
        unix::{
            fs::{MetadataExt, OpenOptionsExt},
            process::ExitStatusExt,
        },
    },
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(super) enum Failure {
    Busy(String),
    Runtime(Error),
}
impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Runtime(error)
    }
}
impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        Self::Runtime(error.into())
    }
}

fn identity(metadata: &Metadata) -> (u64, u64, i64, i64, u64) {
    (
        metadata.dev(),
        metadata.ino(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.size(),
    )
}
fn git_running() -> bool {
    let Ok(entries) = fs::read_dir("/proc") else {
        return true;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return true;
        };
        if !entry
            .file_name()
            .as_encoded_bytes()
            .iter()
            .all(u8::is_ascii_digit)
        {
            continue;
        }
        let bytes = match fs::read(entry.path().join("comm")) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return true,
        };
        let Ok(name) = String::from_utf8(bytes) else {
            return true;
        };
        let name = name.trim_matches(git_config::text::whitespace);
        if name == "git" || name.starts_with("git-") {
            return true;
        }
    }
    false
}
fn git_path(config: &Config, lock: &File, name: &str) -> Result<PathBuf, Failure> {
    let request = process::request(
        config,
        &[
            "git",
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            name,
        ],
        &config.repository,
    );
    let output = process::capture(&request, 10, Some(lock.as_fd()))?;
    if output.code != 0 {
        let error = output.stderr.trim_matches(git_config::text::whitespace);
        return Err(Error::Source(if error.is_empty() {
            format!("Unable to locate Git's {name}")
        } else {
            error.into()
        })
        .into());
    }
    Ok(config
        .repository
        .join(output.stdout.trim_matches(git_config::text::whitespace)))
}
fn now() -> f64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(time) => time.as_secs_f64(),
        Err(time) => -time.duration().as_secs_f64(),
    }
}
fn recover(config: &Config, lock: &File, name: &str) -> Result<bool, Failure> {
    let path = git_path(config, lock, name)?;
    let inspect = || match fs::symlink_metadata(&path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Failure::Runtime(error.into())),
    };
    let Some(before) = inspect()? else {
        return Ok(false);
    };
    if !before.file_type().is_file() {
        return Err(Failure::Busy(format!(
            "Git {name} is not a regular file; manual inspection required."
        )));
    }
    let mtime = before.mtime().to_f64().unwrap_or(f64::INFINITY)
        + before.mtime_nsec().to_f64().unwrap_or(0.) / 1_000_000_000.;
    if now() - mtime < 60. || git_running() {
        return Err(Failure::Busy(format!(
            "Git {name} is in use; waiting before retrying."
        )));
    }
    std::thread::sleep(Duration::from_millis(100));
    let Some(after) = inspect()? else {
        return Ok(false);
    };
    if identity(&before) != identity(&after) || git_running() {
        return Err(Failure::Busy(format!(
            "Git {name} changed or Git is running; retry later."
        )));
    }
    fs::remove_file(path)?;
    Ok(true)
}
fn acquire(config: &Config) -> Result<File, Failure> {
    let path = std::env::var_os("CARROT_REPO_LOCK_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/tmp/carrot_repo_update.lock".into());
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock | TryLockError::Error(_)) => {
            return Err(Failure::Busy(
                "Build or another Git operation is running; retry when it finishes.".into(),
            ));
        }
    }
    for name in ["index.lock", "shallow.lock"] {
        if recover(config, &lock, name)? {
            println!("[repo_update] removed abandoned {name} after checking Git processes");
        }
    }
    // Only disk space: a failure here must not stop the Git operation.
    if let Ok(path) = git_path(config, &lock, "objects/pack") {
        packs::remove_abandoned(&path, now(), std::thread::sleep, || !git_running());
    }
    Ok(lock)
}
pub(super) fn branch_refs(config: &Config) -> Result<(String, String), Failure> {
    let lock = acquire(config)?;
    let repository = git_config::Repository {
        directory: &config.repository,
        launcher: &config.launcher,
        lock: Some(lock.as_fd()),
    };
    // The servers' branch names (ls-remote) instead of a fetch of every branch,
    // which downloaded GBs and timed out.
    let server = git_config::server_refs(&repository)?;
    if server.answered.is_empty() && !server.failed.is_empty() {
        let errors: Vec<_> = server.failed.into_iter().map(|(_, error)| error).collect();
        return Err(Error::Source(errors.join("\n")).into());
    }
    let current = checked_git(config, &["branch", "--show-current"], &lock)?;
    let mut refs = checked_git(
        config,
        &[
            "for-each-ref",
            "--format=%(refname:short)\t%(refname)\t%(upstream:short)",
            "refs/heads/",
        ],
        &lock,
    )?;
    for name in &server.names {
        use std::fmt::Write;
        let _ = write!(refs, "\n{name}\trefs/remotes/{name}");
    }
    Ok((current, refs))
}
fn status(status: std::process::ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| -status.signal().unwrap_or(1))
}
fn inherited(config: &Config, argv: &[OsString], lock: &File) -> Result<i32, Error> {
    let request = CapturedCommand {
        launcher: config.launcher.clone(),
        cwd: config.repository.clone(),
        argv: argv.into(),
    };
    Ok(status(
        request
            .spawn_inherited_with_lock(lock.as_fd())?
            .process
            .wait()?,
    ))
}
fn native_capture(
    config: &Config,
    argv: &[&str],
    timeout: u64,
    lock: &File,
) -> Result<process::Completed, Error> {
    process::capture(
        &process::request(config, argv, &config.repository),
        timeout,
        Some(lock.as_fd()),
    )
}
fn checked_git(config: &Config, args: &[&str], lock: &File) -> Result<String, Error> {
    let mut argv = vec!["git"];
    argv.extend_from_slice(args);
    let output = native_capture(config, &argv, 180, lock)?;
    if output.code != 0 {
        return Err(Error::Source(output.combined()));
    }
    Ok(output.stdout.trim().into())
}
fn stage(
    config: &Config,
    target: &str,
    branch: Option<&str>,
    ff_only: bool,
    lock: &File,
) -> Result<i32, Error> {
    let helper = config.repository.join("rust/bin/openpilot-runtime-install");
    let mut argv = vec![
        helper.to_string_lossy().into_owned(),
        "--stage-update".into(),
        "--root".into(),
        config.repository.to_string_lossy().into_owned(),
        "--target".into(),
        target.into(),
    ];
    if let Some(branch) = branch {
        argv.extend(["--branch".into(), branch.into()]);
    } else if !ff_only {
        argv.push("--detach".into());
    }
    if ff_only {
        argv.push("--ff-only".into());
    }
    let borrowed: Vec<_> = argv.iter().map(String::as_str).collect();
    let output = native_capture(config, &borrowed, 900, lock)?;
    print!("{}", output.combined());
    if output.code == 0 {
        println!("Verified source/package update staged; reboot to activate.");
    }
    Ok(output.code)
}
fn pull(config: &Config, lock: &File) -> Result<i32, Error> {
    let repository = git_config::Repository {
        directory: &config.repository,
        launcher: &config.launcher,
        lock: Some(lock.as_fd()),
    };
    let (code, output, target) = git_config::prepare_git_pull(&repository)?;
    println!("{output}");
    if code != 0 {
        return Ok(code);
    }
    stage(config, &target, None, true, lock)
}
fn native_action(
    config: &Config,
    action: &str,
    value: Option<&str>,
    lock: &File,
) -> Result<i32, Error> {
    let repository = git_config::Repository {
        directory: &config.repository,
        launcher: &config.launcher,
        lock: Some(lock.as_fd()),
    };
    if action == "__fetch-native" {
        let (code, output) = git_config::repair_git_config(&repository, None, true)?;
        println!("{output}");
        return Ok(code);
    }
    if action == "__stage-repair" {
        let branch = checked_git(config, &["branch", "--show-current"], lock)?;
        return stage(
            config,
            "HEAD",
            (!branch.is_empty()).then_some(branch.as_str()),
            false,
            lock,
        );
    }
    let value = value.ok_or_else(|| Error::Source("missing native update target".into()))?;
    if action == "__stage-commit" {
        let target = checked_git(
            config,
            &[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{value}^{{commit}}"),
            ],
            lock,
        )?;
        return stage(config, &target, None, false, lock);
    }
    if action == "__stage-checkout" {
        let local = format!("refs/heads/{value}");
        let result = native_capture(
            config,
            &["git", "show-ref", "--verify", "--quiet", &local],
            15,
            lock,
        )?;
        if result.code == 0 {
            return stage(config, &local, Some(value), false, lock);
        }
    }
    let remotes = checked_git(config, &["remote"], lock)?;
    let selected = remotes
        .lines()
        .filter_map(|remote| {
            value
                .strip_prefix(remote)?
                .strip_prefix('/')
                .map(|branch| (remote, branch))
        })
        .max_by_key(|(remote, _)| remote.len());
    let default_remote;
    let (remote, branch) = match selected {
        Some(selection) => selection,
        None => {
            let current = checked_git(config, &["branch", "--show-current"], lock)?;
            let key = format!("branch.{current}.remote");
            let configured = native_capture(config, &["git", "config", "--get", &key], 15, lock)?;
            default_remote = if configured.code == 0 {
                configured.stdout.trim().to_owned()
            } else {
                "origin".into()
            };
            if !remotes.lines().any(|name| name == default_remote) {
                return Err(Error::Source(
                    "Select a configured remote for this Git action.".into(),
                ));
            }
            (default_remote.as_str(), value)
        }
    };
    checked_git(config, &["check-ref-format", "--branch", branch], lock)?;
    let target = git_config::fetch_for_checkout(&repository, remote, branch)?;
    stage(config, &target, Some(branch), false, lock)
}
pub(super) fn internal_command(arguments: &[OsString]) -> Result<Option<i32>, Error> {
    if arguments.first().is_none_or(|arg| arg != "__repo-update") {
        return Ok(None);
    }
    let [_, flag, root, command @ ..] = arguments else {
        return Err(Error::Source(
            "usage: __repo-update --repo REPO [COMMAND ...]".into(),
        ));
    };
    if flag != "--repo" {
        return Err(Error::Source("__repo-update requires --repo".into()));
    }
    let mut config = Config::original()?;
    config.repository = Path::new(root).into();
    let lock = match acquire(&config) {
        Ok(lock) => lock,
        Err(Failure::Busy(message)) => {
            println!("{message}");
            return Ok(Some(75));
        }
        Err(Failure::Runtime(error)) => return Err(error),
    };
    Ok(Some(match command {
        [] => 0,
        [action] if action == "__git-pull" => pull(&config, &lock)?,
        [action] if matches!(action.to_str(), Some("__fetch-native" | "__stage-repair")) => {
            native_action(&config, action.to_str().unwrap(), None, &lock)?
        }
        [action, value]
            if matches!(
                action.to_str(),
                Some("__stage-checkout" | "__stage-commit" | "__stage-reset-repo")
            ) =>
        {
            native_action(
                &config,
                action.to_str().unwrap(),
                Some(
                    value
                        .to_str()
                        .ok_or_else(|| Error::Source("non UTF8 update target".into()))?,
                ),
                &lock,
            )?
        }
        argv => inherited(&config, argv, &lock)?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::fs::PermissionsExt, process::Command};

    fn git(directory: &Path, args: &[&str]) -> Result<String, String> {
        // The actions inherit this environment: never run them on another repository.
        assert!(std::env::var_os("GIT_DIR").is_none(), "unset GIT_DIR");
        let output = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .current_dir(directory)
            .output()
            .unwrap();
        if output.status.success() {
            Ok(String::from_utf8(output.stdout).unwrap().trim().into())
        } else {
            Err(String::from_utf8(output.stderr).unwrap())
        }
    }
    fn commit(seed: &Path, message: &str) {
        git(seed, &["commit", "-q", "--allow-empty", "-m", message]).unwrap();
    }

    /// The 6999 page on a full and a shallow clone with the current branch
    /// alone, and AGNOS 20.8's post-checkout hook without git-lfs.
    #[test]
    fn the_branch_list_and_a_branch_change_download_only_the_chosen_branch() {
        for shallow in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let (seed, device) = (root.path().join("seed"), root.path().join("device"));
            fs::create_dir(&seed).unwrap();
            git(&seed, &["init", "-q", "-b", "TUNA-RUST"]).unwrap();
            commit(&seed, "base");
            for branch in ["feature", "heavy"] {
                git(&seed, &["switch", "-q", "-c", branch, "TUNA-RUST"]).unwrap();
                commit(&seed, branch);
            }
            let url = format!("file://{}", seed.display());
            let mut clone = vec!["clone", "-q", "--single-branch", "--branch", "TUNA-RUST"];
            clone.extend(shallow.then_some("--depth=1"));
            clone.extend([url.as_str(), "device"]);
            git(root.path(), &clone).unwrap();
            let config = |args: &[&str]| git(&device, &[&["config"][..], args].concat()).unwrap();
            config(&[
                "--replace-all",
                "remote.origin.fetch",
                "+refs/heads/*:refs/remotes/origin/*",
            ]);
            let script =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/device_stage_update.sh");
            let script = fs::read_to_string(script).unwrap().replace("\r\n", "\n");
            for (path, text) in [
                ("rust/bin/openpilot-runtime-install", script.as_str()),
                (".git/hooks/post-checkout", "#!/bin/sh\nexit 2\n"),
            ] {
                let path = device.join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, text).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            let executable = std::env::current_exe().unwrap();
            let config = Config {
                repository: device.clone(),
                web: root.path().into(),
                launcher: executable
                    .parent()
                    .unwrap()
                    .with_file_name("openpilot-process-child"),
                data: root.path().into(),
                params: root.path().into(),
                tmux_log: root.path().join("tmux.log"),
            };
            let missing = |branch: &str| {
                let tip = git(&seed, &["rev-parse", branch]).unwrap();
                git(&device, &["cat-file", "-e", &tip]).is_err()
            };

            git(
                &device,
                &["remote", "add", "fork", "file:///nonexistent.git"],
            )
            .unwrap();
            let Ok((current, refs)) = branch_refs(&config) else {
                panic!("the branch list failed");
            };
            assert_eq!(current, "TUNA-RUST");
            assert!(
                refs.contains("\norigin/heavy\trefs/remotes/origin/heavy"),
                "{refs}"
            );
            assert!(missing("feature") && missing("heavy"));

            let lock = File::create(root.path().join("lock")).unwrap();
            let change = |action: &str, value: Option<&str>| {
                native_action(&config, action, value, &lock).unwrap()
            };
            assert_eq!(change("__fetch-native", None), 0);
            assert!(missing("feature") && missing("heavy"));
            assert_eq!(change("__stage-checkout", Some("origin/feature")), 0);
            assert_eq!(
                git(&device, &["rev-parse", "HEAD"]),
                git(&seed, &["rev-parse", "feature"])
            );
            assert!(missing("heavy"));

            // A release of two commits moves no shallow boundary.
            let boundaries = || fs::read_to_string(device.join(".git/shallow")).ok();
            let before = boundaries();
            let listed = before.as_deref().map_or(0, |text| text.lines().count());
            assert_eq!(listed, if shallow { 2 } else { 0 });
            git(&seed, &["switch", "-q", "feature"]).unwrap();
            commit(&seed, "source");
            commit(&seed, "install");
            assert_eq!(pull(&config, &lock).unwrap(), 0);
            assert_eq!(
                git(&device, &["rev-parse", "HEAD"]),
                git(&seed, &["rev-parse", "feature"])
            );
            assert_eq!(boundaries(), before);
            assert!(missing("heavy"));

            // No server at all is an error, not an empty list.
            git(
                &device,
                &["remote", "set-url", "origin", "file:///nonexistent.git"],
            )
            .unwrap();
            assert!(matches!(
                branch_refs(&config),
                Err(Failure::Runtime(Error::Source(message))) if message.contains("nonexistent.git")
            ));
        }
    }
}
