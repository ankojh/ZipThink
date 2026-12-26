//! F07: who gets which form of a decision, and what an envelope may hold.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::Run;
use serde_json::{Value, json};
use zipthink_core::SourceHandle;
use zipthink_decision::*;

const BUILD: &str = include_str!("../../../fixtures/decisions/build.json");
const SCHEMA: &str = include_str!("../../../contracts/v1/handoff.schema.json");
const EXAMPLE: &str = include_str!("../../../contracts/v1/examples/handoff.json");

#[test]
fn test_f07_1() {
    let plain = ClientContract {
        strict_schema: Asked::No,
        json_only: Asked::No,
        executable_output: Asked::No,
        tools: Asked::No,
        versions: vec![1],
        audience: Audience::Human,
    };
    let route = |audience, versions: &[&str], delivery, contract: &ClientContract| {
        let offer = ClientOffer {
            contract,
            audience,
            handoff_versions: versions,
            delivery,
        };
        negotiate_handoff(Task::ExplainCiFailure, &offer)
    };
    let buffered = Delivery::Buffered;
    let human = route("human", &[], buffered, &plain);
    assert!(matches!(human, Route::Text(_)), "{human:?}");
    let agent = route("agent", &["2", "1"], buffered, &plain);
    assert!(matches!(agent, Route::Record(_)), "{agent:?}");
    let native = Route::Native;
    let unsupported = native(NativeCause::UnsupportedVersion);
    for versions in [&["2"][..], &["10"], &[]] {
        assert_eq!(route("agent", versions, buffered, &plain), unsupported);
    }
    assert_eq!(
        route("robot", &["1"], buffered, &plain),
        native(NativeCause::UnknownAudience)
    );
    // Immediate is what a client gets unless it asks to be buffered.
    assert_eq!(
        route("agent", &["1"], Delivery::default(), &plain),
        native(NativeCause::ImmediateStream)
    );
    // A JSON-only client keeps its own shape, with no wrapper.
    let strict = ClientContract {
        json_only: Asked::Yes,
        ..plain.clone()
    };
    for audience in ["human", "agent"] {
        let found = route(audience, &["1"], buffered, &strict);
        assert!(matches!(found, Route::Native(NativeCause::Contract(_))));
    }

    // A handle goes out only with both a grant and a live lookup.
    let warnings = "WARN retrying source map lookup\n".repeat(79);
    let log = format!(
        "$ npm test\n{warnings}config/test.ts:17:9\nError: API_BASE_URL is unset\nProcess exited with code 1"
    );
    let decision = Run::new(&log)
        .record(&serde_json::from_str(BUILD).unwrap())
        .unwrap();
    let handle = format!("src_{}", "a".repeat(64));
    let live = BTreeMap::from([("log".to_owned(), SourceHandle::new(handle.as_str()))]);
    let granted = BTreeSet::from(["log".to_owned()]);
    let none = (BTreeSet::new(), BTreeMap::new());
    let scope = || RecipientScope {
        audience: Audience::Agent,
        project: "prj_test".into(),
        principal: "prn_agent".into(),
        session: None,
    };
    let schema = jsonschema::validator_for(&serde_json::from_str(SCHEMA).unwrap()).unwrap();
    let check = |granted, live| {
        let envelope = HandoffV1::new(&decision, scope(), granted, live);
        let bytes = serde_json::to_vec(&envelope).unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(schema.is_valid(&value), "{value}");
        assert_eq!(HandoffV1::parse(&bytes), Ok(envelope));
        value
    };
    let given = check(&granted, &live);
    assert_eq!(given["availability"][0]["ref"], json!(handle));
    // Unauthorized and expired look the same.
    let unauthorized = check(&none.0, &live);
    let expired = check(&granted, &none.1);
    assert_eq!(unauthorized, expired);
    assert_eq!(unauthorized["availability"][0]["available"], false);
    assert!(!unauthorized.to_string().contains("src_"));

    let mut example: Value = serde_json::from_str(EXAMPLE).unwrap();
    assert!(schema.is_valid(&example));
    assert!(HandoffV1::parse(EXAMPLE.as_bytes()).is_ok());
    example["version"] = json!("2");
    assert_eq!(
        HandoffV1::parse(example.to_string().as_bytes()),
        Err(HandoffError::UnsupportedVersion)
    );
}
