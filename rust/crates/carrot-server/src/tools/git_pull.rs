use super::{
    context::{Context, Reply},
    offline_pull,
    pull_progress::{self, COMMA, JETSON},
    runner::{Completed, Failure},
};
use crate::{json_fields::set, Value};
use std::{path::Path, sync::Arc};

// A retry before reboot already has the new Git HEAD, but still runs the old binaries.
async fn comma_current(root: &Path, before: &str, target: &str) -> bool {
    before == target
        && tokio::fs::read_to_string(root.join("rust/.device-built"))
            .await
            .is_ok_and(|active| active.trim() == target)
}

pub(super) async fn run(context: &Context, manual: bool) -> Result<Reply, Failure> {
    let manual = manual && context.streaming();
    // Capture this before fetching or staging the comma package, which can take minutes.
    let (parked, park_reason) = openpilot_jetlink::park::r2::update_status();
    let started_parked = manual && parked;
    if manual {
        context.pull_started(started_parked, park_reason);
    }
    let (prepared, target) = context.prepare_pull().await?;
    if prepared.code != 0 {
        if manual && super::jetson_pull::paired() && offline_pull::unreachable(&prepared.output) {
            if let Some(head) = offline_pull::ready(context).await? {
                let root = &context.config.paths.repository;
                let waiting = !comma_current(root, &head, &head).await;
                let mut reply = offline_pull::begin(context, waiting)?;
                update_jetson(context, &mut reply, &head, started_parked).await?;
                return Ok(reply);
            }
        }
        return context.result(prepared, None);
    }
    let before = context.git(&["rev-parse", "HEAD"], 15, false).await?;
    if before.code != 0 {
        return context.result(before, None);
    }
    let stage = context.stage_update(target.trim(), None, false, true);
    let staged = if manual && before.output.trim() != target.trim() {
        pull_progress::observe_comma(context, target.trim(), stage).await?
    } else {
        stage.await?
    };
    let ok = staged.code == 0;
    let current = ok
        && manual
        && comma_current(
            &context.config.paths.repository,
            before.output.trim(),
            target.trim(),
        )
        .await;
    let output = format!("{}\n{}", prepared.output, staged.output)
        .trim()
        .to_owned();
    if ok {
        if let (Some(runtime), Some(lock)) = (&context.config.auto_update, &context.runner.lock) {
            runtime
                .clear_for_tools(Arc::clone(lock), context.runner.stopped.clone())
                .await
                .map_err(|error| crate::Error::Source(error.to_string()))?;
        }
    }
    let summary = if ok {
        context.record_staged_update()?;
        if manual {
            context.pull_progress(COMMA, if current { "current" } else { "staged" }, 100, None);
        }
        Some(
            super::git_summary::build(context, before.output.trim(), target.trim(), &output)
                .await?,
        )
    } else {
        None
    };
    context.clear_cache()?;
    let mut reply = context.result(
        Completed {
            code: staged.code,
            output,
            streams: None,
        },
        Some(("git_result_pull_done", Value::Null)),
    )?;
    if let Some(summary) = summary {
        set(&mut reply.value, "update_summary", summary)?;
    }
    set(&mut reply.value, "staged", Value::Bool(ok))?;
    set(
        &mut reply.value,
        "staged_commit",
        Value::text(target.trim()),
    )?;
    set(
        &mut reply.value,
        "reboot_required",
        Value::Bool(ok && !current),
    )?;
    if ok && manual && !super::jetson_pull::paired() {
        context.pull_progress(JETSON, "unpaired", 0, None);
    } else if ok && manual {
        update_jetson(context, &mut reply, target.trim(), started_parked).await?;
    }
    Ok(reply)
}

async fn update_jetson(
    context: &Context,
    reply: &mut Reply,
    target: &str,
    started_parked: bool,
) -> Result<(), Failure> {
    context.pull_progress(JETSON, "checking", 1, None);
    let result = super::jetson_pull::run(context, target, started_parked).await;
    let status = match result {
        Ok((phase, message)) => {
            context.pull_progress(JETSON, phase, 100, None);
            message
        }
        Err((phase, message)) => {
            context.pull_progress(JETSON, phase, 0, None);
            message
        }
    };
    context.append(&format!("\nJetson: {status}\n"))?;
    set(&mut reply.value, "jetson_update", Value::text(status))?;
    set(
        &mut reply.value,
        "jetson_pending",
        Value::Bool(result.is_err()),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn retry_stays_staged_until_built_marker_matches_head_and_target() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("rust")).unwrap();
        let marker = root.join("rust/.device-built");
        let target = "d1c8eb4d4531054cc630f1e2c3bea547b119906b";
        assert!(!comma_current(root, target, target).await);
        std::fs::write(&marker, "previous\n").unwrap();
        assert!(!comma_current(root, target, target).await);
        std::fs::write(&marker, format!("{target}\n")).unwrap();
        assert!(!comma_current(root, "previous", target).await);
        assert!(comma_current(root, target, target).await);
    }
}
