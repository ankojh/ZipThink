//! Data that stays local, a narrower policy for one call, and a recipient
//! checked before anything is sent.
//!
//!     cargo run -p zipthink-sdk --example restricted_connection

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
  privacy: {allowed_connections: [mock], local_only: true}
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

    // A wider permission is refused, and nothing is sent.
    let wider = PartialPolicy::from_json(br#"{"version":1,"privacy":{"capture_content":true}}"#)
        .map_err(|e| format!("{e:?}"))?;
    let options = RunOptions {
        policy: Some(wider),
        ..RunOptions::default()
    };
    let refused = client.run(&caller, Input::responses(body), options).await;
    println!("wider: {}", refused.err().ok_or("was not refused")?);

    // An agent that reads no handoff version written here is refused too.
    let contract = ClientContract {
        audience: Audience::Agent,
        versions: vec![1],
        strict_schema: Asked::No,
        json_only: Asked::No,
        executable_output: Asked::No,
        tools: Asked::No,
    };
    let offer = ClientOffer {
        contract: &contract,
        audience: "agent",
        handoff_versions: &["2"],
        delivery: Delivery::Buffered,
    };
    let refused = client.handoff(&caller, Task::ExplainCiFailure, offer);
    println!("recipient: {}", refused.err().ok_or("was not refused")?);
    assert_eq!(script.sends(), 0);

    // A narrower call goes through.
    let narrower = PartialPolicy::from_json(br#"{"version":1,"limits":{"deadline_ms":5000}}"#)
        .map_err(|e| format!("{e:?}"))?;
    let options = RunOptions {
        policy: Some(narrower),
        ..RunOptions::default()
    };
    let mut answer = client.run(&caller, Input::responses(body), options).await?;
    answer.read_to_end(1 << 20).await?;
    println!("local only: status {}", answer.status());
    client.shutdown().await;
    Ok(())
}
