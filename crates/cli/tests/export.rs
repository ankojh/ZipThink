use pip_consumer::replay;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, process::Command, sync::Arc};
use zipthink_accounting::{Evidence, Ledger, Receipt, Reservation, Reserve};
use zipthink_core::{
    Admission, AttemptId, DeliveryState, EndpointId, Event, EventKind, Fingerprint,
    InstallationConfig, Limit, LimitScope, PrincipalId, RunId, RunStore, Stage, Store, TaskId,
    TraceId, Usage, config::EXAMPLE_CONFIG, policy::Usd,
};
use zipthink_server::SystemClock;
use zipthink_store::SqliteStore;

#[tokio::test]
async fn test_i05_3() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.yaml");
    fs::write(&path, EXAMPLE_CONFIG).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let project = InstallationConfig::load(&path).unwrap().project;
    let cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_zipthink"))
            .args(args)
            .arg("--config")
            .arg(&path)
            .output()
            .unwrap()
    };
    let denied = cli(&["export", "trace"]);
    assert!(denied.stdout.is_empty());
    assert_eq!(denied.stderr, b"export_not_granted\n");
    fs::write(
        &path,
        format!("{EXAMPLE_CONFIG}\nexport: {{grant: test}}\n"),
    )
    .unwrap();
    let clock = Arc::new(SystemClock::default());
    let store = Arc::new(
        SqliteStore::open(&root.path().join("data"), clock.clone())
            .await
            .unwrap(),
    );
    let ledger = Ledger::open(store.clone(), clock).await.unwrap();
    let run = RunId::new("run").unwrap();
    let trace = TraceId::new("trace").unwrap();
    let task = TaskId::new("task").unwrap();
    let attempt = AttemptId::new("attempt").unwrap();
    store
        .admit(Admission {
            project_id: project.clone(),
            principal_id: PrincipalId::new("caller").unwrap(),
            session_id: None,
            task_id: task.clone(),
            resumes_task: false,
            run_id: run.clone(),
            trace_id: trace.clone(),
            endpoint: EndpointId::new("v1.responses").unwrap(),
            key: None,
            fingerprint: Fingerprint::of(&[]),
        })
        .await
        .unwrap();
    let usd = |n| Usd::from_nanos(n).unwrap();
    let limit = Limit::Cap(usd(100));
    ledger
        .set_limit(project.clone(), LimitScope::Project, limit)
        .await
        .unwrap();
    // A reservation with no associated event is invisible to the live
    // sink. It must not renumber the first dispatched attempt on replay.
    let unused = AttemptId::new("a0").unwrap();
    for id in [&unused, &attempt] {
        ledger
            .reserve(Reserve {
                project: project.clone(),
                run: run.clone(),
                job: None,
                attempt: id.clone(),
                run_limit: limit,
                bound: Ok(Reservation {
                    amount: usd(50),
                    currency: "USD".into(),
                    rate_version: "synthetic".into(),
                }),
            })
            .await
            .unwrap();
    }
    ledger
        .release_unsent(project.clone(), unused, None)
        .await
        .unwrap();
    ledger
        .mark_dispatch(project.clone(), attempt.clone())
        .await
        .unwrap();
    let mut original = Vec::new();
    for (stage, kind) in [
        (Stage::Validation, EventKind::Admitted),
        (Stage::Dispatch, EventKind::DispatchIntent),
        (Stage::Upstream, EventKind::FirstContent),
        (Stage::Delivery, EventKind::Delivered),
    ] {
        let event = Event {
            version: "1.0".into(),
            project_id: project.clone(),
            task_id: task.clone(),
            run_id: run.clone(),
            trace_id: trace.clone(),
            attempt_id: (kind != EventKind::Admitted).then(|| attempt.clone()),
            at_unix_ms: 100 + original.len() as u64,
            stage,
            kind,
            reason_code: None,
            delivery: (kind == EventKind::Delivered).then_some(DeliveryState::Completed),
            usage: (kind == EventKind::Delivered).then(Usage::default),
        };
        let seq = store.append(event.clone()).await.unwrap();
        original.push((seq, event));
    }
    let first = cli(&["export", "trace"]);
    assert!(first.status.success(), "{:?}", first);
    ledger
        .settle(
            project,
            attempt,
            Evidence::Receipt(Receipt {
                source_id: "receipt".into(),
                currency: "USD".into(),
                amount: usd(37),
            }),
        )
        .await
        .unwrap();
    let output = cli(&["export", "trace"]);
    let rows: Vec<Value> = serde_json::Deserializer::from_slice(&output.stdout)
        .into_iter()
        .collect::<Result<_, _>>()
        .unwrap();
    let schema: Value =
        serde_json::from_str(include_str!("../../../contracts/v1/events.schema.json")).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    for row in &rows {
        validator.validate(row).unwrap()
    }
    let key = rows[0]["run_id"].as_str().unwrap();
    let mut sample = String::new();
    for i in [0, 1, 1, 3] {
        let mut row = rows[i].clone();
        row["future"] = json!(true);
        sample.push_str(&format!("{row}\n"));
    }
    let partial = replay(sample.as_bytes()).unwrap();
    assert_eq!(partial[key].events.len(), 3);
    assert_eq!(partial[key].missing_ranges, [(3, 3)]);
    assert!(partial[key].missing_end);
    let mut conflict = rows[1].clone();
    conflict["at_unix_ms"] = json!(999);
    sample.push_str(&format!("{conflict}\n{}\n", rows[2]));
    let fixed = replay(sample.as_bytes()).unwrap();
    assert!(fixed[key].conflicts.contains(&2));
    assert_eq!(fixed[key].events[&2].at_unix_ms, 101);
    assert!(fixed[key].missing_ranges.is_empty());
    conflict["version"] = json!("2.0");
    assert_eq!(
        replay(conflict.to_string().as_bytes()).unwrap_err(),
        "unsupported_version"
    );
    let complete = replay(&output.stdout[..]).unwrap();
    let result = &complete[key];
    assert!(result.terminal && !result.missing_end && result.missing_ranges.is_empty());
    assert_eq!(result.events[&2].parent, Some(1));
    assert_eq!(result.events[&4].parent, Some(2));
    assert_eq!(result.events.len(), original.len());
    for (seq, event) in original {
        let got = &result.events[&seq];
        assert_eq!(
            json!([got.stage, got.kind, got.at_unix_ms]),
            json!([event.stage, event.kind, event.at_unix_ms])
        );
    }
    let inspect = cli(&["inspect", "trace", "--json"]);
    let detail: Value = serde_json::from_slice(&inspect.stdout).unwrap();
    assert_eq!(result.known_nanousd, Some(37));
    assert_eq!(result.events[&2].attempt, Some(1));
    assert_eq!(result.charges[&1].amount_nanousd, Some(37));
    assert_eq!(result.charges[&2].status, "not_sent");
    assert_eq!(json!(result.known_nanousd), detail["cost"]["known_nanousd"]);
    assert_eq!(
        json!(result.estimated_nanousd),
        detail["cost"]["estimated_nanousd"]
    );
    assert_eq!(
        json!(result.unresolved_attempts),
        detail["cost"]["unresolved_attempts"]
    );
    let cursor = result.cursor.as_deref().unwrap();
    let resumed = cli(&["export", "trace", "--after", cursor]);
    assert!(resumed.status.success());
    assert_eq!(String::from_utf8_lossy(&resumed.stdout).lines().count(), 3);
    let merged = [first.stdout, resumed.stdout].concat();
    assert_eq!(replay(&merged[..]).unwrap()[key].known_nanousd, Some(37));
    let invalid = cli(&["export", "trace", "--after", "malformed"]);
    assert!(invalid.stdout.is_empty());
    assert_eq!(invalid.stderr, b"invalid_cursor\n");
    assert!(pip_consumer::STATUS.contains("no Pip version was tested"));
}
