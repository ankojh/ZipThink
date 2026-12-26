//! `zipthink compare` as an operator runs it, against a local mock.

use std::{
    fs,
    net::SocketAddr,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output},
    sync::Arc,
};

use serde_json::{Value, json};
use zipthink_core::config::EXAMPLE_CONFIG;
use zipthink_eval::freeze;
use zipthink_fixtures::{MockServer, Scenario, Script};
use zipthink_test_support::FakeClock;

/// The first two cases of the core suite, as a suite named `core`.
fn suite(directory: &Path) -> String {
    let core = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/suites/core");
    let manifest = fs::read(core.join("manifest.json")).unwrap();
    let mut manifest: Value = serde_json::from_slice(&manifest).unwrap();
    let listed = manifest["cases"].as_array_mut().unwrap();
    listed.truncate(2);
    fs::create_dir_all(directory.join("cases")).unwrap();
    fs::create_dir_all(directory.join("shared")).unwrap();
    for case in listed {
        let path = case["path"].as_str().unwrap();
        fs::copy(core.join(path), directory.join(path)).unwrap();
        let case: Value = serde_json::from_slice(&fs::read(core.join(path)).unwrap()).unwrap();
        let parts = case["public"]["messages"].as_array().unwrap().iter();
        for part in parts.flat_map(|m| m["parts"].as_array().unwrap()) {
            if let Some(file) = part["path"].as_str() {
                fs::copy(core.join(file), directory.join(file)).unwrap();
            }
        }
    }
    fs::write(directory.join("manifest.json"), manifest.to_string()).unwrap();
    freeze(directory).unwrap().digest().to_owned()
}

fn compare(config: &Path, args: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_zipthink"))
        .env_clear()
        .args(["compare", "--suite", "core", "--config"])
        .arg(config)
        .args(args.split_whitespace())
        .output()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn test_d04_3() {
    // The first call is refused; the other eleven are answered.
    let message = json!({"type": "message", "role": "assistant", "model": "mock-small",
        "content": [], "stop_reason": "end_turn",
        "usage": {"input_tokens": 1, "output_tokens": 1}})
    .to_string();
    let steps: Vec<Value> = (0..12)
        .map(|i| {
            let (status, text) = match i {
                0 => (
                    400,
                    r#"{"type":"error","error":{"type":"invalid_request_error"}}"#,
                ),
                _ => (200, message.as_str()),
            };
            json!({"id": format!("s{i}"), "method": "POST", "path": "/v1/messages",
                "response": {"status": status, "chunks": [{"text": text}]}})
        })
        .collect();
    let scenario = json!({"version": 1, "name": "d04", "steps": steps});
    let scenario: Scenario = serde_json::from_value(scenario).unwrap();
    let script = Script::new(scenario).unwrap();
    let address = SocketAddr::from(([127, 0, 0, 1], 0));
    let server = MockServer::bind(script.clone(), Arc::new(FakeClock::new()), address)
        .await
        .unwrap();

    let root = tempfile::tempdir().unwrap();
    let digest = suite(&root.path().join("suite"));
    let base = format!(
        "provider: mock\n    base_url: \"http://{}\"\n",
        server.addr()
    );
    let evaluation = format!(
        "evaluation:\n  main_model: mock-small\n  cheap_model: mock-small-2026-01-01\n  \
         suites:\n    - {{path: suite, digest: \"{digest}\"}}\npolicy:\n"
    );
    let yaml = EXAMPLE_CONFIG
        .replacen("provider: mock\n", &base, 1)
        .replacen("[mock-small]", "[mock-small, mock-small-2026-01-01]", 1)
        .replacen("project_limit_usd: \"0.00\"", "project_limit_usd: \"1\"", 1)
        .replacen("max_spend_usd: \"0.00\"", "max_spend_usd: \"1\"", 1)
        .replacen("\npolicy:\n", &format!("\n{evaluation}"), 1);
    let config = root.path().join("config.yaml");
    fs::write(&config, yaml).unwrap();
    // A config others can write is refused.
    fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();

    tokio::task::block_in_place(|| {
        let all = "--policies direct,brevity,cheap --repeat 2";
        for refused in [
            "--policies direct,brevty,cheap --offline".to_owned(),
            format!("{all} --metered --price-revision synthetic-1"),
        ] {
            let output = compare(&config, &refused);
            assert_eq!(output.status.code(), Some(2), "{output:?}");
            // Nothing was even opened, so no job exists.
            assert!(!root.path().join("data").exists());
        }

        let offline = compare(&config, &format!("{all} --offline"));
        let text = String::from_utf8(offline.stdout).unwrap();
        assert_eq!(
            offline.status.code(),
            Some(0),
            "{text}{}",
            String::from_utf8_lossy(&offline.stderr)
        );
        assert!(text.contains("expected cells: 12"), "{text}");
        assert!(text.contains("outbound provider calls: not authorized"));
        assert!(text.contains("12 of 12 cells completed"), "{text}");
        assert!(text.contains("measures no savings"));
        assert_eq!(script.sends(), 0);

        let sheet: Value =
            serde_json::from_str(include_str!("../../../config/prices/synthetic.json")).unwrap();
        let revision = sheet["version"].as_str().unwrap();
        let metered = format!("{all} --metered --max-spend 1 --price-revision {revision}");
        let metered = compare(&config, &metered);
        let text = String::from_utf8(metered.stdout).unwrap();
        assert_eq!(metered.status.code(), Some(1), "{text}");
        assert!(
            text.contains("11 of 12 cells completed, 1 failed"),
            "{text}"
        );
        assert_eq!(text.matches("\"state\":\"failed\"").count(), 1);
        assert!(text.contains("MOCK PROVIDER"));
        assert_eq!(script.sends(), 12);
    });
}
