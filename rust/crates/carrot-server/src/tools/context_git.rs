use super::{
    context::Context,
    runner::{Completed, Failure},
    text,
};
use crate::{Error, Value};
use std::{os::fd::AsFd, sync::Arc};

impl Context {
    pub async fn repair(
        &self,
        remote: Option<String>,
        upstream: bool,
    ) -> Result<Completed, Failure> {
        let config = Arc::clone(&self.config);
        let lock = self.runner.lock.clone();
        let output = tokio::task::spawn_blocking(move || {
            crate::git_config::repair_git_config(
                &crate::git_config::Repository {
                    directory: &config.paths.repository,
                    launcher: &config.paths.launcher,
                    lock: lock.as_ref().map(|file| file.as_fd()),
                },
                remote.as_deref(),
                upstream,
            )
        })
        .await
        .map_err(|error| Error::Source(error.to_string()))??;
        self.clear_cache()?;
        if self.streaming() {
            self.append(&(output.1.clone() + "\n"))?;
        }
        Ok(Completed {
            streams: None,
            code: output.0,
            output: output.1,
        })
    }
    pub async fn prepare_pull(&self) -> Result<(Completed, String), Failure> {
        let config = Arc::clone(&self.config);
        let lock = self.runner.lock.clone();
        let (code, output, target) = tokio::task::spawn_blocking(move || {
            crate::git_config::prepare_git_pull(&crate::git_config::Repository {
                directory: &config.paths.repository,
                launcher: &config.paths.launcher,
                lock: lock.as_ref().map(|file| file.as_fd()),
            })
        })
        .await
        .map_err(|error| Error::Source(error.to_string()))??;
        if self.streaming() {
            self.append(&(output.clone() + "\n"))?;
        }
        Ok((
            Completed {
                code,
                output,
                streams: None,
            },
            target,
        ))
    }
    pub fn record_staged_update(&self) -> Result<(), Failure> {
        let store = crate::git_state::Store::new(
            self.config
                .paths
                .history
                .parent()
                .unwrap_or(std::path::Path::new("."))
                .into(),
        );
        store.write_pull_time(
            &Value::Null,
            &crate::git_state::Time {
                seconds: Value::Float(text::time()),
                nanoseconds: Value::integer(0),
            },
        )?;
        Ok(())
    }
}

impl Context {
    async fn planned<T: Send + 'static>(
        &self,
        action: impl FnOnce(&crate::git_config::Repository<'_>) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Failure> {
        let config = Arc::clone(&self.config);
        let lock = self.runner.lock.clone();
        Ok(tokio::task::spawn_blocking(move || {
            action(&crate::git_config::Repository {
                directory: &config.paths.repository,
                launcher: &config.paths.launcher,
                lock: lock.as_ref().map(|file| file.as_fd()),
            })
        })
        .await
        .map_err(|error| Error::Source(error.to_string()))??)
    }
    fn completed(&self, result: Result<String, String>) -> Result<Completed, Failure> {
        let (code, output) = match result {
            Ok(output) => (0, output),
            Err(output) => (1, output),
        };
        if self.streaming() && !output.is_empty() {
            self.append(&format!("{output}\n"))?;
        }
        Ok(Completed {
            code,
            output,
            streams: None,
        })
    }
    /// The branches of every remote, or of `only`, as the server lists them;
    /// nothing is downloaded.
    pub async fn server_refs(
        &self,
        only: Option<&'static str>,
    ) -> Result<Result<crate::git_config::ServerRefs, String>, Failure> {
        self.planned(move |repository| crate::git_config::server_refs(repository, only))
            .await
    }
    /// Fetches `<remote>/<branch>` alone; on success the output is the ref to stage.
    pub async fn fetch_branch(&self, remote: &str, branch: &str) -> Result<Completed, Failure> {
        let (remote, branch) = (remote.to_owned(), branch.to_owned());
        let fetched = self
            .planned(move |repository| {
                crate::git_config::fetch_for_checkout(repository, &remote, &branch)
            })
            .await?;
        self.completed(fetched)
    }
    /// Refreshes the branches of `remote` that local branches track.
    pub async fn sync_tracked(&self, remote: &str) -> Result<Completed, Failure> {
        let remote = remote.to_owned();
        let synced = self
            .planned(move |repository| crate::git_config::sync_tracked(repository, &remote))
            .await?;
        self.completed(synced)
    }
    pub async fn stage_update(
        &self,
        target: &str,
        branch: Option<&str>,
        detach: bool,
        ff_only: bool,
    ) -> Result<Completed, Failure> {
        self.progress(
            "prepare verified native source and package",
            if ff_only { 0 } else { 1 },
            1,
        )?;
        let root = &self.config.paths.repository;
        let mut args = vec![
            root.join("rust/bin/openpilot-runtime-install")
                .to_string_lossy()
                .into_owned(),
            "--stage-update".into(),
            "--root".into(),
            root.to_string_lossy().into_owned(),
            "--target".into(),
            target.into(),
        ];
        if let Some(branch) = branch {
            args.extend(["--branch".into(), branch.into()]);
        }
        if detach {
            args.push("--detach".into());
        }
        if ff_only {
            args.push("--ff-only".into());
        }
        let output = self.bounded(&args, 900).await?;
        self.append(&output.output)?;
        Ok(output)
    }
}
