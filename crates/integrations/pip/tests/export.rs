use serde_json::{Value, json};
use std::sync::Arc;
use zipthink_core::{ReasonCode, Stage, Usage, config::EXAMPLE_CONFIG};
use zipthink_fixtures::{MockProvider, Scenario, Script};
use zipthink_pip::{Bridge, Grant};
use zipthink_sdk::*;

fn config() -> InstallationConfig {
    InstallationConfig::from_yaml(
        format!("{EXAMPLE_CONFIG}\nexport: {{grant: experiment-1}}\n").as_bytes(),
    )
    .unwrap()
}

#[test]
fn test_i05_1() {
    let disabled = InstallationConfig::from_yaml(EXAMPLE_CONFIG.as_bytes()).unwrap();
    assert_eq!(
        Grant::from_config(&disabled).err(),
        Some("export_not_granted")
    );
    assert!(Bridge::new(&disabled).is_err());
    let cfg = config();
    let grant = Grant::from_config(&cfg).unwrap();
    let run = RunId::new("private_run").unwrap();
    let event = Event {
        version: "1.0".into(),
        project_id: cfg.project.clone(),
        run_id: run.clone(),
        task_id: TaskId::new("internal_source").unwrap(),
        trace_id: TraceId::new("provider_key").unwrap(),
        attempt_id: Some(AttemptId::new("internal_source").unwrap()),
        at_unix_ms: 42,
        stage: Stage::Delivery,
        kind: EventKind::Delivered,
        delivery: Some(DeliveryState::Completed),
        usage: Some(Usage::default()),
        reason_code: Some(ReasonCode::new("provider_key").unwrap()),
    };
    let events = [(1, event)];
    let lines = grant.export(&run, &events, &[], None).unwrap();
    let schema: Value =
        serde_json::from_str(include_str!("../../../../contracts/v1/events.schema.json")).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    for line in &lines {
        let line = line.jsonl();
        assert_eq!(line.lines().count(), 1);
        for private in [
            "private_run",
            "internal_source",
            "provider_key",
            "mock-project",
            "experiment-1",
        ] {
            assert!(!line.contains(private));
        }
        validator
            .validate(&serde_json::from_str(&line).unwrap())
            .unwrap();
    }
    let mut event = json!(lines[0]);
    assert_eq!(event["reason_code"], "other");
    assert_eq!(event["usage"]["input_tokens"]["state"], "unknown");
    event["version"] = json!("2.0");
    assert!(!validator.is_valid(&event));
    event["version"] = json!("1.0");
    event.as_object_mut().unwrap().remove("seq");
    assert!(!validator.is_valid(&event));
    let end = json!(lines[1]);
    let cursor = end["cursor"].as_str();
    let mut rotated = cfg.clone();
    rotated.export_grant = zipthink_core::policy::Alias::new("experiment-2");
    assert_eq!(
        Grant::from_config(&rotated)
            .unwrap()
            .export(&run, &events, &[], cursor)
            .unwrap_err(),
        "invalid_cursor"
    );
    assert!(
        grant
            .export(&RunId::new("other").unwrap(), &[], &[], cursor)
            .is_err()
    );
    rotated.project = ProjectId::new("other").unwrap();
    assert!(
        Grant::from_config(&rotated)
            .unwrap()
            .export(&run, &events, &[], None)
            .is_err()
    );
}
const ANSWER: &str = r#"{"id":"resp_1","object":"response","model":"mock-small","status":"completed","output":[{"id":"msg_1","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"A missing file.","annotations":[]}]}],"usage":{"input_tokens":40,"output_tokens":12}}"#;
const FREE: &str = r#"{"version":"free-1","synthetic":true,"rows":[{"connection":"mock",
"model":"mock-small","currency":"USD","tier":"standard","location":"global",
"effective_from":"2020-01-01",
"per_mtok":{"input":"0","cache_read":"0","cache_write":"0","output":"0"}}]}"#;

