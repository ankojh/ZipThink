//! `zipthink init` and `zipthink doctor --offline`.

use std::{
    fs,
    net::TcpListener,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::{Command, Output},
};

use serde_json::{Value, json};
use zipthink_core::{InstallationConfig, builtin_registry, config};

const MARKER: &str = "sk-MARKER-4f9c2b";

fn run(args: &[&str], config: &Path, key: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zipthink"));
    command
        .args(args)
        .arg("--config")
        .arg(config)
        .env_remove("OPENAI_API_KEY");
    if let Some(key) = key {
        command.env("OPENAI_API_KEY", key);
    }
    command.output().unwrap()
}

fn report(config: &Path, key: Option<&str>) -> (Option<i32>, Value) {
    let out = run(&["doctor", "--offline", "--json"], config, key);
    (
        out.status.code(),
        serde_json::from_slice(&out.stdout).unwrap(),
    )
}

fn check<'a>(report: &'a Value, name: &str) -> (&'a str, &'a str) {
    let checks = report["checks"].as_array().unwrap();
    let check = checks.iter().find(|c| c["name"] == name).unwrap();
    (
        check["status"].as_str().unwrap(),
        check["code"].as_str().unwrap(),
    )
}

/// The example settings on a free port, with `from` replaced by `to`.
fn write(path: &Path, edits: &[(&str, &str)]) {
    let mut text = config::EXAMPLE_CONFIG.replace("127.0.0.1:8787", "127.0.0.1:0");
    for (from, to) in edits {
        assert!(text.contains(from), "the example lacks {from:?}");
        text = text.replacen(from, to, 1);
    }
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn test_a06_1() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("project/config.yaml");
    let first = run(&["init"], &path, None);
    assert_eq!(first.status.code(), Some(0));
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(path.parent().unwrap()), 0o700);

    let mut edited = fs::read(&path).unwrap();
    edited.extend(b"# mine\n");
    fs::write(&path, &edited).unwrap();
    let second = run(&["init"], &path, None);
    assert_eq!(second.status.code(), Some(0));
    let said = String::from_utf8(second.stdout).unwrap();
    assert_eq!(said, format!("exists {} (unchanged)\n", path.display()));
    assert_eq!(fs::read(&path).unwrap(), edited);
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);

    let link = root.path().join("link.yaml");
    symlink(&path, &link).unwrap();
    assert_eq!(run(&["init"], &link, None).status.code(), Some(2));
    assert_eq!(
        InstallationConfig::load(&link).unwrap_err().reason,
        "symlink"
    );

    let locked = root.path().join("locked");
    fs::create_dir(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();
    let failed = run(&["init"], &locked.join("config.yaml"), None);
    assert_eq!(failed.status.code(), Some(1));
    assert_eq!(fs::read_dir(&locked).unwrap().count(), 0);
}

