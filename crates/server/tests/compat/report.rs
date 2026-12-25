use super::{CASES, CLIENT, TEST, case, paired, root};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fmt::Write, fs, process::Command};
use zipthink_core::capability::CapabilityKey;

const REPORT: &str = "examples/clients/evidence.json";
const MATRIX: &str = "docs/client-compatibility.md";
const COMMAND: &str = "cargo test --locked --workspace test_i07_3";

fn hex(hash: Sha256) -> String {
    let mut out = String::new();
    for byte in hash.finalize() {
        write!(out, "{byte:02x}").unwrap();
    }
    out
}
fn digest(files: &[&str]) -> Option<String> {
    let mut hash = Sha256::new();
    for file in files {
        let bytes = fs::read(root().join(file)).ok()?;
        hash.update(file);
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
    }
    Some(hex(hash))
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pin {
    pub key: CapabilityKey,
    fixture: String,
    path: String,
    pub fixture_digest: String,
    source: String,
    delivery: String,
    state: String,
    test_name: String,
    pub mode: String,
    client_version: String,
    client_revision: String,
    pub adapter_revision: String,
    dependencies: String,
    pub test_path: String,
    pub test_revision: String,
}

impl Pin {
    pub fn current(id: &str) -> Option<Self> {
        let c = case(id)?;
        let mut fixture = Sha256::new();
        fixture.update(digest(&[&c.path])?);
        fixture.update(c.turn.answer.as_bytes());
        let mut adapter = vec![
            "crates/engine/src/messages.rs",
            "crates/engine/src/dialect.rs",
            "crates/engine/src/relay.rs",
            "crates/providers/src/credentials.rs",
            "crates/providers/src/transport.rs",
            "crates/providers/src/sse.rs",
            "crates/server/src/auth.rs",
            "crates/server/src/router.rs",
            "crates/server/src/messages.rs",
            "crates/core/src/envelope.rs",
            "crates/core/src/capability.rs",
            "crates/core/src/capability/features.rs",
        ];
        match c.key.endpoint.as_str() {
            super::MESSAGES_PATH => adapter.extend([
                "crates/providers/src/anthropic/messages.rs",
                "crates/providers/src/anthropic/stream.rs",
                "crates/providers/src/anthropic/blocks.rs",
            ]),
            super::CHAT_PATH => adapter.extend([
                "crates/server/src/chat.rs",
                "crates/engine/src/chat.rs",
                "crates/providers/src/openai/chat.rs",
            ]),
            super::RESPONSES_PATH => adapter.extend([
                "crates/server/src/responses.rs",
                "crates/engine/src/responses.rs",
                "crates/providers/src/openai/responses.rs",
                "crates/store/src/responses.rs",
            ]),
            _ => return None,
        }
        let client = fs::read_to_string(root().join("crates/test-support/Cargo.toml")).ok()?;
        if !client.contains("hyper = { version = \"=1.13.1\"") {
            return None;
        }
        Some(Self {
            key: c.key,
            fixture: c.fixture,
            path: c.path,
            fixture_digest: hex(fixture),
            source: "mock".into(),
            delivery: "whole JSON".into(),
            state: "single request".into(),
            test_name: "test_i07_3".into(),
            mode: "native_only".into(),
            client_version: CLIENT.into(),
            client_revision: digest(&[
                "crates/test-support/src/offline.rs",
                "crates/test-support/Cargo.toml",
            ])?,
            adapter_revision: digest(&adapter)?,
            dependencies: digest(&[
                "Cargo.lock",
                "config/capabilities/mock.json",
                "crates/fixtures/src/script.rs",
                "crates/fixtures/src/server.rs",
                "config/prices/synthetic.json",
            ])?,
            test_path: TEST.into(),
            test_revision: digest(&[
                TEST,
                "crates/server/tests/compat/wire.rs",
                "crates/server/tests/compat/report.rs",
                "crates/server/examples/compat/gateway.rs",
            ])?,
        })
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub pin: Pin,
    result: String,
}

pub async fn certify(pin: &Pin) -> Option<Evidence> {
    if &Pin::current(&pin.fixture)? != pin {
        return None;
    }
    let c = case(&pin.fixture)?;
    paired(&pin.key.endpoint, &[c.turn]).await;
    // Refuse a revision that changed while the sockets were active.
    if &Pin::current(&pin.fixture)? != pin {
        return None;
    }
    Some(Evidence {
        pin: pin.clone(),
        result: "pass".into(),
    })
}

pub fn render(current: &[Pin], reports: &[Evidence], day: &str) -> String {
    let mut out = format!(
        "# Tested clients\n\nMock results for {CLIENT} on {day} UTC. Local runtime and live providers are unverified.\n\nOnly the linked single-request examples are certified. Other combinations are unsupported. Observe mode preserves the original request. No edits are certified.\n\n| Provider | Endpoint | API | Model revision | Features | Delivery | Adapter¹ | Mock evidence |\n|---|---|---|---|---|---|---|---|\n"
    );
    for pin in current {
        let k = &pin.key;
        let features = k
            .features
            .iter()
            .map(|f| f.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let valid = reports
            .iter()
            .filter(|r| r.pin.fixture == pin.fixture)
            .collect::<Vec<_>>();
        let status = match valid.as_slice() {
            [r] if r.result == "pass"
                && &r.pin == pin
                && Pin::current(&pin.fixture).as_ref() == Some(pin) =>
            {
                format!(
                    "[{}](../{}) · [{}](../{REPORT})",
                    pin.fixture, pin.path, pin.mode
                )
            }
            _ => "unsupported (missing, conflicting or stale evidence)".into(),
        };
        writeln!(
            out,
            "| {} | `{}` | {} | {} | {} | {} | `{}` | {} |",
            k.provider,
            k.endpoint,
            k.api_version,
            k.model,
            features,
            pin.delivery,
            &pin.adapter_revision[..12],
            status
        )
        .unwrap();
    }
    writeln!(out,"\n¹ Adapter SHA-256 prefix. The [report](../{REPORT}) includes full client, fixture, adapter, dependency and test digests.\n\nRun all linked client examples through the [paired test](../{TEST}) from the repository root.\n\n```sh\n{COMMAND}\n```").unwrap();
    out
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    date: String,
    rows: Vec<Evidence>,
}

pub async fn publish() {
    let current: Vec<_> = CASES
        .iter()
        .map(|id| Pin::current(id).expect("missing case or revision"))
        .collect();
    let mut rows = Vec::new();
    for pin in &current {
        rows.push(certify(pin).await.expect("uncertified combination"))
    }
    let report = root().join(REPORT);
    let matrix = root().join(MATRIX);
    let refresh = std::env::var("ZIPTHINK_REFRESH_COMPAT").as_deref() == Ok("1");
    let date = if refresh {
        let date = Command::new("date").args(["-u", "+%F"]).output().unwrap();
        assert!(date.status.success());
        String::from_utf8(date.stdout).unwrap().trim().to_owned()
    } else {
        let saved: Report = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
        let checked = render(&current, &saved.rows, &saved.date);
        assert!(
            !checked.contains("unsupported ("),
            "missing, conflicting or stale client evidence"
        );
        saved.date
    };
    assert!(date.len() == 10 && date.bytes().all(|b| b.is_ascii_digit() || b == b'-'));
    let output = render(&current, &rows, &date);
    assert_eq!(output, render(&current, &rows, &date));
    assert!(!output.contains("unsupported ("));
    assert!(digest(&["crates/server/tests/compat/missing.rs"]).is_none());
    let mut stale = rows.clone();
    stale[0].pin.adapter_revision = "old".into();
    let downgraded = render(&current, &stale, &date);
    assert_eq!(downgraded.matches("native_only").count(), rows.len() - 1);
    assert!(downgraded.contains("live providers are unverified"));
    stale[0].pin.mode = "input_edit".into();
    assert!(!render(&current, &stale, &date).contains("input_edit"));
    let mut mislabeled = rows.clone();
    mislabeled[0].pin.source = "live".into();
    assert_eq!(render(&current, &mislabeled, &date), downgraded);
    let data = serde_json::to_string_pretty(&Report { date, rows }).unwrap() + "\n";
    if refresh {
        fs::create_dir_all(report.parent().unwrap()).unwrap();
        fs::write(&report, &data).unwrap();
        fs::write(&matrix, &output).unwrap();
    }
    assert!(
        fs::read_to_string(report).unwrap() == data,
        "stale client evidence"
    );
    assert_eq!(fs::read_to_string(matrix).unwrap(), output);
}
