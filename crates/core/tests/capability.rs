//! Capability rows, resolution and the published matrix.

use std::{collections::BTreeSet, fs, path::Path};

use serde_json::{Value, json};
use zipthink_core::{capability::*, *};

#[path = "../examples/compatibility.rs"]
#[allow(dead_code)]
mod compatibility;

const TARGET: Target<'static> = Target {
    provider: "mock",
    endpoint: "/v1/messages",
    api_version: Some("2023-06-01"),
};

fn root() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn committed() -> Vec<(String, String)> {
    compatibility::read(&root(), "config/capabilities").unwrap()
}

fn load(files: &[(String, String)]) -> Result<Registry, RegistryError> {
    let documents: Vec<_> = files
        .iter()
        .map(|(path, text)| Document { path, text })
        .collect();
    Registry::load(&documents)
}

/// The committed files with the row list changed.
fn with_rows(change: impl Fn(&mut Vec<Value>)) -> Result<Registry, RegistryError> {
    let mut files = committed();
    let (_, text) = files
        .iter_mut()
        .find(|(path, _)| path.ends_with("/mock.json"))
        .unwrap();
    let mut document: Value = serde_json::from_str(text).unwrap();
    change(document["rows"].as_array_mut().unwrap());
    *text = document.to_string();
    load(&files)
}

fn request(content: Value) -> Value {
    json!({ "model": "mock-small", "max_tokens": 256,
        "messages": [{ "role": "user", "content": content }] })
}

fn resolve_with(registry: &Registry, target: &Target<'_>, body: &Value) -> Resolution {
    let envelope = NativeEnvelope::opaque(Protocol::AnthropicMessages, body.to_string().as_bytes());
    resolve_capabilities(registry, target, &NativeFeatures::of(&envelope))
}

fn resolve(registry: &Registry, body: &Value) -> Resolution {
    resolve_with(registry, &TARGET, body)
}

fn image() -> Value {
    json!({ "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo=" } })
}

#[test]
fn test_a04_1() {
    let registry = load(&committed()).unwrap();

    let text = resolve(&registry, &request(json!("hello")));
    assert_eq!(text.mode, SupportMode::Supported);
    assert_eq!(text.allowed_ops, BTreeSet::from([Transform::InputEdit]));
    assert_eq!(text.fixture_id.as_deref(), Some("mock-text"));
    assert_eq!(text.model.as_deref(), Some("mock-small-2026-01-01"));

    let native = resolve(&registry, &request(json!([image()])));
    assert_eq!(native.mode, SupportMode::NativeOnly);
    assert!(native.allowed_ops.is_empty());

    // A flag, field or block type without evidence inherits nothing.
    for (name, value) in [
        ("stream", json!(true)),
        (
            "tools",
            json!([{ "name": "read", "input_schema": { "type": "object" } }]),
        ),
        ("tool_choice", json!({ "type": "auto" })),
        (
            "output_config",
            json!({ "format": { "type": "json_schema", "schema": {} } }),
        ),
        ("cache_control", json!({ "type": "ephemeral" })),
        ("x_future_option", json!(1)),
    ] {
        let mut body = request(json!("hello"));
        body[name] = value;
        let result = resolve(&registry, &body);
        assert_eq!(result.mode, SupportMode::Unsupported, "{name}");
        assert!(result.allowed_ops.is_empty(), "{name}");
    }
    for block in [
        json!({ "type": "future_event" }),
        json!({ "type": "text", "text": "a", "citations": [] }),
        json!({ "type": "tool_result", "tool_use_id": "1", "content": [{ "type": "future_event" }] }),
    ] {
        let result = resolve(&registry, &request(json!([block])));
        assert_eq!(result.mode, SupportMode::Unsupported);
        assert_eq!(result.reason.as_str(), "unrecognized_feature");
    }
}

#[test]
fn test_a04_2() {
    let registry = load(&committed()).unwrap();
    let body = request(json!([
        { "type": "thinking", "thinking": "private words", "signature": "sig", "future": 1 },
        { "type": "text", "text": "private words" },
    ]));
    let mixed = resolve(&registry, &body);
    assert_eq!(mixed.mode, SupportMode::NativeOnly);
    assert_eq!(mixed.fixture_id.as_deref(), Some("mock-signed-text"));

    let without =
        with_rows(|rows| rows.retain(|r| r["id"] != "mock-messages-signed-text")).unwrap();
    let blocked = resolve(&without, &body);
    assert_eq!(blocked.mode, SupportMode::Unsupported);
    assert_eq!(blocked.reason.as_str(), "no_certified_route");
    assert_eq!(
        blocked.blocking.as_ref().unwrap().features,
        BTreeSet::from([Feature::Text, Feature::Signed])
    );

    let reversed = with_rows(|rows| rows.reverse()).unwrap();
    assert_eq!(resolve(&reversed, &body), mixed);
    assert_eq!(reversed.render_matrix(), registry.render_matrix());

    // A mixed row cannot grant more than each of its blocks has on its own.
    let generous = with_rows(|rows| rows[2]["allow"] = json!(["input_edit"])).unwrap();
    let narrowed = resolve(
        &generous,
        &request(json!([{"type":"text","text":"a"}, image()])),
    );
    assert_eq!(narrowed.mode, SupportMode::NativeOnly);
    assert_eq!(narrowed.reason.as_str(), "restricted_by_block");

    let disabled = with_rows(|rows| rows[0]["disabled"] = json!(true)).unwrap();
    let withdrawn = resolve(&disabled, &request(json!("hello")));
    assert_eq!(withdrawn.mode, SupportMode::NativeOnly);

    let contradiction = with_rows(|rows| {
        let mut other = rows[0].clone();
        other["id"] = json!("other");
        other["allow"] = json!([]);
        rows.push(other);
    });
    assert_eq!(contradiction.unwrap_err().reason, "duplicate_key");

    // The answer repeats nothing from the request.
    let mut secret = body.clone();
    secret["model"] = json!("private words");
    let unknown = resolve(&registry, &secret);
    assert_eq!(unknown.reason.as_str(), "unknown_model");
    for result in [mixed, blocked, unknown] {
        assert!(!format!("{result:?}").contains("private words"));
    }
}

#[test]
fn test_a04_3() {
    let first = compatibility::render(&root()).unwrap();
    assert_eq!(first, compatibility::render(&root()).unwrap());
    assert_eq!(
        first,
        fs::read_to_string(root().join("docs/compatibility.md")).unwrap(),
        "regenerate with: cargo run --locked -p zipthink-core --example compatibility"
    );
    assert!(first.contains("No live provider is verified."));

    let registry = load(&committed()).unwrap();
    for (version, reason) in [
        (Some("2099-01-01"), "no_certified_route"),
        (None, "missing_api_version"),
    ] {
        let target = Target {
            api_version: version,
            ..TARGET
        };
        let result = resolve_with(&registry, &target, &request(json!("hello")));
        assert_eq!(result.mode, SupportMode::Unsupported);
        assert_eq!(result.reason.as_str(), reason);
    }

    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join("docs")).unwrap();
    for (path, text) in committed() {
        let path = temp.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fs::remove_file(
        temp.path()
            .join("config/capabilities/fixtures/mock-image.json"),
    )
    .unwrap();
    let error = compatibility::publish(temp.path()).unwrap_err();
    assert!(
        error.contains("mock-messages-image: missing_fixture"),
        "{error}"
    );
    assert!(!temp.path().join("docs/compatibility.md").exists());
}
