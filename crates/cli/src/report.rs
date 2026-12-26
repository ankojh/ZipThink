//! `zipthink report`: the economics, latency and uncertainty of a stored job.
//!
//! It reads the installation's records and runs nothing, so it works while
//! `serve` is stopped. `--json` prints the object `GET /reports/{id}` returns.

use std::{ffi::OsString, path::PathBuf, process::ExitCode, sync::Arc};

use zipthink_core::{Clock, InstallationConfig, JobId, config::default_config_path};
use zipthink_eval::{
    jobs::JobError,
    metrics::{ArmTotals, Interval, Quotient, ReportV1},
};
use zipthink_server::SystemClock;

use crate::{native, usage};

struct Arguments {
    job: JobId,
    config: Option<PathBuf>,
    json: bool,
}

fn parse(args: &[OsString]) -> Option<Arguments> {
    let (job, rest) = args.split_first()?;
    let job = JobId::new(job.to_str().filter(|id| !id.starts_with('-'))?).ok()?;
    let (mut config, mut json, mut grouped) = (None, false, false);
    let mut rest = rest.iter();
    while let Some(arg) = rest.next() {
        match arg.to_str()? {
            "--json" => json = true,
            "--config" if config.is_none() => config = Some(PathBuf::from(rest.next()?)),
            "--group-by" if !grouped && rest.next()? == "workload" => grouped = true,
            _ => return None,
        }
    }
    Some(Arguments { job, config, json })
}

pub fn run(args: &[OsString], env: &dyn Fn(&str) -> Option<OsString>) -> ExitCode {
    let Some(arguments) = parse(args) else {
        return usage();
    };
    let path = arguments
        .config
        .or_else(|| default_config_path(env))
        .and_then(|path| std::path::absolute(path).ok());
    let Some(path) = path else {
        return refuse("no configuration path; set HOME or pass --config PATH");
    };
    let config = match InstallationConfig::load(&path) {
        Ok(config) => config,
        Err(error) => return refuse(&format!("configuration: {}: {}", error.field, error.reason)),
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let Ok(runtime) = runtime else {
        return refuse("cannot start the runtime");
    };
    runtime.block_on(async {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock::default());
        let installation = match native::installation(&path, &config, env, clock).await {
            Ok(installation) => installation,
            Err(error) if error.contains("in use by another process") => {
                return refuse(&format!(
                    "{error}; stop `zipthink serve`, or read GET /zipthink/v1/reports/{{id}}"
                ));
            }
            Err(error) => return refuse(&error),
        };
        let report = installation
            .jobs
            .report(&config.project, arguments.job)
            .await;
        installation.close().await;
        match report {
            Ok(report) if arguments.json => match serde_json::to_string(&report) {
                Ok(json) => {
                    println!("{json}");
                    ExitCode::SUCCESS
                }
                Err(_) => refuse("cannot write the report"),
            },
            Ok(report) => {
                print(&report);
                ExitCode::SUCCESS
            }
            Err(JobError::NotFound) => refuse("no such job in this project"),
            Err(JobError::Invalid { field, reason }) => refuse(&format!("{field}: {reason}")),
            Err(_) => refuse("cannot read the job's record"),
        }
    })
}

fn refuse(why: &str) -> ExitCode {
    eprintln!("report: {why}");
    ExitCode::from(2)
}

/// Printable ASCII only, for names that come from files and responses.
fn show(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_ascii_graphic() { c } else { '?' })
        .collect()
}

fn ratio(ratio: &Quotient, unit: &str) -> String {
    match (&ratio.value, ratio.reason) {
        (Some(value), _) => format!("{}{unit}", value.decimal),
        (None, reason) => format!("undefined ({})", reason.unwrap_or("unknown")),
    }
}

fn interval(interval: &Interval) -> String {
    match (&interval.lower, &interval.upper) {
        (Some(low), Some(high)) => format!("[{low}, {high}]"),
        _ => format!("inconclusive ({})", interval.reason.unwrap_or("unknown")),
    }
}

fn arm(arm: &ArmTotals) -> String {
    let spend = arm.spend.map_or_else(
        || "not priced".into(),
        |s| {
            format!(
                "{} USD known, {} unknown charges",
                s.known, s.unknown_charges
            )
        },
    );
    let time = |latency: &zipthink_eval::metrics::Latency| {
        let median = latency.median_ms.as_ref();
        let median = median.map_or("unknown", |m| m.decimal.as_str());
        let p95 = latency
            .p95_ms
            .map_or_else(|| "unknown".into(), |p| p.to_string());
        format!("median {median} p95 {p95} ms ({} unknown)", latency.unknown)
    };
    format!(
        "{}: {} of {} succeeded, {} unscored; {spend}; per success {}\n    first useful {}; \
         end to end {}",
        show(&arm.policy),
        arm.successes,
        arm.tasks,
        arm.missing_outcomes,
        ratio(&arm.cost_per_success_usd, " USD"),
        time(&arm.first_useful),
        time(&arm.end_to_end),
    )
}

fn print(report: &ReportV1) {
    let done = &report.completeness;
    println!("report {} ({})", report.report_id, report.label);
    println!(
        "job {}: {} of {} cells completed, {} failed, {} unresolved; {} unscored, {} unknown \
         charges",
        report.job_state.as_str(),
        done.completed,
        done.cells,
        done.failed,
        done.unresolved,
        done.missing_outcomes,
        done.unknown_charges,
    );
    println!(
        "bill: {} USD known, of which judge {} USD",
        report.job_bill.known, report.job_overhead.known
    );
    for (section, arms) in [
        ("metered", &report.arms),
        ("subscription (no API price)", &report.subscription),
        ("local (no API price)", &report.local),
    ] {
        if !arms.is_empty() {
            println!("\n{section}");
            arms.iter().for_each(|a| println!("  {}", arm(a)));
        }
    }
    for group in &report.groups {
        println!(
            "\n{} / {} ({} -> {}) / cache {}: {} matched, {} unmatched, {} families",
            serde_json::to_value(group.workload)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default(),
            show(&group.policy),
            show(group.baseline_model.as_deref().unwrap_or("none")),
            show(&group.model),
            group.cache_stratum.as_str(),
            group.matched_pairs,
            group.unmatched_pairs,
            group.independent_families,
        );
        println!(
            "  savings per success {} {}",
            ratio(&group.savings_percent, "%"),
            interval(&group.uncertainty.savings_percent),
        );
        println!(
            "  success change {} {}",
            ratio(&group.success_change_points, " points"),
            interval(&group.uncertainty.success_change_points),
        );
        println!(
            "  p95 end-to-end ratio {} {}",
            ratio(&group.p95_end_to_end_ratio, ""),
            interval(&group.uncertainty.p95_end_to_end_ratio),
        );
        if group.promotion.eligible {
            println!("  promotion: eligible");
        } else {
            println!("  promotion: no ({})", group.promotion.reasons.join(", "));
        }
    }
}
