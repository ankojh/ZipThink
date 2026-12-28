use std::{pin::pin, sync::Arc, task::Poll};

use zipthink_core::{DeliveryState, ErrorCode, Measure, Protocol, Provider};
use zipthink_fixtures::{
    DispatchState, MockEvent, MockEventKind, MockProvider, MockServer, Scenario, Script,
    ScriptErrorKind,
};
use zipthink_test_support::{
    ClientError, FakeClock, LoopbackClient, SeededIds, assert_finished, drive, loopback_addr,
    poll_once, within,
};

const SUCCESS: &str = include_str!("../../../fixtures/provider/v1/mock-success.json");
const SPLIT: &str = include_str!("../../../fixtures/provider/v1/split-utf8-stream.json");
const REQUEST: &[u8] = br#"{"model":"mock-small","max_output_tokens":64,"store":false,"input":[{"role":"user","content":"Explain the synthetic failure."}]}"#;
const PATH: &str = "/v1/responses";

fn script(json: &str) -> Arc<Script> {
    Script::new(Scenario::from_json(json.as_bytes()).unwrap()).unwrap()
}

#[test]
fn test_a05_1() {
    let script = script(
        r#"{"version":1,"name":"timed","steps":[
            {"id":"a","method":"POST","path":"/v1/responses","delay_ms":5,"response":{}},
            {"id":"b","method":"POST","path":"/v1/responses","delay_ms":20,"response":{}}]}"#,
    );
    let clock = FakeClock::new();
    let provider = MockProvider::new(script.clone(), Arc::new(clock.clone()));
    let mut ids = SeededIds::new(7);
    let mut first = provider.send(ids.request(Protocol::OpenaiResponses, REQUEST));
    let mut second = provider.send(ids.request(Protocol::OpenaiResponses, REQUEST));
    let mut done = [false; 2];
    let mut observe = |ms| {
        clock.advance_to(ms);
        for (done, reply) in done.iter_mut().zip([&mut first, &mut second]) {
            if !*done {
                *done = matches!(poll_once(reply.as_mut()), Poll::Ready(Ok(_)));
            }
        }
        (clock.completed(), done.iter().filter(|d| **d).count())
    };
    assert_eq!(observe(0), (0, 0));
    assert_eq!(observe(4), (0, 0));
    assert_eq!(observe(5), (1, 1));
    assert_eq!(observe(20), (2, 2));
    assert_eq!(clock.pending(), 0);
    assert_finished(&script);

    let again = SeededIds::new(7).request(Protocol::OpenaiResponses, REQUEST);
    let same = SeededIds::new(7).request(Protocol::OpenaiResponses, REQUEST);
    assert_eq!(again.trace_id(), same.trace_id());

    for (step, reason) in [
        (r#""delay_ms":-1,"response":{}"#, "negative_delay"),
        (
            r#""response":{},"fault":"stall""#,
            "both_response_and_fault",
        ),
    ] {
        let json = format!(
            r#"{{"version":1,"name":"bad","steps":[{{"id":"a","method":"POST","path":"/",{step}}}]}}"#
        );
        let error = Scenario::from_json(json.as_bytes()).unwrap_err();
        assert_eq!((error.step.as_deref(), error.reason), (Some("a"), reason));
    }
}

