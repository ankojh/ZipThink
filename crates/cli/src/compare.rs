//! `zipthink compare`: one job over the installation's store, run in this
//! process. Offline unless `--metered` is given with its limits.
//!
//! The store's file lock keeps this apart from a running `serve`, and only the
//! job made here is run.

use std::{ffi::OsString, path::PathBuf, process::ExitCode, sync::Arc};

use serde_json::json;
use zipthink_core::{
    Clock, IdempotencyKey, InstallationConfig, JobId, PrincipalId, Scope,
    config::{MOCK_PROVIDER, default_config_path},
    policy::Usd,
    run::Operation,
};
use zipthink_eval::{
    jobs::{CellState, JobError, JobMode, JobRequest, JobStatus, Jobs, Variants},
    variants::{Effort, Trial, pairings},
};
use zipthink_server::SystemClock;

use crate::{native, usage};

struct Arguments {
    config: Option<PathBuf>,
    suite: String,
    policies: Vec<String>,
    repeat: u32,
    seed: u64,
    effort: Option<Effort>,
    /// Set only for a metered run.
    metered: Option<Metered>,
}

struct Metered {
    max_spend: Usd,
    price_revision: String,
}

/// Why the arguments are refused. No text repeats an argument.
enum Refused {
    Usage,
    Because(&'static str),
}

fn parse(args: &[OsString]) -> Result<Arguments, Refused> {
    let (mut config, mut suite, mut policies) = (None, None, None);
    let (mut repeat, mut seed, mut effort) = (None, None, None);
    let (mut offline, mut metered) = (false, false);
    let (mut max_spend, mut price_revision) = (None, None);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let flag = arg.to_str().ok_or(Refused::Usage)?;
        match flag {
            "--offline" => offline = true,
            "--metered" => metered = true,
            "--config" if config.is_none() => {
                config = Some(PathBuf::from(args.next().ok_or(Refused::Usage)?));
            }
            _ => {
                let slot = match flag {
                    "--suite" => &mut suite,
                    "--policies" => &mut policies,
                    "--repeat" => &mut repeat,
                    "--seed" => &mut seed,
                    "--effort" => &mut effort,
                    "--max-spend" => &mut max_spend,
                    "--price-revision" => &mut price_revision,
                    _ => return Err(Refused::Usage),
                };
                let value = args.next().and_then(|v| v.to_str());
                if slot.replace(value.ok_or(Refused::Usage)?).is_some() {
                    return Err(Refused::Usage);
                }
            }
        }
    }
    let (Some(suite), Some(policies)) = (suite, policies) else {
        return Err(Refused::Usage);
    };
    if offline && metered {
        return Err(Refused::Because("choose --offline or --metered"));
    }
    let metered = if metered {
        let max_spend = max_spend.ok_or(Refused::Because(
            "--metered needs --max-spend USD, the most this job may spend",
        ))?;
        Some(Metered {
            max_spend: Usd::parse(max_spend)
                .ok_or(Refused::Because("--max-spend is not an amount"))?,
            price_revision: price_revision.unwrap_or_default().to_owned(),
        })
    } else if max_spend.is_some() || price_revision.is_some() {
        return Err(Refused::Because("spend flags need --metered"));
    } else {
        None
    };
    let number = |text: Option<&str>, default| match text {
        None => Ok(default),
        Some(text) => text
            .parse::<u64>()
            .map_err(|_| Refused::Because("--repeat and --seed take whole numbers")),
    };
    let effort = match effort {
        None => None,
        Some(text) => Some(Effort::parse(text).ok_or(Refused::Because(
            "--effort is one of low, medium, high, xhigh, max",
        ))?),
    };
    Ok(Arguments {
        config,
        suite: suite.to_owned(),
        policies: policies.split(',').map(str::to_owned).collect(),
        repeat: u32::try_from(number(repeat, 1)?).unwrap_or(u32::MAX),
        seed: number(seed, 0)?,
        effort,
        metered,
    })
}

