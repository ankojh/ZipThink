//! `zipthink inspect ID`: one trace, as `GET /zipthink/v1/traces/{id}` shows it.
//!
//! It reads the database directly and read-only, so it works beside a running
//! gateway without a sign-in. It migrates nothing, writes no record and opens no
//! connection to any provider.

use std::{path::Path, process::ExitCode};

use serde_json::{Value, json};
use zipthink_core::{Clock, InstallationConfig, StoreError, TraceId, policy::Storage};
use zipthink_server::SystemClock;
use zipthink_store::{History, OpenHistoryError, TraceDetail};

use crate::native::DATA_DIRECTORY;

pub fn run(path: &Path, id: &str, as_json: bool) -> ExitCode {
    match read(path, id) {
        Ok(detail) => {
            if as_json {
                println!("{}", json!(detail));
            } else {
                print!("{}", text(&json!(detail)));
            }
            ExitCode::SUCCESS
        }
        Err((exit, code, help)) => {
            if as_json {
                println!("{}", json!({ "status": "failed", "code": code }));
            } else {
                eprintln!("inspect failed: {help}");
            }
            ExitCode::from(exit)
        }
    }
}

/// An exit code, a stable code and what to do.
type Failure = (u8, &'static str, &'static str);

fn read(path: &Path, id: &str) -> Result<TraceDetail, Failure> {
    let config = InstallationConfig::load(path).map_err(|_| {
        let help = "the configuration cannot be loaded; see zipthink doctor --offline";
        (2, "invalid_config", help)
    })?;
    if config.effective_policy().policy().storage == Storage::None {
        let help = "storage is none, so no history is kept; use metadata or capture storage";
        return Err((2, "no_storage", help));
    }
    let missing: Failure = (1, "not_found", "no trace with this ID in the project");
    let trace = TraceId::new(id).map_err(|_| missing)?;
    let unavailable: Failure = (1, "store_unavailable", "the database cannot be read");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| unavailable)?;
    let now = SystemClock::default().now().map_err(|_| unavailable)?;
    let directory = path.parent().unwrap_or(Path::new(".")).join(DATA_DIRECTORY);
    runtime.block_on(async {
        let history = History::open_read_only(&directory)
            .await
            .map_err(|error| match error {
                OpenHistoryError::Missing => {
                    let help = "nothing is recorded yet; run zipthink serve first";
                    (1, "no_history", help)
                }
                OpenHistoryError::Insecure => {
                    let help = "the database path is not private to this user";
                    (1, "insecure_database", help)
                }
                OpenHistoryError::Schema => {
                    let help = "the database is from another version; \
                                zipthink serve of this version upgrades an older one";
                    (1, "schema_mismatch", help)
                }
                OpenHistoryError::Unavailable => unavailable,
            })?;
        let detail = history.trace(&config.project, &trace, now.unix_ms).await;
        history.close().await;
        detail.map_err(|error| match error {
            StoreError::NotFound => missing,
            _ => unavailable,
        })
    })
}

/// A stored value as terminal text: printable ASCII only, so that nothing can
/// move the cursor or restyle the screen.
fn show(value: &Value) -> String {
    let text = match value {
        Value::Null => return "unknown".into(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    text.chars()
        .map(|c| if (' '..='~').contains(&c) { c } else { '?' })
        .collect()
}

/// Nanodollars as dollars.
fn money(value: &Value) -> String {
    match value.as_u64() {
        Some(nanos) => format!("${}.{:09}", nanos / 1_000_000_000, nanos % 1_000_000_000),
        None => "unknown".into(),
    }
}

fn text(trace: &Value) -> String {
    let cost = &trace["cost"];
    let mut lines = vec![
        format!("trace     {}", show(&trace["trace_id"])),
        format!("run       {}", show(&trace["run_id"])),
        format!("task      {}", show(&trace["task_id"])),
        format!("session   {}", show(&trace["session_id"])),
        format!("model     {}", show(&trace["route"]["model"])),
        format!(
            "transport {} ({})",
            show(&trace["transport"]["delivery"]),
            show(&trace["transport"]["reason_code"])
        ),
        format!("success   {}", show(&trace["success"])),
        format!(
            "cost      known {}, estimated {}, unresolved attempts {} (held up to {})",
            money(&cost["known_nanousd"]),
            money(&cost["estimated_nanousd"]),
            show(&cost["unresolved_attempts"]),
            money(&cost["unresolved_bound_nanousd"]),
        ),
        format!(
            "content   request {}, response {}",
            show(&trace["capture"]["request"]),
            show(&trace["capture"]["response"])
        ),
    ];
    if cost["ledger_conflicts"] != 0 {
        lines.push(format!(
            "warning   {} ledger conflicts await review",
            show(&cost["ledger_conflicts"])
        ));
    }
    for attempt in trace["attempts"].as_array().into_iter().flatten() {
        lines.push(format!(
            "attempt {} {} {}: {} {}",
            show(&attempt["number"]),
            show(&attempt["attempt_id"]),
            show(&attempt["state"]),
            show(&attempt["cost"]["status"]),
            money(&attempt["cost"]["amount_nanousd"]),
        ));
    }
    for step in trace["timeline"].as_array().into_iter().flatten() {
        let what = ["reason_code", "phase", "kind", "model"]
            .iter()
            .find_map(|key| step.get(*key).filter(|v| !v.is_null()));
        lines.push(format!(
            "step {} {} {} {} {}",
            show(&step["seq"]),
            show(&step["at_unix_ms"]),
            show(&step["stage"]),
            show(&step["type"]),
            what.map(show).unwrap_or_default(),
        ));
    }
    lines
        .iter()
        .map(|line| format!("{}\n", line.trim_end()))
        .collect()
}
