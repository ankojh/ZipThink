//! Allowance window arithmetic.

use std::collections::BTreeSet;

use zipthink_accounting::allowance::{AccountBasis, Ratio, Revision, Stored, Window, WindowReport};
use zipthink_core::{TaskId, events::Costs};
use zipthink_store::Completion;

const WINDOW: &str = include_str!("../../../fixtures/billing/subscription-window.json");

fn report(start: u64, end: u64, allowance: Option<u64>, observed: Option<u64>) -> WindowReport {
    let mut window: Window = serde_json::from_str(WINDOW).unwrap();
    (window.start_unix_ms, window.end_unix_ms) = (start, end);
    (window.allowance, window.observed) = (allowance, observed);
    let done = |id: &str, at| Completion {
        task_id: TaskId::new(id).unwrap(),
        started_at_unix_ms: 10,
        completed_at_unix_ms: at,
        metered: false,
    };
    let stored = Stored {
        basis: AccountBasis::Subscription,
        active: Revision {
            recorded_at_unix_ms: 0,
            recorded_by: "caller".into(),
            window,
        },
        earlier: Vec::new(),
        resets: BTreeSet::from([60]),
    };
    let tasks = [done("task_1", 59), done("task_2", 60)];
    WindowReport::new(stored, &tasks, Costs::of(&[]))
}

#[test]
fn test_c06_1() {
    let first = report(0, 60, None, Some(30));
    let second = report(60, 120, Some(0), Some(0));
    // A completion at the boundary belongs to the later window only.
    assert_eq!((first.completed_tasks, second.completed_tasks), (1, 1));
    assert_eq!(second.tasks_spanning_reset, 1);
    assert_eq!(second.spanning_reset_task_ids[0].as_str(), "task_2");
    assert_eq!(first.tasks_spanning_reset, 0);

    // Unknown or zero denominators give no ratio, and absent stays absent.
    assert_eq!(first.utilization, None);
    assert_eq!(second.utilization, None);
    assert_eq!(second.tasks_per_unit, None);
    assert_eq!(first.time_to_limit_ms, None);
    assert_eq!(first.local, None);
    assert_eq!(Ratio::of(Some(1), Some(4)).unwrap().value, 0.25);
}