pub fn run(args: &[OsString], env: &dyn Fn(&str) -> Option<OsString>) -> ExitCode {
    let mut arguments = match parse(args) {
        Ok(arguments) => arguments,
        Err(Refused::Usage) => return usage(),
        Err(Refused::Because(why)) => return refuse(why),
    };
    // Before anything is opened.
    let registered = Variants::builtin();
    if (arguments.policies.iter()).any(|name| registered.get(name).is_none()) {
        let names: Vec<&str> = registered.iter().map(|v| v.id()).collect();
        return refuse(&format!("unknown policy; registered: {}", names.join(", ")));
    }
    let path = arguments
        .config
        .take()
        .or_else(|| default_config_path(env))
        .and_then(|path| std::path::absolute(path).ok());
    let Some(path) = path else {
        return refuse("no configuration path; set HOME or pass --config PATH");
    };
    let config = match InstallationConfig::load(&path) {
        Ok(config) => config,
        Err(error) => return refuse(&format!("configuration: {}: {}", error.field, error.reason)),
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build();
    let Ok(runtime) = runtime else {
        eprintln!("cannot start the runtime");
        return ExitCode::from(1);
    };
    runtime.block_on(async {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock::default());
        match native::installation(&path, &config, env, clock).await {
            Ok(installation) => {
                let jobs = installation.jobs.clone();
                let provider = installation.connection.provider.as_str().to_owned();
                let durable = installation.is_durable();
                let code = compare(&jobs, &config, &provider, durable, arguments).await;
                drop(jobs);
                installation.close().await;
                code
            }
            Err(error) if error.contains("in use by another process") => refuse(&format!(
                "{error}; stop `zipthink serve` on this installation first"
            )),
            Err(error) => refuse(&error),
        }
    })
}

fn refuse(why: &str) -> ExitCode {
    eprintln!("compare: {why}");
    ExitCode::from(2)
}

/// Printable ASCII only, for names that come from files and responses.
fn show(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_ascii_graphic() { c } else { '?' })
        .collect()
}

async fn compare(
    jobs: &Arc<Jobs>,
    config: &InstallationConfig,
    provider: &str,
    durable: bool,
    arguments: Arguments,
) -> ExitCode {
    let suites = jobs.suites().await;
    let mut named = suites.iter().filter(|s| s.suite_id() == arguments.suite);
    let (Some(suite), None) = (named.next(), named.next()) else {
        let approved: Vec<String> = suites.iter().map(|s| show(s.suite_id())).collect();
        let approved = if approved.is_empty() {
            "none".into()
        } else {
            approved.join(", ")
        };
        return refuse(&format!(
            "not exactly one approved suite has that name (evaluation.suites); approved: {approved}"
        ));
    };
    let paid = arguments.metered.as_ref();
    if let Some(metered) = paid {
        let current = jobs.price_revision();
        if current != Some(metered.price_revision.as_str()) {
            return refuse(&match current {
                Some(current) => format!("--metered needs --price-revision {current}"),
                None => "paid jobs are not available on this installation".into(),
            });
        }
    }
    // What a result may be read as. Printed with every result.
    let label = match paid {
        None => "OFFLINE, scripted answers: checks the harness, measures no savings",
        Some(_) if provider == MOCK_PROVIDER => {
            "MOCK PROVIDER, scripted answers: checks the harness, measures no savings"
        }
        Some(_) => "metered",
    };
    let count = arguments.policies.len();
    let cells = suite.cases().len() * count * arguments.repeat as usize;
    println!(
        "suite {}: {} cases, {count} policies, {} repeats, seed {}",
        show(suite.suite_id()),
        suite.cases().len(),
        arguments.repeat,
        arguments.seed,
    );
    println!("{label}");
    println!("expected cells: {cells}");
    match paid {
        None => {
            println!("cost limit: none needed, nothing is spent");
            println!("outbound provider calls: not authorized");
        }
        Some(metered) => {
            println!(
                "cost limit: {} USD for this job; project and run limits also apply",
                metered.max_spend
            );
            println!(
                "outbound provider calls: authorized, to connection {}; no warm-up calls",
                config.selected.as_str()
            );
        }
    }

    let request = JobRequest {
        suite_digest: suite.digest().to_owned(),
        variants: arguments.policies.clone(),
        repeats: arguments.repeat,
        seed: arguments.seed,
        cache: vec![zipthink_eval::jobs::Stratum::Cold],
        mode: if paid.is_some() {
            JobMode::Paid
        } else {
            JobMode::Offline
        },
        cap: paid.map(|m| m.max_spend.to_string()),
        price_revision: paid.map(|m| m.price_revision.clone()),
        effort: arguments.effort,
    };
    let scope = Scope {
        principal: match PrincipalId::new("cli") {
            Ok(principal) => principal,
            Err(_) => return refuse("internal error"),
        },
        project: config.project.clone(),
        operations: [Operation::Compare, Operation::Run].into(),
    };
    // Every invocation is a new submission.
    let key = JobId::generate()
        .ok()
        .and_then(|id| IdempotencyKey::new(id.as_str()));
    let Some(key) = key else {
        return refuse("no randomness");
    };
    let created = match jobs.create(&scope, &key, request).await {
        Ok(created) => created,
        Err(JobError::Invalid { field, reason }) => {
            return refuse(&format!("refused: {field}: {reason}"));
        }
        Err(JobError::TooManyWaiting) => return refuse("too many unfinished jobs"),
        Err(_) => return refuse("the job store failed"),
    };
    let job = created.job_id;
    println!("job {}", job.as_str());

    let project = &config.project;
    let work = jobs.run_job(job.clone());
    tokio::pin!(work);
    let ran = tokio::select! {
        ran = &mut work => ran,
        _ = interrupted() => {
            eprintln!("cancelling");
            let cancelled = jobs.cancel(project, job.clone()).await;
            let ran = work.await;
            if cancelled.is_err() {
                eprintln!("compare: the job could not be cancelled");
            }
            ran
        }
    };
    if ran.is_err() {
        eprintln!("compare: the job store failed");
    }
    let (Ok(status), Ok(trials)) = (
        jobs.status(project, job.clone()).await,
        jobs.trials(project, job).await,
    ) else {
        eprintln!("compare: cannot read the job's record");
        return ExitCode::from(1);
    };
    let complete = report(&status, &trials, label);
    if durable {
        println!("stored: yes, with its manifest and every cell");
    } else {
        println!("stored: no, this installation stores nothing");
    }
    ExitCode::from(u8::from(!complete || ran.is_err()))
}

