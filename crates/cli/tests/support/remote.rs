//! Remote mode: the loopback identity provider of the server's tests, a
//! signed-in browser and a native call with a service token.

use std::{
    fs,
    io::{BufRead, BufReader},
    path::Path,
    process::{Child, Command, Stdio},
};

use serde_json::{Value, json};
use zipthink_test_support::{LoopbackClient, within};

use super::{read, request};

pub const ORIGIN: &str = "https://workspace.invalid";
/// 2100-01-01: a membership that does not end during the test.
pub const LATER: i64 = 4_102_444_800;

/// The loopback identity provider of the server's remote tests.
struct Issuer(Child);

impl Drop for Issuer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub struct Remote {
    _issuer: Issuer,
    pub env: Vec<(String, String)>,
    pub pin: String,
}

pub fn issuer(directory: &Path) -> Remote {
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../server/tests/remote/issuer.mjs"
    );
    let mut child = Command::new("node")
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let issuer = Issuer(child);
    let line = BufReader::new(stdout).lines().next().unwrap().unwrap();
    let info: Value = serde_json::from_str(&line).unwrap();
    let ca = directory.join("issuer.pem");
    fs::write(&ca, info["cert"].as_str().unwrap()).unwrap();
    let pin = "5a".repeat(32);
    let env = [
        ("ZIPTHINK_REMOTE", "1"),
        ("ZIPTHINK_PUBLIC_ORIGIN", ORIGIN),
        ("ZIPTHINK_OIDC_ISSUER", info["issuer"].as_str().unwrap()),
        ("ZIPTHINK_OIDC_CLIENT", "workspace"),
        ("ZIPTHINK_OIDC_CA", ca.to_str().unwrap()),
        ("ZIPTHINK_ADMIN_SUBJECT", "owner"),
        ("ZIPTHINK_TERMINATOR_PIN", &pin),
        ("ZIPTHINK_CAPTURE_KEY", &"7a".repeat(32)),
    ];
    Remote {
        _issuer: issuer,
        env: env.map(|(k, v)| (k.to_owned(), v.to_owned())).into(),
        pin,
    }
}

/// A browser signed in through the identity provider.
pub struct Session<'a> {
    addr: String,
    pin: &'a str,
    cookie: String,
}

impl<'a> Session<'a> {
    pub async fn call(
        addr: &str,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> LoopbackClient {
        let send = LoopbackClient::send_with(addr, method, path, headers, body.as_bytes());
        within(send).await.unwrap()
    }

    pub async fn sign_in(addr: &str, pin: &'a str) -> Self {
        Self::sign_in_as(addr, pin, "owner").await
    }

    pub async fn sign_in_as(addr: &str, pin: &'a str, subject: &str) -> Self {
        let edge = [
            ("host", "workspace.invalid"),
            ("x-zipthink-terminator", pin),
        ];
        let start = Self::call(addr, "GET", "/zipthink/v1/oidc/login", &edge, "").await;
        let location = start.header("location").unwrap();
        let argument = |name: &str| {
            let (_, query) = location.split_once('?').unwrap();
            let pair = query.split('&').filter_map(|p| p.split_once('='));
            let mut found = pair.filter(|(n, _)| *n == name);
            found.next().unwrap().1.to_owned()
        };
        let cookie = start.header("set-cookie").unwrap();
        let cookie = cookie.split(';').next().unwrap().to_owned();
        let path = format!(
            "/zipthink/v1/oidc/callback?state={}&code=valid.{}.{subject}",
            argument("state"),
            argument("nonce")
        );
        let headers = [edge[0], edge[1], ("cookie", cookie.as_str())];
        let done = Self::call(addr, "GET", &path, &headers, "").await;
        assert_eq!(done.status(), 303, "sign in");
        let cookie = done.header("set-cookie").unwrap();
        Self {
            addr: addr.to_owned(),
            pin,
            cookie: cookie.split(';').next().unwrap().to_owned(),
        }
    }

    pub async fn send(
        &self,
        method: &str,
        path: &str,
        extra: &[(&str, &str)],
        body: &str,
    ) -> (u16, Value) {
        let mut headers = vec![
            ("host", "workspace.invalid"),
            ("x-zipthink-terminator", self.pin),
            ("cookie", self.cookie.as_str()),
        ];
        headers.extend_from_slice(extra);
        let path = format!("/zipthink/v1{path}");
        let mut client = Self::call(&self.addr, method, &path, &headers, body).await;
        let reply = within(read(&mut client)).await;
        let value = serde_json::from_str(&reply.body).unwrap_or(Value::Null);
        (reply.status, value)
    }

    pub async fn write(&self, method: &str, path: &str, body: &str) -> (u16, Value) {
        let (status, session) = self.send("GET", "/session", &[], "").await;
        assert_eq!(status, 200);
        let headers = [
            ("origin", ORIGIN),
            ("x-zipthink-csrf", session["csrf_token"].as_str().unwrap()),
            ("content-type", "application/json"),
        ];
        self.send(method, path, &headers, body).await
    }

    /// Sets a membership or, for `service`, rotates a token.
    pub async fn access(&self, subject: &str, service: bool, content: bool) -> Value {
        let role = if service { "operator" } else { "admin" };
        self.change(subject, service, role, content, LATER).await
    }

    pub async fn change(
        &self,
        subject: &str,
        service: bool,
        role: &str,
        content: bool,
        expires: i64,
    ) -> Value {
        let change = json!({"subject": subject, "service": service, "role": role,
            "content": content, "expires": expires});
        let (status, answer) = self.write("POST", "/access", &change.to_string()).await;
        assert_eq!(status, 200, "access change for {subject}");
        answer
    }

    /// The captured request of a trace.
    pub async fn content(&self, trace: &str) -> (u16, String) {
        let path = format!("/traces/{trace}/content?stage=request");
        let (status, page) = self.send("GET", &path, &[], "").await;
        (status, page["text"].as_str().unwrap_or_default().to_owned())
    }
}

/// A native call with a service token: its status and trace.
pub async fn call(addr: &str, pin: &str, token: &str, text: &str) -> (u16, String) {
    send_body(addr, pin, token, &request(text, false)).await
}

/// A native call with this body.
pub async fn send_body(addr: &str, pin: &str, token: &str, body: &str) -> (u16, String) {
    let bearer = format!("Bearer {token}");
    let headers = [
        ("host", "workspace.invalid"),
        ("x-zipthink-terminator", pin),
        ("authorization", bearer.as_str()),
        ("content-type", "application/json"),
        ("anthropic-version", "2023-06-01"),
    ];
    let mut client = Session::call(addr, "POST", "/v1/messages", &headers, body).await;
    within(read(&mut client)).await;
    let trace = client.header("x-zipthink-trace-id").unwrap_or_default();
    (client.status(), trace.to_owned())
}