#[test]
fn test_a06_2() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.yaml");
    write(&path, &[]);

    for (key, status) in [
        (None, "missing"),
        (Some(""), "missing"),
        (Some(MARKER), "present_unverified"),
    ] {
        let (code, report) = report(&path, key);
        assert_eq!(code, Some(0), "the mock stays usable");
        assert_eq!(check(&report, "connections.codex.credential").0, status);
        assert_eq!(report["connections"][1]["env_name"], "OPENAI_API_KEY");
    }
    // Neither the value, a part of it nor its length reaches either stream.
    for args in [
        &["doctor", "--offline"][..],
        &["doctor", "--offline", "--json"],
    ] {
        let short = run(args, &path, Some("x"));
        let long = run(args, &path, Some(MARKER));
        assert_eq!(short.stdout, long.stdout);
        for stream in [long.stdout, long.stderr] {
            assert!(!String::from_utf8(stream).unwrap().contains("MARKER"));
        }
    }

    // The lookup is asked only for configured names, never for unsupported auth.
    let registry = builtin_registry().unwrap();
    let text = config::EXAMPLE_CONFIG.replace("kind: bearer", "kind: subscription_token");
    let unsupported = InstallationConfig::from_yaml(text.as_bytes()).unwrap();
    let rows = unsupported.readiness(&registry, &|name| panic!("looked up {name}"));
    assert_eq!(json!(rows[1].status), "unsupported");
    assert!(!rows[1].usable() && rows[0].usable());

    // A pasted key is rejected by field, not repeated.
    write(&path, &[("env: OPENAI_API_KEY", &format!("env: {MARKER}"))]);
    let out = run(&["doctor", "--offline", "--json"], &path, None);
    assert_eq!(out.status.code(), Some(2));
    let said = String::from_utf8(out.stdout).unwrap();
    assert!(said.contains("connections[1].auth.env") && !said.contains("MARKER"));

    // Everything committed is compiled in.
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let count = |dir: &str| {
        fs::read_dir(repository.join(dir))
            .unwrap()
            .filter(|e| e.as_ref().unwrap().path().extension() == Some("json".as_ref()))
            .count()
    };
    assert_eq!(
        config::CAPABILITY_DOCUMENTS.len(),
        count("config/capabilities") + count("config/capabilities/fixtures")
    );
    // A scenario is any file there with steps; the price data has none.
    for entry in fs::read_dir(repository.join("fixtures/provider/v1")).unwrap() {
        let path = entry.unwrap().path();
        let file: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        if file.get("steps").is_some() {
            let name = path.file_stem().unwrap().to_str().unwrap();
            zipthink_fixtures::Scenario::builtin(name).unwrap().unwrap();
        }
    }
}

#[test]
fn test_a06_3() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.yaml");
    // Both providers point at a listener that must never be reached.
    let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
    upstream.set_nonblocking(true).unwrap();
    let address = upstream.local_addr().unwrap();
    let mock = format!("provider: mock\n    base_url: http://{address}");
    let live = format!("https://{address}");
    let edits = [
        ("provider: mock", mock.as_str()),
        ("https://api.openai.com", live.as_str()),
    ];

    write(&path, &edits);
    let (code, usable) = report(&path, None);
    assert_eq!((code, &usable["ready"]), (Some(0), &json!(true)));
    assert_eq!(usable["selected"], "mock");
    assert_eq!(check(&usable, "connections.mock.models").0, "warning");

    let selected = [edits[0], edits[1], ("selected: mock", "selected: codex")];
    write(&path, &selected);
    let out = run(&["doctor", "--offline"], &path, None);
    assert_eq!(out.status.code(), Some(3));
    let said = String::from_utf8(out.stdout).unwrap();
    assert!(said.contains("OPENAI_API_KEY") && said.contains("variable_missing"));
    // A key alone grants nothing.
    let (code, ungranted) = report(&path, Some(MARKER));
    assert_eq!(code, Some(3));
    assert_eq!(
        check(&ungranted, "connections.codex.policy").1,
        "not_allowed_by_policy"
    );

    for (from, to, field) in [
        ("version: 1", "version: [", "$"),
        ("mode: observe", "mode: sk-MARKER", "policy.mode"),
        ("127.0.0.1:0", "0.0.0.0:0", "server.listen"),
    ] {
        write(&path, &[(from, to)]);
        let (code, invalid) = report(&path, None);
        assert_eq!((code, &invalid["ready"]), (Some(2), &json!(false)));
        assert_eq!(invalid["checks"][0]["field"], field);
        assert!(!invalid.to_string().contains("MARKER"));
    }
    assert!(upstream.accept().is_err(), "nothing was sent upstream");
}

