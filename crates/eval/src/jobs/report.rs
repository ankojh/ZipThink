//! Freezes what a job recorded into the plain inputs of [`crate::metrics`].
//! It only reads: nothing is recovered, run or settled.

use std::collections::BTreeMap;

use zipthink_accounting::{AccountBasis, Category, Charge, HoldState};
use zipthink_core::{JobId, ProjectId, StoreError, policy::Usd};

use super::{CellState, JobError, JobEvent, JobMode, Jobs};
use crate::{
    metrics::{self, Amount, Outcome, ReportInput, ReportV1, Settlement, Spend, Times, Tokens},
    score::ScoreStage,
    variants::{CacheSeen, Group, compact::wrong_answer, pairings},
};

impl Jobs {
    /// The report of a job as recorded now. Its ID is the job's ID. Another
    /// project's job is `NotFound`.
    pub async fn report(&self, project: &ProjectId, job: JobId) -> Result<ReportV1, JobError> {
        let record = self.parts.queue.job(project.clone(), job.clone()).await?;
        let suite = self.suite(&record.suite_digest).await;
        let suite = suite.ok_or(JobError::Invalid {
            field: "suite",
            reason: "not_available",
        })?;
        let trials = self.trials(project, job.clone()).await?;
        let scores = self.scores(project, job.clone()).await?;
        let (events, _) = self.events(project, job.clone(), 0, u32::MAX).await?;
        let pairs = pairings(&record.cells, &trials);
        // Every trial of an arm asks for the same model, so a failed one has it
        // too.
        let models: BTreeMap<&str, &str> = trials
            .iter()
            .filter_map(|t| {
                let cell = record.cells.iter().find(|c| c.ordinal == t.ordinal)?;
                Some((cell.variant_id.as_str(), t.spec.model.as_str()))
            })
            .collect();

        let mut inputs = Vec::new();
        let mut settlements = Vec::new();
        for cell in &record.cells {
            let case = suite.case(&cell.case_id).ok_or(JobError::Store)?;
            let pair = pairs.iter().find(|p| p.ordinal == cell.ordinal);
            let variant = self.parts.variants.get(&cell.variant_id);
            let trial = trials.iter().find(|t| t.ordinal == cell.ordinal);
            inputs.push(metrics::TrialInput {
                ordinal: cell.ordinal,
                case_id: cell.case_id.clone(),
                family_id: case.spec().family_id.clone(),
                workload: case.spec().profile,
                policy: cell.variant_id.clone(),
                comparison: variant
                    .map(|v| v.group())
                    .or(trial.map(|t| t.group))
                    .unwrap_or(Group::Compression),
                model: models
                    .get(cell.variant_id.as_str())
                    .map_or_else(|| "unknown".into(), |m| (*m).to_owned()),
                repeat: cell.repeat,
                cache_stratum: cell.cache_stratum,
                state: cell.state,
                // A job calls only metered connections, or none.
                billing_basis: AccountBasis::Metered,
                verdict: pair.map(|p| p.verdict),
                observed_cache: pair.map_or_else(
                    // The baseline's own evidence.
                    || trial.map_or(CacheSeen::Unknown, |t| t.observed_cache),
                    |p| p.cache,
                ),
            });
            for attempt in &cell.attempts {
                let paid = self.parts.paid.as_ref().ok_or(JobError::Store)?;
                let charge = paid.ledger.charge(project.clone(), attempt.clone()).await;
                let charge = match charge {
                    Ok(charge) => Some(charge),
                    Err(StoreError::NotFound) => None,
                    Err(_) => return Err(JobError::Store),
                };
                settlements.push(settlement(attempt.as_str(), cell.ordinal, charge));
            }
        }
        // An answer that is not what was asked for has no score and no success.
        let wrong = record.cells.iter().filter(|c| wrong_answer(c));
        let wrong = wrong.map(|c| Outcome {
            ordinal: c.ordinal,
            success: Some(false),
            critical_failure: false,
        });
        let mut transfers = Vec::new();
        let mut outcomes: Vec<_> = scores
            .iter()
            .filter(|s| s.score.stage == ScoreStage::FinalOutput)
            .map(|s| Outcome {
                ordinal: s.score.trial.ordinal,
                success: s.score.success,
                critical_failure: s.score.critical_failure(),
            })
            .chain(wrong)
            .collect();
        for trial in &trials {
            let Some(mut chain) = trial.transfer.clone() else {
                continue;
            };
            // A safe retry can leave a released, unsent attempt before
            // the one that returned the receipt. It consumes no hop.
            let charges = settlements
                .iter()
                .filter(|s| s.ordinal == trial.ordinal && s.amount != Amount::Released);
            if record.mode == JobMode::Offline {
                for hop in &mut chain.hops {
                    hop.cost = Some(0);
                }
            } else {
                for (hop, charge) in chain.hops.iter_mut().zip(charges) {
                    hop.tokens = charge.tokens;
                    if let Amount::Settled { paid, .. } = charge.amount {
                        hop.cost = Some(paid.nanos());
                    }
                }
            }
            if let Some(last) = chain.hops.last().filter(|h| h.hop == chain.depth)
                && record
                    .cells
                    .iter()
                    .any(|c| c.ordinal == trial.ordinal && c.state == CellState::Completed)
            {
                outcomes.push(Outcome {
                    ordinal: trial.ordinal,
                    success: Some(last.success),
                    critical_failure: chain.hops.iter().any(|h| !h.success),
                });
            }
            transfers.push(chain);
        }
        let judge = match record.mode {
            JobMode::Offline => Default::default(),
            JobMode::Paid => self.judge_cost(project, &job).await?,
        };
        // The judge's totals are sums, so an unsettled one counts as one
        // unknown charge.
        let open = judge.held.nanos().saturating_add(judge.unresolved.nanos());
        let job_overhead = Spend {
            known: judge.settled,
            confirmed: Usd::default(),
            estimated: judge.settled,
            unresolved_bound: Usd::from_nanos(open).ok_or(JobError::Store)?,
            unknown_charges: u64::from(open > 0),
        };
        let mut report = metrics::report(&ReportInput {
            job_id: job.as_str().to_owned(),
            job_state: record.state,
            mode: record.mode,
            suite_digest: record.suite_digest.clone(),
            seed: record.seed,
            repeats: record.repeats,
            price_revision: record.price_revision.clone(),
            trials: inputs,
            outcomes,
            settlements,
            times: record
                .cells
                .iter()
                .map(|c| times(c.ordinal, c.state, &events))
                .collect(),
            job_overhead,
        });
        report.transfers = transfers;
        Ok(report)
    }
}

