//! Originals kept for one run: readable by range under the run's own scope,
//! and revoked when the answer ends.
//!
//!     cargo run -p zipthink-sdk --example scoped_sources

use std::sync::Arc;

use zipthink_fixtures::{MockProvider, Scenario, Script};
use zipthink_sdk::*;

const CONFIG: &str = r#"
version: 1
project: prj_example
selected: mock
connections:
  - {alias: mock, provider: mock, auth: {kind: none}, models: [mock-small]}
policy:
  version: 1
  mode: observe
  limits: {max_spend_usd: "1"}
  privacy: {allowed_connections: [mock]}
"#;

/// Zero rates: without a ledger, only calls that cost nothing are sent.
const PRICES: &str = r#"{"version":"free-1","synthetic":true,"rows":[{"connection":"mock",
"model":"mock-small","currency":"USD","tier":"standard","location":"global",
"effective_from":"2020-01-01",
"per_mtok":{"input":"0","cache_read":"0","cache_write":"0","output":"0"}}]}"#;

const SCENARIO: &str = r#"{"version":1,"name":"example","steps":[{"id":"one","method":"POST",
"path":"/v1/responses","response":{"status":200,"headers":{"content-type":"text/event-stream"},"chunks":[{"text":"event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[]}}\n\n"}]}}]}"#;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::default());
    let scenario: Scenario = serde_json::from_str(SCENARIO)?;
    let script = Script::new(scenario)?;
    let provider = MockProvider::new(script.clone(), clock.clone());
    let config = InstallationConfig::from_yaml(CONFIG.as_bytes()).map_err(|e| format!("{e:?}"))?;
    let connection = config.connection("mock").ok_or("no such connection")?;
    let client = ClientBuilder::new()
        .provider(connection.clone(), Arc::new(provider))
        .store(Arc::new(MemoryStore::new(clock.clone())))
        .clock(clock)
        .policy(config.effective_policy().clone())
        .prices(RateSheet::parse(PRICES)?, "mock")
        .build()?;
    let caller = Principal {
        principal: PrincipalId::new("prn_example")?,
        project: ProjectId::new("prj_example")?,
        operations: [Operation::Run].into(),
    };
    let body = r#"{"model":"mock-small","max_output_tokens":64,"store":false,
        "input":[{"role":"user","content":"Why did the build fail?"}]}"#;

    let log = "step 1 ok\nstep 2 failed: missing file\n";
    let options = RunOptions {
        originals: vec![Original {
            allowed: SourceMapping {
                source: "build-log".into(),
                revision: 1,
                ranges: vec![ByteRange::new(0, log.len() as u64)],
            },
            text: log.into(),
        }],
        ..RunOptions::default()
    };
    // Streaming, so that the run is still open after the first chunk.
    let body = body.replace("\"store\"", "\"stream\":true,\"store\"");
    let mut answer = client.run(&caller, Input::responses(body), options).await?;
    let sources = answer.sources().ok_or("no originals")?;
    let handle = sources.handles()[0].clone();
    let line = sources
        .resolve(&handle, 1, vec![ByteRange::new(0, 10)])
        .await?;
    println!("{sources:?}, first range {line:?}");

    while let Some(chunk) = answer.chunk().await {
        chunk?;
    }
    let gone = sources
        .resolve(&handle, 1, vec![ByteRange::new(0, 10)])
        .await;
    println!(
        "after the run: {}",
        if gone.is_err() { "revoked" } else { "kept" }
    );
    client.shutdown().await;
    Ok(())
}