async fn interrupted() {
    use tokio::signal::unix::{SignalKind, signal};
    match signal(SignalKind::terminate()) {
        Ok(mut terminate) => {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
        }
        Err(_) => drop(tokio::signal::ctrl_c().await),
    }
}

/// Prints every count and every cell that is not a clean comparison. Whether
/// all cells completed.
fn report(status: &JobStatus, trials: &[Trial], label: &str) -> bool {
    let job = &status.job;
    let count = |state| job.cells.iter().filter(|c| c.state == state).count();
    let completed = count(CellState::Completed);
    println!("\nresults ({label})");
    println!(
        "job {}: {completed} of {} cells completed, {} failed, {} unresolved, {} cancelled",
        job.state.as_str(),
        job.cells.len(),
        count(CellState::Failed),
        count(CellState::Unresolved),
        count(CellState::Cancelled),
    );
    let pairs = pairings(&job.cells, trials);
    for cell in &job.cells {
        let trial = trials.iter().find(|t| t.ordinal == cell.ordinal);
        let pair = pairs.iter().find(|p| p.ordinal == cell.ordinal);
        let mut line = json!({
            "case": cell.case_id,
            "repeat": cell.repeat,
            "policy": cell.variant_id,
            "state": cell.state.as_str(),
            "cache_intended": cell.cache_stratum.as_str(),
            "cache_observed": trial.map_or("unknown", |t| t.observed_cache.as_str()),
        });
        if let Some(reason) = &cell.reason {
            line["reason"] = json!(reason);
        }
        if let Some(trial) = trial {
            line["model"] = json!(show(&trial.spec.model));
            line["changed"] = json!(trial.differences);
            if let Some(helper) = &trial.spec.helper {
                line["helper"] = json!({"model": helper.model, "encoder": helper.encoder,
                    "snapshot": trial.helper_snapshot});
            }
            if trial.observed_cache.contradicts(cell.cache_stratum) {
                line["cache_mismatch"] = json!(true);
            }
            if let Some(stop) = &trial.stop {
                line["stop"] = json!(stop);
            }
        }
        if let Some(pair) = pair {
            line["pair"] = json!(pair.verdict.as_str());
            line["pair_cache"] = json!(pair.cache.as_str());
        }
        println!("{line}");
    }
    if status.job.mode == JobMode::Paid {
        println!(
            "cost ({label}): {} USD settled, {} held, {} unresolved",
            status.cost.settled, status.cost.held, status.cost.unresolved
        );
        if status.judge != Default::default() {
            println!(
                "of which judge: {} USD settled, {} held, {} unresolved",
                status.judge.settled, status.judge.held, status.judge.unresolved
            );
        }
    }
    completed == job.cells.len()
}
