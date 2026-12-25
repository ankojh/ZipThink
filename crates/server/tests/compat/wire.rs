use super::gateway::Route;
use serde_json::{Value, json};
use std::sync::Arc;
use zipthink_core::InstallationConfig;
use zipthink_fixtures::{DispatchState, MockServer, RecordedRequest, Script};
use zipthink_server::{MESSAGES_PATH, SystemClock};
use zipthink_test_support::{LoopbackClient, within};

pub const ANTHROPIC_VERSION: &str = "2023-06-01";

#[derive(Clone)]
pub struct Turn {
    pub request: String,
    pub answer: String,
    pub status: u16,
    pub stream: bool,
    pub cancel: bool,
}
impl Turn {
    pub fn whole(request: String, answer: String) -> Self {
        Self {
            request,
            answer,
            status: 200,
            stream: false,
            cancel: false,
        }
    }
    fn kind(&self) -> &'static str {
        if self.stream {
            "text/event-stream"
        } else {
            "application/json"
        }
    }
}

#[derive(Clone)]
pub struct Exchange {
    request: RecordedRequest,
    status: u16,
    body: Vec<u8>,
    headers: Vec<Option<String>>,
    state: DispatchState,
}

async fn run(path: &str, turns: &[Turn], proxy: bool) -> Vec<Exchange> {
    let steps: Vec<_> = turns
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let mut chunks: Vec<_> = if t.stream {
                t.answer
                    .split_inclusive("\n\n")
                    .map(|part| json!({"text":part}))
                    .collect()
            } else {
                vec![json!({"text":t.answer})]
            };
            if t.cancel {
                chunks.push(json!({"delay_ms":30000,"text":"data: [DONE]\n\n"}));
            }
            let request_id = if path == MESSAGES_PATH {
                "request-id"
            } else {
                "x-request-id"
            };
            let mut headers =
                json!({"content-type":t.kind(), (request_id):format!("req_step_{i}")});
            if t.status >= 400 {
                headers["retry-after"] = json!("5");
            }
            json!({"id":format!("step{i}"),"method":"POST","path":path,
            "response":{"status":t.status,"headers":headers,"chunks":chunks}})
        })
        .collect();
    let scenario = json!({"version":1,"name":"compat","steps":steps});
    let script = Script::new(serde_json::from_value(scenario).unwrap()).unwrap();
    script.record_requests();
    let upstream = MockServer::bind(
        script.clone(),
        Arc::new(SystemClock::default()),
        "127.0.0.1:0".parse().unwrap(),
    )
    .await
    .unwrap();
    let address = upstream.addr().to_string();
    let dir = tempfile::tempdir().unwrap();
    let route = if proxy {
        // Exercise both streaming policies. The cancellation probe must
        // receive a prefix while the provider is still waiting.
        let streaming = if turns.iter().any(|t| t.cancel) {
            "preserve"
        } else {
            "buffered"
        };
        let yaml = format!(
            r#"version: 1
project: prj_compat
selected: target
openai: target
spending: {{project_limit_usd: "3"}}
connections:
  - alias: target
    provider: mock
    base_url: "http://{address}"
    auth: {{kind: none}}
    models: [mock-small, mock-small-2026-01-01]
    allow_stored_responses: true
policy:
  version: 1
  mode: observe
  output: {{streaming: {streaming}}}
  limits: {{deadline_ms: 30000, max_spend_usd: "3"}}
  privacy: {{allowed_connections: [target]}}
"#
        );
        let config = InstallationConfig::from_yaml(yaml.as_bytes()).unwrap();
        Some(
            Route::open(
                path,
                config,
                &dir.path().join("data"),
                include_str!("../../../../config/prices/synthetic.json"),
                "mock",
                Arc::new(|_| None),
            )
            .await,
        )
    } else {
        None
    };
    let mut out = Vec::new();
    for (i, t) in turns.iter().enumerate() {
        let mut headers = vec![
            ("content-type", "application/json"),
            ("accept-encoding", "identity"),
            ("accept", "*/*"),
        ];
        if path == MESSAGES_PATH {
            headers.push(("anthropic-version", ANTHROPIC_VERSION));
        }
        let addr = if let Some(r) = &route {
            headers.push(("authorization", &r.bearer));
            &r.addr
        } else {
            &address
        };
        SENDS.set(SENDS.get() + 1);
        let mut client =
            LoopbackClient::send_with(addr, "POST", path, &headers, t.request.as_bytes())
                .await
                .unwrap();
        assert_eq!(client.status(), t.status, "response.status {path} {i}");
        assert!(
            client.header("content-type") == Some(t.kind()),
            "response.headers.content-type"
        );
        let headers = ["content-type", "request-id", "x-request-id", "retry-after"]
            .map(|k| client.header(k).map(String::from))
            .to_vec();
        let status = client.status();
        let mut body = Vec::new();
        while let Some(chunk) = client.chunk().await.unwrap() {
            body.extend(chunk);
            if t.cancel && body.len() >= t.answer.len() {
                break;
            }
        }
        drop(client);
        while script.records()[i].state == DispatchState::Open {
            tokio::task::yield_now().await
        }
        let state = script.records()[i].state;
        assert_eq!(
            state,
            if t.cancel {
                DispatchState::Cancelled
            } else {
                DispatchState::Completed
            }
        );
        let mut request = script.requests()[i].clone();
        request
            .headers
            .retain(|(k, _)| !matches!(k.as_str(), "host"));
        request.headers.sort();
        out.push(Exchange {
            request,
            status,
            body,
            headers,
            state,
        });
    }
    if let Some(r) = route {
        r.close().await
    }
    script.check_finished().unwrap();
    assert_eq!(script.sends() as usize, turns.len());
    out
}

