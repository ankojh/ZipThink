use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use reqwest::header::HeaderMap;
use tokio::{io::AsyncReadExt, net::TcpListener};
use tokio_rustls::{TlsAcceptor, rustls};
use zipthink_core::{
    DeliveryState, ErrorCode, InstallationConfig, NativeEnvelope, Protocol, RetryClass, RunError,
    TraceId, config::DEFAULT_DATA_CLASS,
};
use zipthink_fixtures::{MockServer, Scenario, Script, SystemClock};
use zipthink_providers::{
    CancellationToken, SecretLookup, SendRequest, Transport, UpstreamResponse,
};

const BODY: &[u8] = br#"{ "model" : "mock-small", "input": [] }"#;

/// Two connections with a credential each: `second` and any hosted provider
/// use a bearer token, a mock `first` an API key.
fn config(provider: &str, first: &str, second: &str) -> InstallationConfig {
    let kind = match provider {
        "mock" => "api_key",
        _ => "bearer",
    };
    let yaml = format!(
        r#"
version: 1
project: p
selected: first
connections:
  - alias: first
    provider: {provider}
    base_url: "{first}"
    auth: {{kind: {kind}, env: FIRST_KEY}}
    models: [mock-small]
  - alias: second
    provider: {provider}
    base_url: "{second}"
    auth: {{kind: bearer, env: SECOND_KEY}}
    models: [mock-small]
    data_classes: [general, internal]
policy:
  version: 1
  privacy:
    allowed_connections: [first, second]
"#
    );
    InstallationConfig::from_yaml(yaml.as_bytes()).unwrap()
}

/// Returns a distinct sentinel for each variable and counts the calls.
fn secrets() -> (SecretLookup, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let lookup: SecretLookup = Arc::new(move |name| {
        seen.fetch_add(1, Ordering::SeqCst);
        Some(format!("sentinel-{name}").into())
    });
    (lookup, calls)
}

fn transport(config: &InstallationConfig, alias: &str, lookup: SecretLookup) -> Transport {
    Transport::new(config.connection(alias).unwrap(), lookup).unwrap()
}

async fn send(
    transport: &Transport,
    config: &InstallationConfig,
    body: &[u8],
    headers: &HeaderMap,
    data_class: &str,
    origin: Option<&str>,
) -> Result<UpstreamResponse, RunError> {
    let native = NativeEnvelope::parse(Protocol::OpenaiResponses, body.to_vec()).unwrap();
    let trace_id = TraceId::new("trc_test").unwrap();
    let request = SendRequest {
        native: &native,
        headers,
        data_class,
        origin,
        policy: config.effective_policy().policy(),
        trace_id: &trace_id,
    };
    assert!(!format!("{request:?}").contains("sentinel"));
    transport
        .send_once(request, &CancellationToken::new())
        .await
}

async fn simple(t: &Transport, c: &InstallationConfig) -> Result<UpstreamResponse, RunError> {
    send(t, c, BODY, &HeaderMap::new(), DEFAULT_DATA_CLASS, None).await
}

async fn mock(step: &str) -> (Arc<Script>, MockServer, String) {
    let scenario = format!(
        r#"{{"version":1,"name":"b02","steps":[
            {{"id":"one","method":"POST","path":"/v1/responses","required":false,{step}}}]}}"#
    );
    let scenario: Scenario = serde_json::from_str(&scenario).unwrap();
    let script = Script::new(scenario).unwrap();
    script.record_requests();
    let addr = SocketAddr::from(([127, 0, 0, 1], 0));
    let clock = Arc::new(SystemClock::default());
    let server = MockServer::bind(script.clone(), clock, addr).await.unwrap();
    let origin = format!("http://{}", server.addr());
    (script, server, origin)
}

