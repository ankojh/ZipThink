//! `zipthink doctor --offline`: one typed report, rendered as text or JSON.
//! It opens no connection and sends nothing, so a local runtime stays
//! unverified: only its model file is checked.

use std::{
    ffi::OsString,
    fmt::Write as _,
    fs,
    io::{ErrorKind, Read},
    net::{SocketAddr, TcpListener},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use serde::Serialize;
use zipthink_accounts::{CLAUDE_BIN_ENV, CODEX_BIN_ENV};
use zipthink_core::{
    InstallationConfig, builtin_registry,
    config::{ConnectionReadiness, CredentialStatus},
    policy::Retention,
};
use zipthink_providers::local::check_model_file;
use zipthink_store::{KeyError, check_content_key};

const VERSION_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ok,
    Warning,
    Failed,
    Missing,
    Unsupported,
    PresentUnverified,
    Verified,
}

#[derive(Serialize)]
pub struct Check {
    name: String,
    status: Status,
    code: String,
    /// The rejected setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    field: Option<String>,
}

#[derive(Serialize)]
pub struct CliStatus {
    name: String,
    found: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
}

#[derive(Serialize)]
pub struct Report {
    /// The selected profile can be used. Other checks do not affect it.
    pub ready: bool,
    selected: Option<String>,
    config_path: String,
    connections: Vec<ConnectionReadiness>,
    clis: Vec<CliStatus>,
    checks: Vec<Check>,
    #[serde(skip)]
    pub invalid_config: bool,
}

impl Report {
    fn check(&mut self, name: impl Into<String>, status: Status, code: &str) {
        self.checks.push(Check {
            name: name.into(),
            status,
            code: code.into(),
            field: None,
        });
    }

    fn connection(&mut self, c: &ConnectionReadiness) {
        let name = |part| format!("connections.{}.{part}", c.alias);
        let (status, code) = match c.status {
            CredentialStatus::NotRequired => (Status::Ok, "not_required"),
            CredentialStatus::Missing => (Status::Missing, "variable_missing"),
            CredentialStatus::Unsupported => (Status::Unsupported, "unsupported_auth"),
            CredentialStatus::PresentUnverified => (Status::PresentUnverified, "variable_present"),
            CredentialStatus::Verified => (Status::Verified, "verified"),
        };
        self.check(name("credential"), status, code);
        for (part, problem) in [
            ("endpoint", c.endpoint_problem),
            ("policy", c.policy_problem),
        ] {
            match problem {
                Some(code) => self.check(name(part), Status::Failed, code),
                None => self.check(name(part), Status::Ok, "eligible"),
            }
        }
        match (c.model_problem, c.model_warning) {
            (Some(code), _) => self.check(name("models"), Status::Failed, code),
            (None, Some(code)) => self.check(name("models"), Status::Warning, code),
            (None, None) => self.check(name("models"), Status::Ok, "registered"),
        }
    }

    /// Reads each local model file against its digest. No runtime is asked, so
    /// none is verified. Whether the selected one, if local, passed.
    fn local_models(&mut self, config: &InstallationConfig) -> bool {
        let mut selected = true;
        for connection in &config.connections {
            let Some(profile) = &connection.local else {
                continue;
            };
            let alias = connection.alias.as_str();
            let (status, code) = match check_model_file(profile) {
                Ok(()) => (Status::Ok, "digest_approved"),
                Err(unready) => {
                    selected &= connection.alias != config.selected;
                    (Status::Failed, unready.reason())
                }
            };
            self.check(format!("connections.{alias}.model_file"), status, code);
            let name = format!("connections.{alias}.runtime");
            self.check(name, Status::Warning, "unverified");
        }
        selected
    }

    fn permissions(&mut self, name: &str, path: &Path) {
        match fs::metadata(path) {
            Ok(m) if m.mode() & 0o022 != 0 => {
                self.check(name, Status::Warning, "writable_by_others");
            }
            Ok(m) if m.mode() & 0o044 != 0 => {
                self.check(name, Status::Warning, "readable_by_others");
            }
            Ok(_) => self.check(name, Status::Ok, "owner_only"),
            Err(_) => self.check(name, Status::Warning, "unreadable"),
        }
    }

    /// Whether originals may be kept past their run, which needs the content
    /// key. Nothing is opened or created.
    fn retention(&mut self, config: &InstallationConfig, env: &dyn Fn(&str) -> Option<OsString>) {
        let (status, code) =
            if config.effective_policy().policy().source_retention != Retention::Session {
                (Status::Ok, "request_only")
            } else if let Some(key_ref) = &config.capture_key_env {
                let value = env(key_ref);
                match check_content_key(&(Arc::new(move |_: &str| value.clone()) as _), key_ref) {
                    Ok(()) => (Status::Ok, "session"),
                    Err(KeyError::Missing) => (Status::Missing, "content_key_missing"),
                    Err(_) => (Status::Failed, "content_key_malformed"),
                }
            } else {
                (Status::Missing, "content_key_not_configured")
            };
        self.check("privacy.source_retention", status, code);
    }

    /// Binds and releases the listen address. Binding sends no packet.
    fn port(&mut self, address: SocketAddr) {
        let (status, code) = match TcpListener::bind(address) {
            Ok(_) => (Status::Ok, "port_available"),
            Err(e) if e.kind() == ErrorKind::AddrInUse => (Status::Warning, "port_in_use"),
            Err(_) => (Status::Warning, "port_unavailable"),
        };
        self.check("server.port", status, code);
    }