#[tokio::test]
async fn test_a05_2() {
    // In process, driven by the fake clock.
    let direct = script(SUCCESS);
    direct.record_requests();
    let clock = FakeClock::new();
    let provider = MockProvider::new(direct.clone(), Arc::new(clock.clone()));
    let mut ids = SeededIds::new(1);
    let request = ids.request(Protocol::OpenaiResponses, REQUEST);
    let response = drive(&clock, provider.send(request)).unwrap();
    assert_eq!(direct.requests()[0].body, REQUEST);

    // Over loopback HTTP, with its own cursor.
    let wrapped = script(SUCCESS);
    let clock = FakeClock::new();
    let any_port = "127.0.0.1:0".parse().unwrap();
    let server = MockServer::bind(wrapped.clone(), Arc::new(clock.clone()), any_port)
        .await
        .unwrap();
    assert_ne!(server.addr().port(), 0);
    let target = server.addr().to_string();
    let pending = tokio::spawn({
        let target = target.clone();
        async move { LoopbackClient::send(&target, "POST", PATH, REQUEST).await }
    });
    clock.wait_for_pending(1).await;
    clock.advance_to(5);
    let mut reply = within(pending).await.unwrap().unwrap();
    let mut chunks = Vec::new();
    while let Some(chunk) = within(reply.chunk()).await.unwrap() {
        chunks.push(chunk);
    }
    assert_eq!(reply.status(), 200);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks.concat(), response.bytes());
    assert_eq!(wrapped.events(), direct.events());
    assert_eq!(wrapped.records(), direct.records());
    // The artificial rates give the FIXTURES.md total.
    assert_eq!(direct.records()[0].charge, Measure::Estimated(350));
    assert_finished(&direct);

    // A second call is refused by both, naming only the case and step.
    let error = drive(
        &FakeClock::new(),
        provider.send(ids.request(Protocol::OpenaiResponses, REQUEST)),
    )
    .unwrap_err();
    assert_eq!(error.safe().code, ErrorCode::Conflict);
    assert_eq!(error.safe().delivery, DeliveryState::NotSent);
    assert_eq!(error.safe().fields[0].field, "mock-success.main");
    assert_eq!(error.safe().fields[0].reason, "unexpected_call");
    let mut refused = within(LoopbackClient::send(&target, "POST", PATH, REQUEST))
        .await
        .unwrap();
    assert_eq!(refused.status(), 409);
    let body = within(refused.chunk()).await.unwrap().unwrap();
    assert_eq!(
        String::from_utf8(body).unwrap(),
        r#"{"case":"mock-success","error":"unexpected_call","step":"main"}"#
    );
    assert_eq!((direct.sends(), wrapped.sends()), (2, 2));
    assert_eq!(
        wrapped.check_finished().unwrap_err().to_string(),
        "case mock-success step main: unexpected_call"
    );

    // Nothing leaves this machine.
    assert!(loopback_addr("192.0.2.1:80").is_err());
    assert!(loopback_addr("example.com:443").is_err());
    let outside = within(LoopbackClient::send("192.0.2.1:80", "GET", "/", b"")).await;
    assert_eq!(outside.err(), Some(ClientError::NonLocal));
    let public = "0.0.0.0:0".parse().unwrap();
    assert!(
        MockServer::bind(wrapped, Arc::new(clock), public)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn test_a05_3() {
    let split = script(SPLIT);
    let clock = FakeClock::new();
    let server = MockServer::bind(
        split.clone(),
        Arc::new(clock.clone()),
        "127.0.0.1:0".parse().unwrap(),
    )
    .await
    .unwrap();
    let target = server.addr().to_string();
    let mut reply = within(LoopbackClient::send(&target, "POST", PATH, REQUEST))
        .await
        .unwrap();
    let mut bytes = within(reply.chunk()).await.unwrap().unwrap();
    bytes.extend(within(reply.chunk()).await.unwrap().unwrap());
    assert_eq!(bytes.last(), Some(&0xc3));
    assert!(std::str::from_utf8(&bytes).is_err());
    clock.wait_for_pending(1).await;
    clock.advance_to(10);
    bytes.extend(within(reply.chunk()).await.unwrap().unwrap());
    assert_eq!(std::str::from_utf8(&bytes).unwrap(), "data: café\n\n");

    // The consumer leaves before the last chunk, while the mock is waiting.
    clock.wait_for_pending(1).await;
    drop(reply);
    clock.wait_for_pending(0).await;
    assert_eq!(split.sends(), 1);
    assert_eq!(
        split.events().last(),
        Some(&MockEvent {
            step: Some(0),
            kind: MockEventKind::Cancelled
        })
    );
    let record = split.records()[0];
    assert_eq!(record.state, DispatchState::Cancelled);
    assert_eq!(record.usage.output_tokens, Measure::Unknown);
    assert_eq!(record.charge, Measure::Unknown);

    // The script cuts a stream, loses a request and stalls another.
    let faults = script(
        r#"{"version":1,"name":"faults","steps":[
            {"id":"cut","method":"POST","path":"/v1/responses",
             "response":{"chunks":[{"text":"a"},{"text":"b"}],"disconnect_at":1}},
            {"id":"lost","method":"POST","path":"/v1/responses","fault":"connection_loss"},
            {"id":"slow","method":"POST","path":"/v1/responses","fault":"stall"},
            {"id":"never","method":"POST","path":"/v1/responses","response":{}}]}"#,
    );
    let clock = FakeClock::new();
    let server = MockServer::bind(
        faults.clone(),
        Arc::new(clock.clone()),
        "127.0.0.1:0".parse().unwrap(),
    )
    .await
    .unwrap();
    let target = server.addr().to_string();
    let mut cut = within(LoopbackClient::send(&target, "POST", PATH, REQUEST))
        .await
        .unwrap();
    assert_eq!(within(cut.chunk()).await, Ok(Some(b"a".to_vec())));
    assert_eq!(within(cut.chunk()).await, Err(ClientError::Connection));
    let lost = within(LoopbackClient::send(&target, "POST", PATH, REQUEST)).await;
    assert_eq!(lost.err(), Some(ClientError::Connection));

    let provider = MockProvider::new(faults.clone(), Arc::new(clock.clone()));
    let request = SeededIds::new(3).request(Protocol::OpenaiResponses, REQUEST);
    {
        let mut stalled = pin!(provider.send(request));
        assert!(poll_once(stalled.as_mut()).is_pending());
        assert_eq!(clock.pending(), 1);
    }
    assert_eq!(clock.pending(), 0);
    let states: Vec<_> = faults.records().iter().map(|r| r.state).collect();
    assert_eq!(
        states,
        [
            DispatchState::Disconnected,
            DispatchState::Lost,
            DispatchState::Cancelled
        ]
    );

    let unused = faults.check_finished().unwrap_err();
    assert_eq!(
        (unused.step.as_deref(), unused.kind),
        (Some("never"), ScriptErrorKind::Unused)
    );
}