#[tokio::test]
async fn test_b02_1() {
    let config = config(
        "openai",
        "https://api.example.test",
        "https://other.example.test:8443",
    );
    let (lookup, calls) = secrets();
    let first = transport(&config, "first", lookup.clone());
    let headers = HeaderMap::new();
    let unknown_model = br#"{"model":"mock-large","input":[]}"#;
    let general = DEFAULT_DATA_CLASS;
    for (body, class, origin, reason) in [
        (BODY, "internal", None, "data_class_not_allowed"),
        (&unknown_model[..], general, None, "model_not_allowed"),
        (
            BODY,
            general,
            Some("https://api.example.test:444"),
            "origin_mismatch",
        ),
        (
            BODY,
            general,
            Some("https://api.example.test.evil.test"),
            "origin_mismatch",
        ),
        (
            BODY,
            general,
            Some("http://api.example.test:443"),
            "origin_mismatch",
        ),
        (
            BODY,
            general,
            Some("https://api.example.test/v1/responses"),
            "origin_mismatch",
        ),
    ] {
        let error = send(&first, &config, body, &headers, class, origin)
            .await
            .unwrap_err();
        assert_eq!(error.safe().code, ErrorCode::Denied, "{reason}");
        assert_eq!(error.safe().delivery, DeliveryState::NotSent);
        assert_eq!(error.safe().fields[0].reason, reason);
    }

    let other = InstallationConfig::from_yaml(
        b"{version: 1, project: p, selected: mock, policy: {version: 1}, \
          connections: [{alias: mock, provider: mock, auth: {kind: none}}]}",
    )
    .unwrap();
    let native = NativeEnvelope::parse(Protocol::OpenaiResponses, BODY.to_vec()).unwrap();
    let trace_id = TraceId::new("trc_test").unwrap();
    let error = first
        .send_once(
            SendRequest {
                native: &native,
                headers: &headers,
                data_class: general,
                origin: None,
                // Grants no connection.
                policy: other.effective_policy().policy(),
                trace_id: &trace_id,
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.safe().fields[0].reason, "not_allowed_by_policy");
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Plain HTTP is refused for anything but a loopback mock.
    let plain = self::config("openai", "http://127.0.0.1:1", "http://example.test");
    for connection in &plain.connections {
        assert!(Transport::new(connection, lookup.clone()).is_err());
    }
}

#[tokio::test]
async fn test_b02_2() {
    let ok = r#""response":{"headers":{"retry-after":"2","set-cookie":"a=b",
        "x-ratelimit-remaining-requests":"9"},"chunks":[{"text":"{\"a\": "},{"text":"1}"}]}"#;
    let (first_script, _first, first_origin) = mock(ok).await;
    let (second_script, _second, second_origin) = mock(ok).await;
    let config = config("mock", &first_origin, &second_origin);
    let (lookup, _) = secrets();
    let first = transport(&config, "first", lookup.clone());

    let mut headers = HeaderMap::new();
    for (name, value) in [
        ("authorization", "Bearer client-key"),
        ("x-api-key", "client-key"),
        ("proxy-authorization", "client-key"),
        ("cookie", "session=1"),
        ("x-zipthink-policy", "off"),
        ("connection", "x-hop"),
        ("x-hop", "1"),
        ("host", "evil.test"),
        ("accept-encoding", "gzip"),
        ("accept", "text/event-stream"),
        ("accept", "application/json"),
    ] {
        headers.append(name, value.parse().unwrap());
    }
    let response = send(&first, &config, BODY, &headers, DEFAULT_DATA_CLASS, None)
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.request_id().unwrap().as_str(), "req_b02_0_1");
    assert_eq!(response.headers()["retry-after"], "2");
    assert!(
        response
            .headers()
            .contains_key("x-ratelimit-remaining-requests")
    );
    assert!(!response.headers().contains_key("set-cookie"));
    assert_eq!(response.read_to_end(64).await.unwrap(), br#"{"a": 1}"#);

    let sent = &first_script.requests()[0];
    assert_eq!(sent.body, BODY);
    let mut seen: Vec<_> = sent
        .headers
        .iter()
        .map(|(n, v)| format!("{n}: {}", String::from_utf8_lossy(v)))
        .collect();
    seen.sort();
    assert_eq!(
        seen,
        [
            "accept-encoding: identity".to_owned(),
            "accept: application/json".to_owned(),
            "accept: text/event-stream".to_owned(),
            "content-length: 39".to_owned(),
            "content-type: application/json".to_owned(),
            format!("host: {}", &first_origin["http://".len()..]),
            "x-api-key: sentinel-FIRST_KEY".to_owned(),
        ]
    );
    assert_eq!(second_script.sends(), 0);

    // The bearer connection sends its own token, in its own header.
    let second = transport(&config, "second", lookup);
    let response = send(&second, &config, BODY, &headers, "internal", None)
        .await
        .unwrap();
    assert!(response.read_to_end(2).await.is_err(), "size limit");
    let sent = &second_script.requests()[0];
    let header = |name| sent.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v);
    assert_eq!(
        header("authorization").unwrap(),
        b"Bearer sentinel-SECOND_KEY"
    );
    assert_eq!(header("x-api-key"), None);
    assert_eq!(first_script.sends(), 1);
}

/// A listener with a self-signed certificate that counts application bytes.
async fn untrusted_tls() -> (String, tokio::task::JoinHandle<usize>) {
    let cert = rcgen::generate_simple_self_signed(["127.0.0.1".to_owned()]).unwrap();
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der());
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let server = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.cert.der().clone()], key.into())
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("https://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut received = Vec::new();
        if let Ok(mut stream) = TlsAcceptor::from(Arc::new(server)).accept(stream).await {
            let _ = stream.read_to_end(&mut received).await;
        }
        received.len()
    });
    (origin, task)
}