#[tokio::test]
async fn test_i05_2() {
    let cfg = config();
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::default());
    let scenario: Scenario = serde_json::from_value(json!({
        "version":1,"name":"pip","steps":[{
            "id":"answer","method":"POST","path":"/v1/responses",
            "response":{"status":200,"headers":{"content-type":"application/json"},
                        "chunks":[{"text":ANSWER}]}
        }]
    }))
    .unwrap();
    let script = Script::new(scenario).unwrap();
    let provider = Arc::new(MockProvider::new(script.clone(), clock.clone()));
    let store = Arc::new(MemoryStore::new(clock.clone()));
    let bridge = Arc::new(Bridge::new(&cfg).unwrap());
    assert!(bridge.subscribe(0).is_err());
    assert!(bridge.subscribe(4097).is_err());
    let slots: Vec<_> = (0..16).map(|_| bridge.subscribe(1).unwrap()).collect();
    assert!(bridge.subscribe(1).is_err());
    drop(slots);
    let mut paused = bridge.subscribe(1).unwrap();
    let mut other = bridge.subscribe(32).unwrap();
    let client = ClientBuilder::new()
        .clock(clock)
        .store(store.clone())
        .events(bridge.clone())
        .policy(cfg.effective_policy().clone())
        .prices(RateSheet::parse(FREE).unwrap(), "mock")
        .provider(cfg.connection("mock").unwrap().clone(), provider)
        .build()
        .unwrap();
    let app = Principal {
        principal: PrincipalId::new("researcher").unwrap(),
        project: cfg.project,
        operations: [Operation::Run, Operation::ReadTraces]
            .into_iter()
            .collect(),
    };
    let input = Input::responses(
        json!({
            "model":"mock-small","max_output_tokens":64,"store":false,"input":[{"role":"user","content":"hello"}]
        })
        .to_string(),
    );
    let mut answer = client
        .run(&app, input, RunOptions::default())
        .await
        .unwrap();
    assert_eq!(answer.read_to_end(4096).await.unwrap(), ANSWER.as_bytes());
    client.shutdown().await;
    assert_eq!(script.sends(), 1);
    let run = answer.run();
    let seen = client.inspect(&app, run.clone()).await.unwrap();
    assert_eq!(seen.events.last().unwrap().1.kind, EventKind::Delivered);
    assert_eq!(json!(paused.next().await.unwrap())["seq"], 1);
    let cursor = paused.cursor(run).unwrap();
    let gap = json!(paused.next().await.unwrap());
    assert_eq!(gap["first_missing_seq"], 2);
    assert_eq!(gap["reason"], "overflow");
    assert!(paused.next().await.is_none());
    let replay = bridge.replay(&*store, run, Some(&cursor)).await.unwrap();
    assert_eq!(replay.len(), seen.events.len());
    assert_eq!(json!(other.next().await.unwrap())["seq"], 1);
    for (line, (seq, _)) in replay.iter().zip(&seen.events[1..]) {
        assert_eq!(json!(line)["seq"], *seq);
        assert_eq!(json!(line), json!(other.next().await.unwrap()));
    }
    assert_eq!(json!(replay.last().unwrap())["terminal"], true);
    let mut foreign = seen.events[0].1.clone();
    foreign.project_id = ProjectId::new("unrelated").unwrap();
    assert!(bridge.recorded(1, foreign).is_err());
    let mut late = bridge.subscribe(1).unwrap();
    bridge.recorded(2, seen.events[1].1.clone()).unwrap();
    let gap = json!(late.next().await.unwrap());
    assert_eq!(gap["first_missing_seq"], 1);
    assert_eq!(gap["reason"], "sequence");
    assert!(late.cursor(run).is_none());
    assert!(late.next().await.is_none());
    let mut queued = bridge.subscribe(1).unwrap();
    bridge.recorded(1, seen.events[0].1.clone()).unwrap();
    bridge.revoke();
    assert!(bridge.subscribe(1).is_err());
    assert!(bridge.recorded(1, seen.events[0].1.clone()).is_err());
    assert!(queued.next().await.is_none());
    assert!(other.cursor(run).is_none());
    assert!(bridge.replay(&*store, run, Some(&cursor)).await.is_err());
}