    /// Reports whether the official `claude` and `codex` CLIs are installed
    /// and prints their versions. Missing CLIs are informational only.
    fn clis(&mut self, env: &dyn Fn(&str) -> Option<OsString>) {
        for (name, override_env) in [("claude", CLAUDE_BIN_ENV), ("codex", CODEX_BIN_ENV)] {
            let path = find_cli(name, override_env, env);
            match path {
                Some(bin) => {
                    let version = cli_version(&bin, env);
                    self.clis.push(CliStatus {
                        name: name.into(),
                        found: true,
                        version,
                    });
                    self.check(format!("accounts.{name}"), Status::Ok, "found");
                }
                None => {
                    self.clis.push(CliStatus {
                        name: name.into(),
                        found: false,
                        version: None,
                    });
                    self.check(format!("accounts.{name}"), Status::Missing, "not_found");
                }
            }
        }
    }

    pub fn text(&self) -> String {
        let mut out = format!(
            "configuration: {}\nselected: {}\nready: {}\n",
            self.config_path,
            self.selected.as_deref().unwrap_or("-"),
            if self.ready { "yes" } else { "no" },
        );
        // Writing to a `String` cannot fail.
        for c in &self.connections {
            let models = if c.models.is_empty() {
                "-".into()
            } else {
                c.models.join(",")
            };
            let _ = writeln!(
                out,
                "connection {}: provider={} auth={} env={} models={models} credential={}",
                c.alias,
                c.provider,
                c.auth_kind.as_str(),
                c.env_name.as_deref().unwrap_or("-"),
                word(c.status),
            );
        }
        for cli in &self.clis {
            if !cli.found {
                let _ = writeln!(out, "cli {}: not found", cli.name);
            } else if let Some(version) = &cli.version {
                let _ = writeln!(out, "cli {}: found ({version})", cli.name);
            } else {
                let _ = writeln!(out, "cli {}: found", cli.name);
            }
        }
        for check in &self.checks {
            let _ = write!(
                out,
                "{}: {} ({})",
                check.name,
                word(check.status),
                check.code
            );
            if let Some(field) = &check.field {
                let _ = write!(out, " at {field}");
            }
            out.push('\n');
        }
        out
    }
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn find_cli(
    name: &str,
    override_env: &str,
    env: &dyn Fn(&str) -> Option<OsString>,
) -> Option<PathBuf> {
    if let Some(raw) = env(override_env).filter(|v| !v.is_empty()) {
        let path = PathBuf::from(raw);
        return (path.is_absolute() && is_executable_file(&path)).then_some(path);
    }
    let path_var = env("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn cli_version(bin: &Path, env: &dyn Fn(&str) -> Option<OsString>) -> Option<String> {
    let mut cmd = Command::new(bin);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear();
    for key in ["PATH", "HOME", "LANG"] {
        if let Some(val) = env(key) {
            cmd.env(key, val);
        }
    }
    let mut child = cmd.spawn().ok()?;
    let deadline = Instant::now() + VERSION_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stdout = String::new();
                let mut stderr = String::new();
                if let Some(mut out) = child.stdout.take() {
                    let _ = out.read_to_string(&mut stdout);
                }
                if let Some(mut err) = child.stderr.take() {
                    let _ = err.read_to_string(&mut stderr);
                }
                if !status.success() {
                    return None;
                }
                let text = if stdout.trim().is_empty() {
                    stderr
                } else {
                    stdout
                };
                return text
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .map(str::to_owned);
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// The text form of a unit variant is its JSON name.
fn word(value: impl Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(word)) => word,
        _ => String::new(),
    }
}

/// Diagnoses the settings at `path`. `env` supplies the configured variables.
pub fn doctor(path: &Path, env: &dyn Fn(&str) -> Option<OsString>) -> Report {
    let mut report = Report {
        ready: false,
        selected: None,
        config_path: path.display().to_string(),
        connections: Vec::new(),
        clis: Vec::new(),
        checks: Vec::new(),
        invalid_config: true,
    };
    let config = match InstallationConfig::load(path) {
        Ok(config) => config,
        Err(error) => {
            report.check("config", Status::Failed, &error.reason);
            if let Some(check) = report.checks.last_mut() {
                check.field = Some(error.field);
            }
            return report;
        }
    };
    report.check("config", Status::Ok, "valid");
    report.invalid_config = false;
    report.selected = Some(config.selected.as_str().into());
    report.permissions("config.permissions", path);
    if let Some(directory) = path.parent() {
        report.permissions("config.directory_permissions", directory);
    }
    report.port(config.listen);
    report.retention(&config, env);
    report.clis(env);

    let registry = match builtin_registry() {
        Ok(registry) => registry,
        Err(error) => {
            report.check("registry", Status::Failed, error.reason);
            return report;
        }
    };
    report.check("registry", Status::Ok, "loaded");
    report.connections = config.readiness(&registry, env);
    for connection in report.connections.clone() {
        report.connection(&connection);
    }
    let approved = report.local_models(&config);
    report.ready = report
        .connections
        .iter()
        .any(|c| c.alias == config.selected.as_str() && c.usable() && approved);
    report
}
