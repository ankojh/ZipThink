//! One call with nothing on disk and no listener, against the offline mock.
//!
//!     cargo run -p zipthink-sdk --example memory_only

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
"path":"/v1/responses","response":{"status":200,"chunks":[{"text":"{\"object\":\"response\",\"status\":\"completed\",\"output\":[]}"}]}}]}"#;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::default());
    let scenario: Scenario = serde_json::from_str(SCENARIO)?;
    let provider = MockProvider::new(Script::new(scenario)?, clock.clone());
    let config = InstallationConfig::from_yaml(CONFIG.as_bytes()).map_err(|e| format!("{e:?}"))?;
    let connection = config.connection("mock").ok_or("no such connection")?;

    let client = ClientBuilder::new()
        .provider(connection.clone(), Arc::new(provider))
        .store(Arc::new(MemoryStore::new(clock.clone())))
        .clock(clock)
        .policy(config.effective_policy().clone())
        .prices(RateSheet::parse(PRICES)?, "mock")
        .build()?;

    // The scope comes from your own authentication, never from a request.
    let caller = Principal {
        principal: PrincipalId::new("prn_example")?,
        project: ProjectId::new("prj_example")?,
        operations: [Operation::Run, Operation::ReadTraces].into(),
    };
    let body = r#"{"model":"mock-small","max_output_tokens":64,"store":false,
        "input":[{"role":"user","content":"Why did the build fail?"}]}"#;
    let mut answer = client
        .run(&caller, Input::responses(body), RunOptions::default())
        .await?;
    let bytes = answer.read_to_end(1 << 20).await?;
    println!("status {}, {} bytes", answer.status(), bytes.len());

    client.shutdown().await;
    let seen = client.inspect(&caller, answer.run().clone()).await?;
    for (sequence, event) in seen.events {
        println!("{sequence} {:?} {:?}", event.stage, event.kind);
    }
    Ok(())
}
