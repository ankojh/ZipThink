//! Offline certification. Only the exact A04 cases below can produce evidence.
#[path = "../examples/compat/gateway.rs"]
mod gateway;
#[path = "compat/wire.rs"]
mod wire;

use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use std::{
    fs,
    path::{Path, PathBuf},
};
use wire::{Turn, paired};
use zipthink_core::{
    NativeEnvelope, builtin_registry,
    capability::{CapabilityKey, SupportMode, Target},
};
use zipthink_server::{CHAT_PATH, MESSAGES_PATH, RESPONSES_PATH};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}
const TEST: &str = "crates/server/tests/compat.rs";
const CLIENT: &str = "LoopbackClient / hyper 1.13.1";
const CASES: &[&str] = &[
    "mock-text",
    "mock-tool-loop",
    "mock-chat-text",
    "mock-responses-text",
];

struct Case {
    key: CapabilityKey,
    fixture: String,
    path: String,
    turn: Turn,
}

#[derive(Deserialize)]
struct Fixture {
    id: String,
    source: String,
    provider: String,
    api_version: String,
    endpoint: String,
    protocol: zipthink_core::Protocol,
    request: Box<RawValue>,
}

fn case(id: &str) -> Option<Case> {
    if !CASES.contains(&id) {
        return None;
    }
    let registry = builtin_registry().ok()?;
    let row = registry.rows().find(|r| r.fixture_id == id)?;
    let path = registry.evidence_path(id)?;
    let fixture: Fixture = serde_json::from_slice(&fs::read(root().join(path)).ok()?).ok()?;
    let key = &row.key;
    let version = if key.endpoint == MESSAGES_PATH {
        wire::ANTHROPIC_VERSION
    } else {
        "v1"
    };
    if key.provider != "mock"
        || key.api_version != version
        || fixture.source != "mock"
        || fixture.id != id
        || fixture.provider != key.provider
        || fixture.api_version != key.api_version
        || fixture.endpoint != key.endpoint
        || fixture.protocol != key.protocol
    {
        return None;
    }
    let request = fixture.request.get().to_owned();
    let target = Target {
        provider: &key.provider,
        endpoint: &key.endpoint,
        api_version: Some(&key.api_version),
    };
    let native = NativeEnvelope::opaque(key.protocol, request.as_bytes());
    let resolved = registry.resolve(&target, &native);
    if resolved.mode == SupportMode::Unsupported
        || resolved.fixture_id.as_deref() != Some(id)
        || resolved.model.as_ref() != Some(&key.model)
    {
        return None;
    }
    let answer = match key.endpoint.as_str() {
        MESSAGES_PATH => {
            let scenario: Value =
                serde_json::from_str(include_str!("../../../fixtures/anthropic/messages.json"))
                    .ok()?;
            scenario["steps"][0]["response"]["chunks"][0]["text"]
                .as_str()?
                .to_owned()
        }
        CHAT_PATH => {
            // This request asks for one choice, unlike the two-choice schema probe.
            let mut response: Value =
                serde_json::from_str(include_str!("../../../fixtures/openai/chat/response.json"))
                    .ok()?;
            response["choices"].as_array_mut()?.truncate(1);
            response.to_string()
        }
        RESPONSES_PATH => {
            // No continuation was requested in this single-turn case.
            let mut response: Value = serde_json::from_str(include_str!(
                "../../../fixtures/openai/responses/turn2-response.json"
            ))
            .ok()?;
            response["previous_response_id"] = Value::Null;
            response.to_string()
        }
        _ => return None,
    };
    Some(Case {
        key: key.clone(),
        fixture: id.into(),
        path: path.into(),
        turn: Turn::whole(request, answer),
    })
}

#[path = "compat/report.rs"]
mod report;
use report::{Pin, certify, render};

#[tokio::test]
async fn test_i07_1() {
    let plain = Pin::current("mock-text").unwrap();
    let evidence = certify(&plain).await.unwrap();
    let mut cross = plain.clone();
    use zipthink_core::capability::Feature;
    cross.key.features.extend([Feature::Tools, Feature::Stream]);
    let rows = render(&[plain.clone(), cross], &[evidence], "2026-12-25");
    assert_eq!(rows.matches("native_only").count(), 1);
    assert!(rows.contains("unsupported ("));
    let mut wrong = plain.clone();
    wrong.mode = "input_edit".into();
    assert!(certify(&wrong).await.is_none());
    wrong = plain.clone();
    wrong.key.api_version = "future".into();
    assert!(certify(&wrong).await.is_none());
    wrong = plain;
    wrong.test_path = "missing.rs".into();
    assert!(certify(&wrong).await.is_none());
}

#[tokio::test]
async fn test_i07_2() {
    let mut tool = Pin::current("mock-tool-loop").unwrap();
    let evidence = certify(&tool).await.unwrap();
    assert!(!evidence.pin.test_revision.is_empty() && !evidence.pin.fixture_digest.is_empty());
    tool.key
        .features
        .insert(zipthink_core::capability::Feature::Stream);
    let before = wire::sends();
    assert!(certify(&tool).await.is_none());
    assert_eq!(wire::sends(), before);
    wire::probes().await;
}

#[tokio::test]
async fn test_i07_3() {
    report::publish().await;
}
