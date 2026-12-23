//! Abandoned locks and packs in a real repository; /proc and the clock are ours.
use super::*;
use std::{path::Path, process::Command, sync::Mutex};

struct Fixture {
    root: tempfile::TempDir,
    git: PathBuf,
}

fn fixture() -> Fixture {
    assert!(std::env::var_os("GIT_DIR").is_none(), "unset GIT_DIR");
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("proc/42")).unwrap();
    let repository = root.path().join("repository");
    let init = Command::new("git").arg("init").arg(&repository).output();
    assert!(init.unwrap().status.success());
    let git = repository.join(".git");
    fs::create_dir_all(git.join("objects/pack")).unwrap();
    Fixture { root, git }
}

impl Fixture {
    fn running(&self, name: &str) {
        fs::write(self.root.path().join("proc/42/comm"), format!("{name}\n")).unwrap();
    }
    /// Recovery as it runs `age` seconds after the files were written.
    async fn recover(
        &self,
        age: f64,
        pause: impl Fn() + Send + Sync + 'static,
    ) -> Result<bool, Failure> {
        let root = self.root.path();
        let launcher = std::env::current_exe().unwrap();
        let launcher = launcher.parent().unwrap().parent().unwrap();
        let repository = Repository {
            directory: root.join("repository"),
            lock: root.join("lock"),
            launcher: launcher.join("openpilot-process-child"),
        };
        let inspection = Inspection {
            proc_root: root.join("proc"),
            now: Arc::new(move || (Inspection::default().now)() + age),
            pause: Arc::new(move |_| {
                pause();
                Ok(())
            }),
        };
        let lock = Arc::new(File::create(root.join("lock")).unwrap());
        let (_stop, stopped) = watch::channel(false);
        Recovery::with_inspection(repository, inspection)
            .prepare(lock, stopped)
            .await
    }
    fn packs(&self) -> Vec<String> {
        let entries = fs::read_dir(self.git.join("objects/pack")).unwrap();
        let mut names: Vec<_> = entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

fn write(path: &Path, modified: Option<SystemTime>) {
    let file = File::create(path).unwrap();
    if let Some(modified) = modified {
        file.set_modified(modified).unwrap();
    }
}

#[tokio::test]
async fn an_abandoned_shallow_lock_is_removed_and_named() {
    for name in ["index.lock", "shallow.lock"] {
        let f = fixture();
        let lock = f.git.join(name);
        write(&lock, None);
        // Fresh, or old while Git runs: it stays.
        assert!(matches!(f.recover(0., || {}).await, Err(Failure::Busy(_))));
        f.running("git");
        assert!(matches!(f.recover(90., || {}).await, Err(Failure::Busy(_))));
        assert!(lock.exists());
        f.running("bash");
        assert!(f.recover(90., || {}).await.unwrap());
        assert!(!lock.exists());
        assert_eq!(
            removed_message(name),
            format!("[repo_update] removed abandoned {name} after checking Git processes")
        );
    }
}

#[tokio::test]
async fn only_abandoned_temporary_packs_are_removed() {
    let f = fixture();
    let packs = f.git.join("objects/pack");
    let kept = [
        "pack-1.idx",
        "pack-1.keep",
        "pack-1.pack",
        "pack-1.promisor",
        "pack-1.rev",
        "tmp_idx_1",
    ];
    for name in kept.iter().chain(&["tmp_pack_old1", "tmp_pack_old2"]) {
        write(&packs.join(name), None);
    }
    // Written ten minutes later than the others.
    let later = SystemTime::now() + Duration::from_secs(600);
    write(&packs.join("tmp_pack_recent"), Some(later));
    fs::create_dir(packs.join("tmp_pack_directory")).unwrap();
    std::os::unix::fs::symlink("pack-1.pack", packs.join("tmp_pack_link")).unwrap();
    let all = f.packs();

    // Too early; then any Git process, a transport helper too.
    f.running("bash");
    assert!(!f.recover(240., || {}).await.unwrap());
    for name in ["git", "git-remote-http"] {
        f.running(name);
        assert!(!f.recover(660., || {}).await.unwrap());
    }
    // Git started while the files were checked.
    f.running("bash");
    let comm = f.root.path().join("proc/42/comm");
    let start = move || fs::write(&comm, "git\n").unwrap();
    assert!(!f.recover(660., start).await.unwrap());
    // An unreadable process list says nothing.
    fs::rename(f.root.path().join("proc"), f.root.path().join("gone")).unwrap();
    assert!(!f.recover(660., || {}).await.unwrap());
    fs::rename(f.root.path().join("gone"), f.root.path().join("proc")).unwrap();
    assert_eq!(f.packs(), all);

    // One of them grows during the check.
    f.running("bash");
    let growing = Mutex::new(Some(packs.join("tmp_pack_old2")));
    let grow = move || {
        if let Some(path) = growing.lock().unwrap().take() {
            fs::write(path, "more").unwrap();
        }
    };
    // Not reported as a removed lock.
    assert!(!f.recover(660., grow).await.unwrap());
    let mut left = kept.to_vec();
    left.extend(["tmp_pack_directory", "tmp_pack_link", "tmp_pack_old2"]);
    left.push("tmp_pack_recent");
    assert_eq!(f.packs(), left);
}
