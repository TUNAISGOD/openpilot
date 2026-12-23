use super::{
    context::{Context, Reply},
    runner::{Completed, Failure},
};
use crate::Value;

pub(super) async fn fetch(context: &Context) -> Result<Reply, Failure> {
    context.progress("check origin", 1, 2)?;
    let configured = context
        .git(&["remote", "set-branches", "origin", "*"], 15, false)
        .await?;
    if configured.code != 0 {
        return context.result(configured, None);
    }
    context.progress("list origin branches", 2, 2)?;
    // Other branches are not fetched; list origin's from the server.
    let failure = |output: String| Completed {
        code: 1,
        output,
        streams: None,
    };
    let server = match context.server_refs(Some("origin")).await? {
        Ok(server) => server,
        Err(message) => {
            context.append(&format!("{message}\n"))?;
            return context.result(failure(message), None);
        }
    };
    if let Some((_, message)) = server.failed.first() {
        context.append(&format!("{message}\n"))?;
        return context.result(failure(message.clone()), None);
    }
    let branches: std::collections::BTreeSet<_> = server
        .names
        .iter()
        .filter_map(|name| name.strip_prefix("origin/"))
        .collect();
    let output = format!("origin: {} branches", branches.len());
    context.append(&output)?;
    Ok(Reply::ok(Value::object([
        ("ok", Value::Bool(true)),
        (
            "summary_vars",
            Value::object([("count", Value::integer(branches.len()))]),
        ),
        (
            "branches",
            Value::Array(branches.iter().map(|branch| Value::text(branch)).collect()),
        ),
        ("out", Value::text(&output)),
        (
            "summary_key",
            Value::text("git_result_reset_repo_fetch_done"),
        ),
    ])))
}
