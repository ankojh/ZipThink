//! Policy parsing, layering and revisions.

use std::{fs, path::Path};

use serde_json::{Value, json};
use zipthink_core::{policy::*, *};

fn file(path: &str) -> Vec<u8> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    fs::read(root.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn yaml(text: &str) -> PartialPolicy {
    PartialPolicy::from_yaml(text.as_bytes()).unwrap()
}

fn example() -> PartialPolicy {
    PartialPolicy::from_yaml(&file("examples/policies/mock-project.yaml")).unwrap()
}

fn compile(layers: [&PartialPolicy; 4]) -> Result<EffectivePolicy, FieldError> {
    let [installation, project, workload, request] = layers;
    compile_policy(installation, project, workload, request)
}

#[test]
fn test_a03_1() {
    let as_json = json!({
        "version": 1, "mode": "observe", "strategy": "adaptive",
        "models": {"main": "requested", "compressor": "mock-small", "renderer": "mock-small"},
        "allow_main_model_substitution": false,
        "protect_current_user_message": true, "preserve_cached_prefix": true,
        "output": {"audience": "human", "format": "auto", "streaming": "preserve"},
        "limits": {"max_extra_calls": 3, "max_recovery_rounds": 1, "max_repairs": 1,
            "deadline_ms": 30000, "max_spend_usd": "0.00",
            "min_estimated_savings_fraction": 0.15},
        "privacy": {"capture_content": false, "source_retention": "request",
            "storage": "metadata", "allowed_connections": ["mock"]}
    });
    let parsed = PartialPolicy::from_json(as_json.to_string().as_bytes()).unwrap();
    assert_eq!(parsed, example());
    assert_eq!(parsed.max_spend, Some(Usd::default()));
    assert_eq!(parsed.exact_spans, None);

    let schema = PartialPolicy::schema();
    assert!(
        jsonschema::validator_for(&schema)
            .unwrap()
            .is_valid(&as_json)
    );
    let committed: Value =
        serde_json::from_slice(&file("contracts/v1/policy.schema.json")).unwrap();
    assert_eq!(
        committed, schema,
        "regenerate contracts/v1/policy.schema.json from PartialPolicy::schema()"
    );

    for (document, field, reason) in [
        (
            "version: 1\nmode: observe\nmode: active",
            "mode",
            "duplicate_key",
        ),
        (
            "version: 1\nlimits: {deadline_ms: -1}",
            "limits.deadline_ms",
            "negative",
        ),
        (
            "version: 1\nlimits: {min_estimated_savings_fraction: 1.01}",
            "limits.min_estimated_savings_fraction",
            "above_one",
        ),
        (
            "version: 1\nlimits: {max_spend_usd: -0.01}",
            "limits.max_spend_usd",
            "negative",
        ),
        ("version: 2\nnew_shape: 1", "version", "unsupported_version"),
        ("version: 1\nsk-SECRET: 1", "$", "unknown_key"),
        (
            "version: 1\nlimits: {sk-SECRET: 1}",
            "limits",
            "unknown_key",
        ),
        ("version: 1\na: &a [1]\nb: *a", "$", "alias_not_allowed"),
    ] {
        let error = PartialPolicy::from_yaml(document.as_bytes()).unwrap_err();
        assert_eq!(
            (error.field.as_str(), error.reason.as_str()),
            (field, reason)
        );
    }
    let repeated = br#"{"version":1,"limits":{"max_repairs":1,"max_repairs":2}}"#;
    let error = PartialPolicy::from_json(repeated).unwrap_err();
    assert_eq!(error.field, "limits.max_repairs");
}

#[test]
fn test_a03_2() {
    let none = PartialPolicy::default();
    let cap = |n: u32| yaml(&format!("version: 1\nlimits: {{max_extra_calls: {n}}}"));
    let effective = compile([&cap(10), &cap(8), &none, &cap(3)]).unwrap();
    assert_eq!(effective.policy().max_extra_calls, 3);
    assert_eq!(
        effective.origin("limits.max_extra_calls"),
        Some(Layer::Request)
    );

    // No layer set a spend cap, so a request cannot create one.
    let spend = yaml("version: 1\nlimits: {max_spend_usd: \"5.00\"}");
    let effective = compile([&none, &none, &none, &spend]).unwrap();
    assert_eq!(effective.policy().max_spend, Usd::default());

    let installation = yaml(
        "version: 1\nmode: active\nstrategy: both\nmodels: {compressor: small}\n\
         privacy: {capture_content: true, allowed_connections: [mock, live]}",
    );
    let denied = yaml("version: 1\nprivacy: {capture_content: false}");
    for (request, field) in [
        (
            "privacy: {capture_content: true}",
            "privacy.capture_content",
        ),
        ("strategy: adaptive", "strategy"),
        ("models: {compressor: unlisted}", "models.compressor"),
        ("models: {main: small}", "models.main"),
    ] {
        let request = yaml(&format!("version: 1\n{request}"));
        let error = compile([&installation, &denied, &none, &request]).unwrap_err();
        assert_eq!(error.field, field);
    }

    let empty = yaml("version: 1\nprivacy: {allowed_connections: []}");
    let bypass = yaml("version: 1\nstrategy: direct");
    let effective = compile([&installation, &empty, &none, &bypass]).unwrap();
    assert!(effective.policy().allowed_connections.is_empty());
    assert_eq!(effective.policy().strategy, Strategy::Direct);
    assert_eq!(effective.policy().max_spend, Usd::default());
    let widen = yaml("version: 1\nprivacy: {allowed_connections: [mock]}");
    assert!(compile([&installation, &empty, &widen, &none]).is_err());

    let defaults = compile([&none; 4]).unwrap();
    let policy = defaults.policy();
    assert_eq!(policy.mode, Mode::Observe);
    assert_eq!(policy.main_model.as_str(), "requested");
    assert_eq!(policy.source_retention, Retention::Request);
    assert!(!policy.capture_content && !policy.allow_main_model_substitution);
}

#[test]
fn test_a03_3() {
    let none = PartialPolicy::default();
    let build = |text: &str| compile([&yaml(text), &none, &none, &none]);
    let first = build("version: 1\nmode: compare\nprivacy:\n  allowed_connections: [b, a]\nlimits: {max_spend_usd: \"1.5\", deadline_ms: 9}").unwrap();
    let reordered = build("limits:\n    deadline_ms:   9\n    max_spend_usd: 1.500\nprivacy: {allowed_connections: [a, b]}\nmode: compare\nversion: 1\n").unwrap();
    assert_eq!(first.revision(), reordered.revision());
    assert!(first.export().contains(r#""max_spend_usd":"1.50""#));
    let changed = build("version: 1\nmode: compare\nprivacy: {allowed_connections: [a, b]}\nlimits: {max_spend_usd: 1.5, deadline_ms: 8}").unwrap();
    assert_ne!(first.revision(), changed.revision());

    let full = compile([&example(), &none, &none, &none]).unwrap();
    let export = PartialPolicy::from_json(full.export().as_bytes()).unwrap();
    let again = compile([&export, &none, &none, &none]).unwrap();
    assert_eq!(again.policy(), full.policy());
    assert_eq!(again.revision(), full.revision());
    let request = PartialPolicy::from_json(&file("examples/policies/direct-request.json")).unwrap();
    assert_eq!(
        full.restrict(&request).unwrap(),
        compile([&example(), &none, &none, &request]).unwrap()
    );

    let active = ActivePolicy::new(first.clone());
    let held = active.snapshot();
    let error = active.reload(|| {
        let invalid = PartialPolicy::from_yaml(b"version: 1\nmode: nonsense")?;
        compile([&invalid, &none, &none, &none])
    });
    assert_eq!(error.unwrap_err().field, "mode");
    assert_eq!(*held, first);
    assert_eq!(*active.snapshot(), first);
    active.reload(|| Ok(changed.clone())).unwrap();
    assert_eq!(*held, first);
    assert_eq!(*active.snapshot(), changed);
}
