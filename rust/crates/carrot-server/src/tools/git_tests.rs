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
        // Another test that starts a process at this moment holds a copy of
        // the lock's descriptor until its exec.
        for _ in 0..100 {
            let body = Value::parse(&body.to_string()).unwrap();
            let reply = service.sync(body).await.unwrap();
            let error = reply.value.get("error").string().unwrap_or_default();
            if !error.starts_with("Build or another Git operation") {
                return reply;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("the repository lock stays held");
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
    let error = reply.value.get("error").string().unwrap_or_default();
    assert!(reply.value.get("ok").truth(), "{error} {}", out(reply));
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

impl Fixture {
    /// The boundary commits in .git/shallow, sorted.
    fn boundaries(&self) -> Vec<String> {
        let text = fs::read_to_string(self.device.join(".git/shallow")).unwrap_or_default();
        let mut commits: Vec<_> = text.lines().map(str::to_owned).collect();
        commits.sort();
        commits
    }
    /// What the updates of old releases left on a device: 49 more branches at
    /// depth 1, each a boundary whose parent is on the server only.
    fn old_boundaries(&self) -> Vec<String> {
        let old: Vec<_> = (0..49).map(|index| format!("old-{index}")).collect();
        let mut specs = Vec::new();
        for branch in &old {
            git(&self.seed, &["switch", "-q", "-c", branch, "TUNA-RUST"]);
            commit(&self.seed, &format!("{branch}-1"));
            commit(&self.seed, &format!("{branch}-2"));
            specs.push(format!("refs/heads/{branch}:refs/remotes/origin/{branch}"));
        }
        let mut fetch = vec!["fetch", "-q", "--no-tags", "--depth=1", "origin"];
        fetch.extend(specs.iter().map(String::as_str));
        git(&self.device, &fetch);
        old.iter().map(|branch| self.tip(branch)).collect()
    }
    /// The old boundaries are listed as before and nothing past them came.
    fn untouched(&self, old: &[String]) {
        let boundaries = self.boundaries();
        for commit in old {
            assert!(boundaries.contains(commit), "{commit} moved");
            let parent = git(&self.seed, &["rev-parse", &format!("{commit}~1")]);
            assert!(!has(&self.device, &parent), "{commit} was deepened");
        }
        git(&self.device, &["fsck", "--connectivity-only"]);
    }
    fn advance_by(&self, commits: usize, name: &str) -> String {
        for index in 0..commits {
            self.advance("TUNA-RUST", &format!("{name}-{index}"));
        }
        self.tip("TUNA-RUST")
    }
    async fn pull(&self) -> Reply {
        self.tool(serde_json::json!({"action": "git_pull"})).await
    }
    fn head(&self) -> String {
        git(&self.device, &["rev-parse", "HEAD"])
    }
    fn history(&self) -> String {
        git(&self.device, &["rev-list", "--count", "HEAD"])
    }
}

/// `--deepen` moved all of these boundaries for every update.
#[tokio::test]
async fn a_pull_moves_no_other_shallow_boundary() {
    for action in ["git_pull", "git_sync"] {
        let f = fixture(true);
        let old = f.old_boundaries();
        let before = f.boundaries();
        assert_eq!(before.len(), 50);
        // Release after release: the list does not grow and HEAD's history does.
        for release in 1..=3 {
            let tip = f.advance_by(2, &format!("release-{release}"));
            ok(&f.tool(serde_json::json!({ "action": action })).await);
            ok(&f.pull().await);
            assert_eq!(f.head(), tip);
            assert_eq!(f.boundaries(), before, "{action} {release}");
            assert_eq!(f.history(), (1 + 2 * release).to_string());
        }
        f.untouched(&old);
    }
}

#[tokio::test]
async fn a_pull_links_several_releases_at_once() {
    for commits in [1, 4, 5, 12, 40] {
        let f = fixture(true);
        let old = f.old_boundaries();
        let head = f.head();
        let tip = f.advance_by(commits, "release");
        ok(&f.pull().await);
        assert_eq!(f.head(), tip, "{commits}");
        git(&f.device, &["merge-base", "--is-ancestor", &head, &tip]);
        f.untouched(&old);
        assert!(f.boundaries().len() <= 50, "{commits}");
    }
}

/// The old updater left the update's source commit listed as a boundary with
/// its parent, HEAD, already here. A boundary with a missing parent is real.
#[tokio::test]
async fn a_pull_repairs_a_boundary_whose_parent_is_here() {
    for depth in ["--depth=2", "--depth=1"] {
        let f = fixture(true);
        let old = f.old_boundaries();
        let (head, before) = (f.head(), f.boundaries());
        let tip = f.advance_by(2, "release");
        let source = git(&f.seed, &["rev-parse", "TUNA-RUST~1"]);
        let fetch = ["fetch", "-q", "--no-tags", depth, "origin", "TUNA-RUST"];
        git(&f.device, &fetch);
        let boundary = if depth == "--depth=2" { &source } else { &tip };
        assert!(f.boundaries().contains(boundary));
        assert_eq!(has(&f.device, &source), depth == "--depth=2");
        let linked = ["merge-base", "--is-ancestor", &head, &tip];
        assert!(!command(&f.device, &linked).status.success());

        // Without the server nothing is guessed: the list stays.
        let listed = f.boundaries();
        let url = git(&f.device, &["remote", "get-url", "origin"]);
        let gone = "file:///nonexistent.git";
        git(&f.device, &["remote", "set-url", "origin", gone]);
        assert!(!f.pull().await.value.get("ok").truth());
        assert_eq!(f.boundaries(), listed);

        git(&f.device, &["remote", "set-url", "origin", &url]);
        ok(&f.pull().await);
        assert_eq!(f.head(), tip);
        assert_eq!(f.boundaries(), before);
        f.untouched(&old);
    }
}

/// A depth counted from the update alone would cut the log at the old HEAD.
#[tokio::test]
async fn a_pull_keeps_the_history_behind_head() {
    // A clone with all of its own history that is shallow for another branch.
    let f = fixture(false);
    git(&f.device, &["fetch", "-q", "--depth=1", "origin", "heavy"]);
    assert!(f.shallow());
    let (before, count) = (f.boundaries(), f.history());
    f.advance_by(2, "release");
    ok(&f.pull().await);
    assert_eq!(f.boundaries(), before);
    assert_eq!(
        f.history(),
        (count.parse::<usize>().unwrap() + 2).to_string()
    );

    // Behind a merge the two sides are cut at different depths.
    let f = fixture(true);
    git(&f.seed, &["switch", "-q", "-c", "side", "TUNA-RUST"]);
    let old = commit(&f.seed, "side-1");
    for index in 2..=8 {
        commit(&f.seed, &format!("side-{index}"));
    }
    f.advance_by(3, "main");
    let merge = ["merge", "-q", "--no-ff", "-m", "merge", "side"];
    git(&f.seed, &merge);
    f.advance_by(2, "release-1");
    git(
        &f.device,
        &["fetch", "-q", "--depth=5", "origin", "TUNA-RUST"],
    );
    ok(&f.pull().await);
    let count = f.history();
    f.advance_by(2, "release-2");
    ok(&f.pull().await);
    assert_eq!(f.head(), f.tip("TUNA-RUST"));
    assert!(!has(&f.device, &old), "the side branch was downloaded");
    // HEAD's own commits up to the merge are still in the log.
    assert!(f.history().parse::<usize>().unwrap() >= 5, "{count}");
    git(&f.device, &["fsck", "--connectivity-only"]);
}

#[tokio::test]
async fn a_pull_that_is_no_fast_forward_is_refused_and_stays_bounded() {
    for case in ["ahead", "diverged", "forced", "unrelated"] {
        let f = fixture(true);
        let old = f.old_boundaries();
        match case {
            "ahead" => drop(commit(&f.device, "local")),
            "diverged" => {
                commit(&f.device, "local");
                f.advance_by(2, "release");
            }
            "forced" => {
                f.advance_by(2, "release");
                ok(&f.pull().await);
                git(&f.seed, &["reset", "-q", "--hard", "HEAD~1"]);
                f.advance_by(3, "forced");
            }
            _ => {
                git(&f.seed, &["switch", "-q", "--orphan", "new"]);
                for index in 0..150 {
                    let message = format!("new-{index}");
                    let args = ["commit", "-q", "--allow-empty", "-m", &message];
                    git(&f.seed, &args);
                }
                git(&f.seed, &["branch", "-f", "TUNA-RUST", "new"]);
            }
        }
        let head = f.head();
        let tracked = git(&f.device, &["rev-parse", "origin/TUNA-RUST"]);
        let mut state = None;
        for attempt in 0..2 {
            let reply = f.pull().await;
            assert!(!reply.value.get("ok").truth(), "{case}");
            let output = out(&reply);
            assert!(output.contains("Cannot fast-forward"), "{case}: {output}");
            assert_eq!(f.head(), head, "{case}");
            let now = git(&f.device, &["rev-parse", "origin/TUNA-RUST"]);
            assert_eq!(now, tracked, "{case}");
            f.untouched(&old);
            // A retry downloads nothing more.
            let objects = git(&f.device, &["count-objects", "-v"]);
            let current = Some((f.boundaries(), objects));
            assert!(attempt == 0 || state == current, "{case}");
            state = current;
        }
        if case == "unrelated" {
            let tip = f.tip("TUNA-RUST");
            let fetched = git(&f.device, &["rev-list", "--count", &tip]);
            assert_eq!(fetched, "65", "one kept commit and 64 to look for it");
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