/// The offline check of a local profile: the model file, and nothing asked of
/// the runtime.
#[test]
fn test_i08_1() {
    let root = tempfile::tempdir().unwrap();
    let (path, model) = (
        root.path().join("config.yaml"),
        root.path().join("model.gguf"),
    );
    let runtime = TcpListener::bind("127.0.0.1:0").unwrap();
    runtime.set_nonblocking(true).unwrap();
    // The SHA-256 of `approved weights`.
    let yaml = format!(
        r#"
version: 1
project: prj_test
selected: laptop
connections:
  - alias: laptop
    provider: local
    base_url: "http://{address}"
    auth: {{kind: none}}
    models: [small]
    local:
      runtime_build: b1
      model_file: "{model}"
      model_digest: "sha256:f4a1176dd9892227eeca6e4ba005fde9443f89d253475bd76457b849537d87c0"
      context_limit: 4096
policy:
  version: 1
  mode: observe
"#,
        address = runtime.local_addr().unwrap(),
        model = model.display()
    );
    fs::write(&path, yaml).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

    let (_, missing) = report(&path, None);
    let file = "connections.laptop.model_file";
    assert_eq!(check(&missing, file), ("failed", "model_file_missing"));
    assert_eq!(missing["ready"], false);
    assert!(!model.exists(), "nothing fetches a model");

    fs::write(&model, "approved weights").unwrap();
    let (_, found) = report(&path, None);
    assert_eq!(check(&found, file), ("ok", "digest_approved"));
    let unasked = check(&found, "connections.laptop.runtime");
    assert_eq!(unasked, ("warning", "unverified"));
    assert!(runtime.accept().is_err(), "doctor opened a connection");
}

#[test]
fn doctor_reports_claude_and_codex_clis_without_failing_when_missing() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.yaml");
    write(&path, &[]);

    // Missing both CLIs is informational: ready stays true and exit code is 0.
    let missing_out = Command::new(env!("CARGO_BIN_EXE_zipthink"))
        .args(["doctor", "--offline", "--json", "--config"])
        .arg(&path)
        .env("PATH", root.path())
        .env_remove("ZIPTHINK_CLAUDE_BIN")
        .env_remove("ZIPTHINK_CODEX_BIN")
        .output()
        .unwrap();
    assert_eq!(missing_out.status.code(), Some(0));
    let missing: Value = serde_json::from_slice(&missing_out.stdout).unwrap();
    assert_eq!(missing["ready"], true);
    assert_eq!(check(&missing, "accounts.claude"), ("missing", "not_found"));
    assert_eq!(check(&missing, "accounts.codex"), ("missing", "not_found"));
    assert_eq!(
        missing["clis"][0],
        json!({"name": "claude", "found": false})
    );
    assert_eq!(missing["clis"][1], json!({"name": "codex", "found": false}));

    // Found CLIs report their versions in both JSON and text output.
    let fake_claude = root.path().join("claude");
    let fake_codex = root.path().join("codex");
    fs::write(&fake_claude, "#!/bin/sh\necho '2.1.0 (Claude Code)'\n").unwrap();
    fs::write(&fake_codex, "#!/bin/sh\necho 'codex-cli 0.180.0'\n").unwrap();
    fs::set_permissions(&fake_claude, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&fake_codex, fs::Permissions::from_mode(0o755)).unwrap();

    let found_json = Command::new(env!("CARGO_BIN_EXE_zipthink"))
        .args(["doctor", "--offline", "--json", "--config"])
        .arg(&path)
        .env("PATH", root.path())
        .env_remove("ZIPTHINK_CLAUDE_BIN")
        .env_remove("ZIPTHINK_CODEX_BIN")
        .output()
        .unwrap();
    assert_eq!(found_json.status.code(), Some(0));
    let found: Value = serde_json::from_slice(&found_json.stdout).unwrap();
    assert_eq!(check(&found, "accounts.claude"), ("ok", "found"));
    assert_eq!(check(&found, "accounts.codex"), ("ok", "found"));
    assert_eq!(
        found["clis"][0],
        json!({"name": "claude", "found": true, "version": "2.1.0 (Claude Code)"})
    );
    assert_eq!(
        found["clis"][1],
        json!({"name": "codex", "found": true, "version": "codex-cli 0.180.0"})
    );

    let found_text = Command::new(env!("CARGO_BIN_EXE_zipthink"))
        .args(["doctor", "--offline", "--config"])
        .arg(&path)
        .env("PATH", root.path())
        .env_remove("ZIPTHINK_CLAUDE_BIN")
        .env_remove("ZIPTHINK_CODEX_BIN")
        .output()
        .unwrap();
    assert_eq!(found_text.status.code(), Some(0));
    let text = String::from_utf8(found_text.stdout).unwrap();
    assert!(
        text.contains("cli claude: found (2.1.0 (Claude Code))"),
        "{text}"
    );
    assert!(
        text.contains("cli codex: found (codex-cli 0.180.0)"),
        "{text}"
    );
}
