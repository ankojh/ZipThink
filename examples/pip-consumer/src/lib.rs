//! Independent reader for the local export contract.
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::BufRead,
};

pub const STATUS: &str = concat!(
    "reference consumer ",
    env!("CARGO_PKG_VERSION"),
    "; no Pip version was tested"
);

#[derive(Deserialize)]
struct Line {
    version: String,
    run_id: String,
    #[serde(flatten)]
    body: Body,
}
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Body {
    Event(Event),
    Charge(Charge),
    Gap {
        first_missing_seq: u64,
        reason: String,
    },
    End {
        last_seq: u64,
        terminal: bool,
        cursor: String,
    },
}
#[derive(Debug, Deserialize, Serialize, PartialEq)]
pub struct Event {
    pub seq: u64,
    pub parent: Option<u64>,
    pub attempt: Option<u32>,
    pub at_unix_ms: u64,
    pub stage: String,
    pub kind: String,
    pub status: String,
    pub delivery: Option<String>,
    pub reason_code: Option<String>,
    pub usage: Option<serde_json::Value>,
}
#[derive(Debug, Deserialize, Serialize)]
pub struct Charge {
    pub attempt: u32,
    pub status: String,
    pub amount_nanousd: Option<u64>,
    pub estimated_nanousd: Option<u64>,
    pub reserved_bound_nanousd: Option<u64>,
    pub basis: Option<String>,
}
#[derive(Debug, Default, Serialize)]
pub struct Run {
    pub events: BTreeMap<u64, Event>,
    pub charges: BTreeMap<u32, Charge>,
    pub conflicts: BTreeSet<u64>,
    pub missing_ranges: Vec<(u64, u64)>,
    pub missing_parents: BTreeSet<u64>,
    pub terminal: bool,
    pub cursor: Option<String>,
    pub missing_end: bool,
    pub known_nanousd: Option<u64>,
    pub estimated_nanousd: Option<u64>,
    pub unresolved_attempts: u32,
    pub pending_attempts: u32,
    pub unresolved_bound_nanousd: Option<u64>,
    #[serde(skip)]
    last: u64,
}

fn add(total: &mut Option<u64>, amount: Option<u64>) {
    if let Some(n) = amount {
        *total = Some(total.unwrap_or(0).saturating_add(n).min(i64::MAX as u64))
    }
}

impl Run {
    fn finish(&mut self) {
        let mut prev = 0;
        for (&seq, e) in &self.events {
            if seq > prev + 1 {
                self.missing_ranges.push((prev + 1, seq - 1))
            }
            prev = seq;
            if let Some(parent) = e.parent
                && !self.events.contains_key(&parent)
            {
                self.missing_parents.insert(parent);
            }
            self.terminal |= matches!(e.status.as_str(), "delivered" | "failed");
        }
        if self.last > prev {
            self.missing_ranges.push((prev + 1, self.last))
        }
        self.missing_end = self.cursor.is_none() || prev > self.last;
        let mut unbounded = false;
        for charge in self.charges.values() {
            add(&mut self.known_nanousd, charge.amount_nanousd);
            add(&mut self.estimated_nanousd, charge.estimated_nanousd);
            match charge.status.as_str() {
                "unresolved" => {
                    self.unresolved_attempts += 1;
                    unbounded |= charge.reserved_bound_nanousd.is_none();
                    add(
                        &mut self.unresolved_bound_nanousd,
                        charge.reserved_bound_nanousd,
                    )
                }
                "pending" => self.pending_attempts += 1,
                _ => {}
            }
        }
        if unbounded {
            self.unresolved_bound_nanousd = None
        }
    }
}

pub fn replay(reader: impl BufRead) -> Result<BTreeMap<String, Run>, &'static str> {
    let mut runs = BTreeMap::<String, Run>::new();
    for line in reader.lines() {
        let line: Line =
            serde_json::from_str(&line.map_err(|_| "read_failed")?).map_err(|_| "invalid_line")?;
        if !line
            .version
            .strip_prefix("1.")
            .is_some_and(|minor| !minor.is_empty() && minor.bytes().all(|c| c.is_ascii_digit()))
        {
            return Err("unsupported_version");
        }
        let run = runs.entry(line.run_id).or_default();
        match line.body {
            Body::Event(e) => {
                if e.seq == 0 || e.parent.is_some_and(|p| p == 0 || p >= e.seq) {
                    return Err("invalid_sequence");
                }
                let seq = e.seq;
                if let Some(first) = run.events.get(&seq) {
                    if first != &e {
                        run.conflicts.insert(seq);
                    }
                } else {
                    run.events.insert(seq, e);
                }
            }
            Body::Charge(c) => {
                run.charges.insert(c.attempt, c);
            }
            Body::Gap {
                first_missing_seq,
                reason,
            } => {
                if !matches!(reason.as_str(), "overflow" | "sequence") || first_missing_seq == 0 {
                    return Err("invalid_gap");
                }
                if first_missing_seq > run.last {
                    run.last = first_missing_seq;
                    run.cursor = None;
                }
            }
            Body::End {
                last_seq,
                terminal,
                cursor,
            } => {
                if last_seq >= run.last {
                    run.last = last_seq;
                    run.cursor = Some(cursor);
                    run.terminal = terminal;
                }
            }
        }
    }
    if runs.is_empty() {
        return Err("empty_export");
    }
    for run in runs.values_mut() {
        run.finish()
    }
    Ok(runs)
}
