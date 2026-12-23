//! The Git tools on real repositories: what a branch list and a branch change
//! download, and AGNOS 20.8's post-checkout hook without git-lfs.
use super::{
    config::{Config, Paths},
    context::Reply,
    service::Service,
};
use crate::Value;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const OTHERS: [&str; 3] = ["feature", "heavy", "group/one"];

fn command(directory: &Path, args: &[&str]) -> Output {
    // The tools inherit this environment: never run them on another repository.
    assert!(std::env::var_os("GIT_DIR").is_none(), "unset GIT_DIR");
    Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .current_dir(directory)
        .output()
        .unwrap()
}
fn git(directory: &Path, args: &[&str]) -> String {
    let output = command(directory, args);
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().into()
}
fn has(directory: &Path, commit: &str) -> bool {
    command(directory, &["cat-file", "-e", commit])
        .status
        .success()
}
fn commit(directory: &Path, name: &str) -> String {
    fs::write(directory.join(name.replace('/', "-")), name).unwrap();
    git(directory, &["add", "-A"]);
    git(directory, &["commit", "-q", "-m", name]);
    git(directory, &["rev-parse", "HEAD"])
}

struct Fixture {
    root: tempfile::TempDir,
    seed: PathBuf,
    device: PathBuf,
}

/// origin has TUNA-RUST and OTHERS, two commits and a tag each. The device has
/// the current branch alone, as after device_cleanup.sh, and the LFS hook.
fn fixture(shallow: bool) -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let (seed, device) = (root.path().join("seed"), root.path().join("device"));
    fs::create_dir(&seed).unwrap();
    git(&seed, &["init", "-q", "-b", "TUNA-RUST"]);
    fs::write(seed.join(".gitignore"), "/rust/bin/\n").unwrap();
    commit(&seed, "base");
    commit(&seed, "release");
    for branch in OTHERS {
        git(&seed, &["switch", "-q", "-c", branch, "TUNA-RUST"]);
        commit(&seed, &format!("{branch}-1"));
        commit(&seed, &format!("{branch}-2"));
        git(&seed, &["tag", &format!("prebuilt-{branch}")]);
    }
    git(&seed, &["switch", "-q", "TUNA-RUST"]);
    let url = format!("file://{}", seed.display());
    let mut clone = vec!["clone", "-q", "--single-branch", "--no-tags"];
    if shallow {
        clone.push("--depth=1");
    }
    clone.extend(["--branch", "TUNA-RUST", &url, "device"]);
    git(root.path(), &clone);
    // --no-tags leaves tagOpt, which would hide a fetch that takes them.
    git(&device, &["config", "--unset", "remote.origin.tagOpt"]);
    if !shallow {
        let every = "+refs/heads/*:refs/remotes/origin/*";
        let key = "remote.origin.fetch";
        git(&device, &["config", "--replace-all", key, every]);
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/device_stage_update.sh");
    let script = fs::read_to_string(script).unwrap().replace("\r\n", "\n");
    executable(&device.join("rust/bin/openpilot-runtime-install"), &script);
    executable(
        &device.join(".git/hooks/post-checkout"),
        "#!/bin/sh\ncommand -v no-such-git-lfs >/dev/null 2>&1 || { echo 'git-lfs was not found' >&2; exit 2; }\n",
    );
    Fixture { root, seed, device }
}
fn executable(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

impl Fixture {
    async fn tool(&self, body: serde_json::Value) -> Reply {
        let path = |name: &str| self.root.path().join(name);
        let launcher = std::env::current_exe().unwrap();
        let launcher = launcher.parent().unwrap().parent().unwrap();
        let service = Service::new(Config {
            paths: Paths {
                repository: self.device.clone(),
                lock: path("lock"),
                launcher: launcher.join("openpilot-process-child"),
                videos: path("videos"),
                logs: path("logs"),
                calibration: [path("c1"), path("c2")],
                tmux_log: path("tmux.log"),
                backup: path("backup"),
                history: path("jobs.json"),
            },
            params: None,
            git_status: None,
            auto_update: None,
        });
        service
            .sync(Value::parse(&body.to_string()).unwrap())
            .await
            .unwrap()
    }
    fn tip(&self, branch: &str) -> String {
        git(&self.seed, &["rev-parse", &format!("refs/heads/{branch}")])
    }
    fn advance(&self, branch: &str, name: &str) -> String {
        git(&self.seed, &["switch", "-q", branch]);
        commit(&self.seed, name)
    }
    /// No commit of these branches is here, and no tag.
    fn not_downloaded(&self, branches: &[&str]) {
        for branch in branches {
            assert!(!has(&self.device, &self.tip(branch)), "{branch}");
        }
        assert_eq!(git(&self.device, &["tag"]), "");
    }
    fn shallow(&self) -> bool {
        git(&self.device, &["rev-parse", "--is-shallow-repository"]) == "true"
    }
}
fn out(reply: &Reply) -> String {
    reply.value.get("out").string().unwrap_or_default()
}
fn names(reply: &Reply) -> Vec<String> {
    let Value::Array(names) = reply.value.get("branches") else {
        panic!("no branches: {}", out(reply));
    };
    names.iter().map(|name| name.string().unwrap()).collect()
}
fn ok(reply: &Reply) {
    assert!(reply.value.get("ok").truth(), "{}", out(reply));
}

#[tokio::test]
async fn the_branch_list_asks_the_server_and_downloads_nothing() {
    for shallow in [true, false] {
        let f = fixture(shallow);
        let before = f.tip("TUNA-RUST");
        let next = f.advance("TUNA-RUST", "next");
        for action in ["git_branch_list", "git_reset_repo_fetch"] {
            let reply = f.tool(serde_json::json!({"action": action})).await;
            ok(&reply);
            let names = names(&reply);
            for branch in OTHERS.iter().chain(&["TUNA-RUST"]) {
                let listed = names
                    .iter()
                    .any(|name| name.strip_prefix("origin/").unwrap_or(name) == *branch);
                assert!(listed, "{action} {branch}: {names:?}");
            }
        }
        f.not_downloaded(&OTHERS);
        assert!(!has(&f.device, &next), "the pull downloads the update");
        assert_eq!(git(&f.device, &["rev-parse", "origin/TUNA-RUST"]), before);
        assert_eq!(f.shallow(), shallow);
    }
}

#[tokio::test]
async fn a_remote_that_cannot_be_asked_does_not_hide_the_others() {
    let f = fixture(true);
    git(
        &f.device,
        &["remote", "add", "fork", "file:///nonexistent.git"],
    );
    git(
        &f.device,
        &["update-ref", "refs/remotes/fork/known", "HEAD"],
    );
    let list = serde_json::json!({"action": "git_branch_list"});
    let listed = names(&f.tool(list.clone()).await);
    for name in ["origin/heavy", "fork/known"] {
        assert!(listed.iter().any(|item| item == name), "{listed:?}");
    }
    // Offline: the branches already here, as before.
    let gone = "file:///nonexistent.git";
    git(&f.device, &["remote", "set-url", "origin", gone]);
    let reply = f.tool(list).await;
    ok(&reply);
    let listed = names(&reply);
    assert!(listed.iter().any(|name| name == "origin/TUNA-RUST"));
    assert!(!listed.iter().any(|name| name == "origin/heavy"));
    // The factory reset needs the server.
    let reply = f.tool(serde_json::json!({"action": "git_reset_repo_fetch"}));
    let reply = reply.await;
    assert!(!reply.value.get("ok").truth());
    assert!(out(&reply).contains("nonexistent.git"), "{}", out(&reply));
}

#[tokio::test]
async fn a_branch_change_fetches_its_branch_alone_despite_the_failing_hook() {
    for shallow in [true, false] {
        for body in [
            serde_json::json!({"action": "git_checkout", "kind": "remote", "remote": "origin", "name": "feature", "branch": "origin/feature"}),
            serde_json::json!({"action": "git_checkout", "branch": "feature"}),
            serde_json::json!({"action": "git_reset_repo_checkout", "branch": "feature"}),
        ] {
            let f = fixture(shallow);
            // The hook does fail a plain switch.
            let hooked = command(&f.device, &["switch", "-q", "-c", "hooked"]);
            assert!(!hooked.status.success());
            git(
                &f.device,
                &[
                    "-c",
                    "core.hooksPath=/dev/null",
                    "switch",
                    "-q",
                    "TUNA-RUST",
                ],
            );

            let reply = f.tool(body).await;
            ok(&reply);
            assert!(reply.value.get("staged").truth());
            let device = &f.device;
            assert_eq!(git(device, &["branch", "--show-current"]), "feature");
            assert_eq!(git(device, &["rev-parse", "HEAD"]), f.tip("feature"));
            let upstream = git(device, &["rev-parse", "--abbrev-ref", "@{upstream}"]);
            assert_eq!(upstream, "origin/feature");
            f.not_downloaded(&["heavy", "group/one"]);
            assert_eq!(f.shallow(), shallow);
            let parent = git(&f.seed, &["rev-parse", "feature~1"]);
            assert_eq!(has(device, &parent), !shallow, "depth 1 on a shallow clone");

            // A later pull still links the update to HEAD and fast-forwards.
            f.advance("feature", "feature-3");
            let tip = f.advance("feature", "feature-4");
            ok(&f.tool(serde_json::json!({"action": "git_pull"})).await);
            assert_eq!(git(device, &["rev-parse", "HEAD"]), tip);
            f.not_downloaded(&["heavy", "group/one"]);
        }
    }
}

#[tokio::test]
async fn an_unusable_branch_change_leaves_the_checkout_alone() {
    let f = fixture(true);
    let head = git(&f.device, &["rev-parse", "HEAD"]);
    git(&f.device, &["branch", "feature"]);
    for (branch, error) in [
        ("absent", "Remote branch origin/absent is unavailable."),
        ("feature", "Local branch feature has a different commit"),
    ] {
        let reply = f
            .tool(serde_json::json!({"action": "git_checkout", "kind": "remote", "name": branch}))
            .await;
        assert!(!reply.value.get("ok").truth());
        assert!(out(&reply).contains(error), "{}", out(&reply));
        assert_eq!(git(&f.device, &["branch", "--show-current"]), "TUNA-RUST");
        assert_eq!(git(&f.device, &["rev-parse", "HEAD"]), head);
    }
    f.not_downloaded(&OTHERS);
}

/// The fetch no longer prunes: a deleted branch must not block a new one.
#[tokio::test]
async fn a_stale_ref_does_not_block_a_branch_below_its_name() {
    let f = fixture(false);
    git(
        &f.device,
        &["update-ref", "refs/remotes/origin/group", "HEAD"],
    );
    let body = serde_json::json!({"action": "git_checkout", "kind": "remote", "name": "group/one"});
    ok(&f.tool(body).await);
    assert_eq!(git(&f.device, &["rev-parse", "HEAD"]), f.tip("group/one"));
}

#[tokio::test]
async fn sync_and_a_new_remote_fetch_no_foreign_branch() {
    for shallow in [true, false] {
        let f = fixture(shallow);
        git(
            &f.device,
            &["update-ref", "refs/remotes/origin/deleted", "HEAD"],
        );
        let head = git(&f.device, &["rev-parse", "HEAD"]);
        f.advance("TUNA-RUST", "next-1");
        let tip = f.advance("TUNA-RUST", "next-2");
        ok(&f.tool(serde_json::json!({"action": "git_sync"})).await);
        let device = &f.device;
        assert_eq!(git(device, &["rev-parse", "origin/TUNA-RUST"]), tip);
        assert_eq!(git(device, &["rev-parse", "HEAD"]), head);
        // Linked to HEAD: two behind, none ahead.
        let counts = [
            "rev-list",
            "--left-right",
            "--count",
            "HEAD...origin/TUNA-RUST",
        ];
        assert_eq!(git(device, &counts), "0\t2");
        let url = format!("file://{}", f.seed.display());
        let body = serde_json::json!({"action": "git_remote_add", "name": "fork", "url": url});
        ok(&f.tool(body).await);
        f.not_downloaded(&OTHERS);
        if !shallow {
            assert!(!git(device, &["for-each-ref"]).contains("origin/deleted"));
        }
    }
}

/// repo_update: a lock another Git may hold stops the tools and stays.
#[tokio::test]
async fn a_fresh_shallow_lock_still_stops_the_branch_list() {
    let f = fixture(true);
    let lock = f.device.join(".git/shallow.lock");
    fs::write(&lock, "").unwrap();
    let reply = f
        .tool(serde_json::json!({"action": "git_branch_list"}))
        .await;
    assert_eq!(reply.status, 409);
    assert!(reply.value.get("error_code").text_eq("GIT_BUSY"));
    assert!(lock.exists());
}