fn compare(a: &Exchange, b: &Exchange) -> Result<(), &'static str> {
    if a.request.method != b.request.method || a.request.path != b.request.path {
        return Err("request.route");
    }
    if a.request.headers != b.request.headers {
        return Err("request.headers");
    }
    if a.request.body != b.request.body {
        return Err("request.body");
    }
    if a.status != b.status {
        return Err("response.status");
    }
    if a.headers != b.headers {
        return Err("response.headers");
    }
    if a.body != b.body {
        return Err("response.body");
    }
    if a.state != b.state {
        return Err("response.cancellation");
    }
    Ok(())
}

pub async fn paired(path: &str, turns: &[Turn]) -> Vec<Exchange> {
    let direct = within(run(path, turns, false)).await;
    let gateway = within(run(path, turns, true)).await;
    // Whole-body equality covers item IDs, tool payloads, event order,
    // terminal markers, final usage and provider error classes, regardless
    // of how HTTP split the body into frames.
    assert_eq!(gateway.len(), turns.len());
    assert_eq!(direct.len(), turns.len());
    for ((a, b), t) in direct.iter().zip(&gateway).zip(turns) {
        compare(a, b).unwrap();
        assert!(a.request.body == t.request.as_bytes(), "request.body");
        assert!(a.body == t.answer.as_bytes(), "response.body");
    }
    gateway
}

fn check_mutations(tool: &Exchange, stream: &Exchange) {
    let original = &tool.request.body;
    let index = original.windows(5).position(|b| b == b"a.txt").unwrap();
    let mut altered = tool.clone();
    altered.request.body[index] = b'b';
    assert_eq!(compare(tool, &altered), Err("request.body"));
    let mut cut = stream.clone();
    cut.body.truncate(cut.body.len() - "data: [DONE]\n\n".len());
    assert_eq!(compare(stream, &cut), Err("response.body"));
}

pub async fn probes() {
    let tool = super::case("mock-tool-loop").unwrap();
    let tools = paired(MESSAGES_PATH, &[tool.turn]).await;
    use zipthink_server::{CHAT_PATH, RESPONSES_PATH};
    let schema = Turn::whole(
        include_str!("../../../../fixtures/openai/chat/request.json").into(),
        include_str!("../../../../fixtures/openai/chat/response.json").into(),
    );
    let stream = Turn {
        request:
            r#"{"model":"mock-small","stream":true,"max_completion_tokens":64,"n":2,"messages":[]}"#
                .into(),
        answer: include_str!("../../../../fixtures/openai/chat/tools.sse").into(),
        stream: true,
        status: 200,
        cancel: false,
    };
    let cancel = Turn {
        answer: stream.answer.split_once("\n\n").unwrap().0.to_owned() + "\n\n",
        cancel: true,
        ..stream.clone()
    };
    // A stream without the usage event must remain byte-identical.
    let omitted = Turn {
        answer: stream
            .answer
            .lines()
            .filter(|line| !line.contains("usage"))
            .map(|line| format!("{line}\n"))
            .collect(),
        ..stream.clone()
    };
    let chat = paired(CHAT_PATH, &[schema, stream, omitted]).await;
    paired(CHAT_PATH, &[cancel]).await;
    check_mutations(&tools[0], &chat[1]);
    let first = Turn {
        request: include_str!("../../../../fixtures/openai/responses/turn1.json").into(),
        answer: include_str!("../../../../fixtures/openai/responses/turn1.sse").into(),
        stream: true,
        status: 200,
        cancel: false,
    };
    let next = Turn::whole(
        include_str!("../../../../fixtures/openai/responses/turn2.json").into(),
        include_str!("../../../../fixtures/openai/responses/turn2-response.json").into(),
    );
    paired(RESPONSES_PATH, &[first, next]).await;
    let mut request: Value =
        serde_json::from_str(include_str!("../../../../fixtures/anthropic/request.json")).unwrap();
    request["messages"][1]["content"][0]["type"] = json!("future_block");
    let error = Turn {
        request: request.to_string(),
        answer:
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"synthetic"}}"#
                .into(),
        status: 400,
        stream: false,
        cancel: false,
    };
    request["stream"] = json!(true);
    let events = Turn {
        request: request.to_string(),
        answer: include_str!("../../../../fixtures/anthropic/sse/message.sse").into(),
        status: 200,
        stream: true,
        cancel: false,
    };
    paired(MESSAGES_PATH, &[error, events]).await;
}

// Each current-thread test owns its counter, including both control and proxy.
thread_local! {static SENDS:std::cell::Cell<usize>=const {std::cell::Cell::new(0)};}
pub fn sends() -> usize {
    SENDS.get()
}