fn settlement(attempt: &str, ordinal: u32, charge: Option<Charge>) -> Settlement {
    let amount = match &charge {
        Some(charge) if charge.currency != "USD" => Amount::Unknown,
        Some(charge) => match (charge.state, charge.paid) {
            (HoldState::Released, _) => Amount::Released,
            (HoldState::Held, _) => Amount::Held {
                bound: charge.bound,
            },
            (HoldState::Settled, Some(paid)) => Amount::Settled {
                paid,
                confirmed: charge.source.as_ref().is_some_and(|s| s.1),
            },
            (HoldState::Settled, None) => Amount::Unknown,
        },
        None => Amount::Unknown,
    };
    let usage = charge.and_then(|c| c.usage);
    let synthetic = usage
        .as_ref()
        .and_then(|u| u.rate.as_ref())
        .is_some_and(|r| r.synthetic);
    let tokens = usage.map(|usage| {
        let mut tokens = Tokens::default();
        for item in &usage.items {
            let total = match item.category {
                Category::Input => &mut tokens.input,
                Category::CacheRead => &mut tokens.cache_read,
                Category::CacheWrite5m | Category::CacheWrite1h | Category::CacheWrite => {
                    &mut tokens.cache_write
                }
                Category::Output => &mut tokens.output,
                Category::Tool(_) => continue,
            };
            *total = total.saturating_add(item.quantity);
        }
        tokens
    });
    Settlement {
        attempt: attempt.to_owned(),
        ordinal,
        amount,
        synthetic,
        tokens,
    }
}

/// From the runner taking the cell to its end. A cell taken twice, lost or
/// never ended has no time. A paid cell reads a whole response, so the first
/// useful output is never observed.
fn times(ordinal: u32, state: CellState, events: &[JobEvent]) -> Times {
    let of = |kind: &str| {
        let events = events.iter().filter(|e| e.cell == Some(ordinal));
        events
            .filter(|e| e.kind == kind)
            .map(|e| e.at_unix_ms)
            .collect::<Vec<_>>()
    };
    let end = match state {
        CellState::Completed => of("cell_completed").pop(),
        CellState::Failed => of("cell_failed").pop(),
        _ => None,
    };
    let start = match of("cell_started")[..] {
        [start] => Some(start),
        _ => None,
    };
    Times {
        ordinal,
        first_useful_ms: None,
        end_to_end_ms: start.zip(end).and_then(|(s, e)| e.checked_sub(s)),
    }
}
