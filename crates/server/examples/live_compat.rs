//! Optional one-shot smoke check. Never called from the certification suite.
#[path = "compat/gateway.rs"]
mod gateway;

use serde_json::Value;
use std::{path::Path, process::Command};
use zipthink_core::InstallationConfig;
use zipthink_providers::environment_lookup;
use zipthink_server::CHAT_PATH;
use zipthink_test_support::LoopbackClient;

const PRICES: &str = include_str!("../../../config/prices/openai-2026-12-25.json");
const SYNTHETIC: &[u8] = br#"{"model":"gpt-6-luna","service_tier":"default","max_completion_tokens":16,"messages":[{"role":"user","content":"Reply with OK."}]}"#;
const CONFIG: &str = r#"version: 1
project: prj_compat
selected: target
openai: target
spending: {project_limit_usd: "0.01"}
connections:
  - alias: target
    provider: openai
    base_url: https://api.openai.com
    auth: {kind: bearer, env: OPENAI_API_KEY}
    models: [gpt-6-luna]
policy:
  version: 1
  mode: observe
  limits: {deadline_ms: 30000, max_spend_usd: "0.01"}
  privacy: {allowed_connections: [target]}
"#;

async fn check(route: &gateway::Route) -> Option<()> {
    let headers = [
        ("authorization", route.bearer.as_str()),
        ("content-type", "application/json"),
    ];
    let mut client = LoopbackClient::send_with(&route.addr, "POST", CHAT_PATH, &headers, SYNTHETIC)
        .await
        .ok()?;
    if client.status() != 200 {
        return None;
    }
    let mut body = Vec::new();
    while let Some(bytes) = client.chunk().await.ok()? {
        body.extend(bytes)
    }
    let result: Value = serde_json::from_slice(&body).ok()?;
    result["usage"]["prompt_tokens"].as_u64()?;
    result["usage"]["completion_tokens"].as_u64()?;
    let choice = &result["choices"][0];
    let text = choice["message"]["content"].as_str()?;
    (choice["finish_reason"] == "stop" && text.trim() == "OK").then_some(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), &'static str> {
    if !std::env::args().skip(1).eq([
        "--authorize-openai",
        "--approve-synthetic-ok",
        "--cap-usd=0.01",
    ]) {
        return Err("explicit authorization, synthetic approval and cap required");
    }
    let date = Command::new("date")
        .args(["-u", "+%F"])
        .output()
        .map_err(|_| "clock unavailable")?;
    let sheet: Value = serde_json::from_str(PRICES).map_err(|_| "invalid rates")?;
    let today = std::str::from_utf8(&date.stdout)
        .map_err(|_| "clock unavailable")?
        .trim();
    if !date.status.success()
        || today.len() != 10
        || sheet["synthetic"] != false
        || sheet["read_on"] != today
    {
        return Err("require rates reviewed today (UTC)");
    }
    if std::env::var_os("OPENAI_API_KEY").is_none_or(|key| key.is_empty()) {
        return Err("provider credential required");
    }
    let config = InstallationConfig::from_yaml(CONFIG.as_bytes()).map_err(|_| "invalid config")?;
    let route = gateway::Route::open(
        CHAT_PATH,
        config,
        Path::new(".zipthink/live-compat"),
        PRICES,
        "openai-api",
        environment_lookup(),
    )
    .await;
    let result = check(&route).await;
    route.close().await;
    result.ok_or("live check failed")?;
    println!("Live Chat smoke check passed. No matrix change.");
    Ok(())
}