fn outcome(error: &RunError) -> (DeliveryState, RetryClass, &str) {
    let safe = error.safe();
    let reason = safe.fields.first().map_or("", |f| f.reason.as_str());
    (safe.delivery, safe.retry, reason)
}

#[tokio::test]
async fn test_b02_3() {
    use DeliveryState::{Incomplete, NotSent, Unknown};
    let (target, _target_server, target_origin) = mock(r#""response":{}"#).await;
    let redirect = format!(
        r#""response":{{"status":307,"headers":{{"location":"{target_origin}/v1/responses"}}}}"#
    );
    let (redirecting, _redirect_server, redirect_origin) = mock(&redirect).await;
    let (resetting, _reset_server, reset_origin) = mock(r#""fault":"connection_loss""#).await;
    let (lookup, _) = secrets();

    let config = config("mock", &redirect_origin, &reset_origin);
    let first = transport(&config, "first", lookup.clone());
    let error = simple(&first, &config).await.unwrap_err();
    assert_eq!(
        outcome(&error),
        (Unknown, RetryClass::Never, "unexpected_redirect")
    );
    assert_eq!(error.http_status(), 502);
    assert!(!format!("{error:?}").contains("127.0.0.1"));
    let second = transport(&config, "second", lookup.clone());
    let error = simple(&second, &config).await.unwrap_err();
    assert_eq!(
        outcome(&error),
        (Unknown, RetryClass::Ambiguous, "no_response")
    );
    assert_eq!(
        (redirecting.sends(), resetting.sends(), target.sends()),
        (1, 1, 0)
    );

    // A cut inside the body, then a cancelled wait for more of it.
    let cut = r#""response":{"chunks":[{"text":"a"},{"text":"b"}],"disconnect_at":1}"#;
    let stalled = r#""response":{"chunks":[{"text":"a"},{"text":"b","delay_ms":60000}]}"#;
    let (_cut, _cut_server, cut_origin) = mock(cut).await;
    let (_stalled, _stalled_server, stalled_origin) = mock(stalled).await;
    let config = self::config("mock", &cut_origin, &stalled_origin);
    let first = transport(&config, "first", lookup.clone());
    let response = simple(&first, &config).await.unwrap();
    let error = response.read_to_end(64).await.unwrap_err();
    assert_eq!(outcome(&error), (Incomplete, RetryClass::Ambiguous, ""));
    let second = transport(&config, "second", lookup.clone());
    let native = NativeEnvelope::parse(Protocol::OpenaiResponses, BODY.to_vec()).unwrap();
    let trace_id = TraceId::new("trc_test").unwrap();
    let cancel = CancellationToken::new();
    let request = SendRequest {
        native: &native,
        headers: &HeaderMap::new(),
        data_class: DEFAULT_DATA_CLASS,
        origin: None,
        policy: config.effective_policy().policy(),
        trace_id: &trace_id,
    };
    let mut response = second.send_once(request, &cancel).await.unwrap();
    assert_eq!(response.chunk().await.unwrap().unwrap(), "a");
    let canceller = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        canceller.cancel();
    });
    let error = response.chunk().await.unwrap_err();
    assert_eq!(error.safe().code, ErrorCode::Cancelled);
    assert_eq!(error.safe().delivery, Incomplete);
    assert!(response.chunk().await.is_err(), "a failure stays failed");
    let error = second.send_once(request, &cancel).await.unwrap_err();
    assert_eq!(error.safe().delivery, NotSent);

    // Nothing listens on the first; the second has an untrusted certificate.
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_origin = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let (tls_origin, received) = untrusted_tls().await;
    let config = self::config("mock", &closed_origin, &tls_origin);
    let first = transport(&config, "first", lookup.clone());
    let error = simple(&first, &config).await.unwrap_err();
    assert_eq!(
        outcome(&error),
        (NotSent, RetryClass::Safe, "connect_failed")
    );
    let second = transport(&config, "second", lookup);
    let error = simple(&second, &config).await.unwrap_err();
    assert_eq!(outcome(&error), (NotSent, RetryClass::Never, "tls_failed"));
    assert_eq!(received.await.unwrap(), 0);

    // A missing credential opens no connection.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let config = self::config("mock", &origin, &origin);
    let missing = transport(&config, "first", Arc::new(|_| Some(Default::default())));
    let error = simple(&missing, &config).await.unwrap_err();
    assert_eq!(outcome(&error), (NotSent, RetryClass::Never, "missing"));
    let accept = tokio::time::timeout(Duration::from_millis(100), listener.accept());
    assert!(accept.await.is_err());
}
