//! IDs that repeat from run to run.

use std::collections::BTreeSet;

use zipthink_core::{
    AttemptId, NativeEnvelope, Operation, PrincipalId, ProjectId, Protocol, RunHeader, RunId,
    RunRequest, Scope, TaskId, TraceId,
};

/// IDs from a seed and a counter. Each value owns its counter.
#[derive(Debug, Clone)]
pub struct SeededIds {
    seed: u64,
    count: u64,
}

macro_rules! next {
    ($($method:ident => $type:ident, $prefix:literal;)*) => {$(
        pub fn $method(&mut self) -> $type {
            $type::new(self.next($prefix)).expect("a seeded ID is valid")
        }
    )*};
}

impl SeededIds {
    pub fn new(seed: u64) -> Self {
        Self { seed, count: 0 }
    }

    fn next(&mut self, prefix: &str) -> String {
        self.count += 1;
        format!("{prefix}_{:016x}{:016x}", self.seed, self.count)
    }

    next! {
        trace_id => TraceId, "trc";
        run_id => RunId, "run";
        task_id => TaskId, "task";
        attempt_id => AttemptId, "att";
    }

    /// An admitted request with a synthetic scope. Panics on a malformed body.
    pub fn request(&mut self, protocol: Protocol, body: &[u8]) -> RunRequest {
        let scope = Scope {
            principal: PrincipalId::new("prn_test").expect("valid"),
            project: ProjectId::new("prj_test").expect("valid"),
            operations: BTreeSet::from([Operation::Run]),
        };
        let header = RunHeader {
            task_id: Some(self.task_id()),
            ..RunHeader::default()
        };
        let native = NativeEnvelope::parse(protocol, body).expect("a synthetic body parses");
        RunRequest::new(self.trace_id(), scope, header, native)
            .expect("admitted")
            .with_run_id(self.run_id())
    }
}
