//! `zipthink bypass`: reads or sets the emergency switch of the running
//! gateway, over loopback with the project key. The gateway owns the store, so
//! nothing here changes while `serve` is stopped.

use std::{
    ffi::OsString,
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    path::PathBuf,
    process::ExitCode,
    time::Duration,
};

use serde_json::{Value, json};
use zipthink_core::{ReasonCode, config::InstallationConfig, config::default_config_path};

use crate::{serve::project_key, usage};

const ROUTE: &str = "/zipthink/v1/bypass";
const WAIT: Duration = Duration::from_secs(10);
/// Above the longest policy listing or document.
const MAX_ANSWER: u64 = 256 * 1024;

struct Arguments {
    /// `None` only reads.
    enable: Option<bool>,
    reason: Option<String>,
    config: Option<PathBuf>,
    listen: Option<SocketAddr>,
}

fn parse(args: &[OsString]) -> Option<Arguments> {
    let (action, mut args) = args.split_first()?;
    let mut parsed = Arguments {
        enable: match action.to_str()? {
            "on" => Some(true),
            "off" => Some(false),
            "status" => None,
            _ => return None,
        },
        reason: None,
        config: None,
        listen: None,
    };
    while let Some((flag, rest)) = args.split_first() {
        let (value, rest) = rest.split_first()?;
        match flag.to_str()? {
            "--reason" if parsed.reason.is_none() && parsed.enable.is_some() => {
                parsed.reason = Some(value.to_str()?.into());
            }
            "--config" if parsed.config.is_none() => parsed.config = Some(value.into()),
            "--listen" if parsed.listen.is_none() => {
                parsed.listen = Some(value.to_str()?.parse().ok()?);
            }
            _ => return None,
        }
        args = rest;
    }
    Some(parsed)
}

pub fn run(args: &[OsString], env: &dyn Fn(&str) -> Option<OsString>) -> ExitCode {
    let Some(arguments) = parse(args) else {
        return usage();
    };
    let reason = arguments.reason.as_deref().unwrap_or("operator_request");
    if ReasonCode::new(reason).is_err() {
        return fail(2, "--reason takes a short code such as cost_spike");
    }
    let gateway = match Gateway::local(arguments.config, arguments.listen, env) {
        Ok(gateway) => gateway,
        Err(message) => return fail(2, &message),
    };
    let state = match gateway.switch("GET", None) {
        Ok(state) => state,
        Err(message) => return fail(1, &message),
    };
    let state = match arguments.enable {
        None => state,
        Some(enabled) => {
            let change = json!({
                "enabled": enabled,
                "reason_code": reason,
                "revision": state["revision"],
            });
            match gateway.switch("PUT", Some(&change)) {
                Ok(state) => state,
                Err(message) => return fail(1, &message),
            }
        }
    };
    println!("{state}");
    ExitCode::SUCCESS
}

fn fail(code: u8, message: &str) -> ExitCode {
    eprintln!("bypass failed: {message}");
    ExitCode::from(code)
}

/// The running gateway of this configuration, and the project key for it.
pub(crate) struct Gateway {
    address: SocketAddr,
    key: String,
}

impl Gateway {
    pub(crate) fn local(
        config: Option<PathBuf>,
        listen: Option<SocketAddr>,
        env: &dyn Fn(&str) -> Option<OsString>,
    ) -> Result<Self, String> {
        let path = config
            .or_else(|| default_config_path(env))
            .and_then(|path| std::path::absolute(path).ok());
        let path = path.ok_or("no configuration path; set HOME or pass --config PATH")?;
        let config = InstallationConfig::load(&path)
            .map_err(|error| format!("configuration: {}: {}", error.field, error.reason))?;
        let address = listen.unwrap_or(config.listen);
        if !address.ip().is_loopback() {
            return Err("--listen takes a loopback address".into());
        }
        let key = project_key(&config, env)?.ok_or(
            "no project key; set server.api_key_env and that variable, for this command and for serve",
        )?;
        Ok(Self { address, key })
    }

    /// One HTTP/1.1 request to the local gateway, answered by the status and
    /// the body. No message holds the key. `unreached` and `unanswered` say
    /// what that means for the caller's change.
    pub(crate) fn request(
        &self,
        method: &str,
        route: &str,
        content_type: &str,
        body: &[u8],
        [unreached, unanswered]: [&str; 2],
    ) -> Result<(u16, String), String> {
        let address = self.address;
        let stopped = || format!("no gateway answers at {address}; {unreached}");
        let lost = |_| format!("the gateway did not answer; {unanswered}");
        let mut stream = TcpStream::connect_timeout(&address, WAIT).map_err(|_| stopped())?;
        stream.set_read_timeout(Some(WAIT)).map_err(lost)?;
        stream.set_write_timeout(Some(WAIT)).map_err(lost)?;
        write!(
            stream,
            "{method} {route} HTTP/1.1\r\nhost: {address}\r\nx-api-key: {}\r\n\
             content-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            self.key,
            body.len()
        )
        .and_then(|()| stream.write_all(body))
        .map_err(lost)?;
        let mut answer = String::new();
        stream
            .take(MAX_ANSWER)
            .read_to_string(&mut answer)
            .map_err(lost)?;
        // A sized body, so there is nothing to decode.
        let (head, body) = answer.split_once("\r\n\r\n").unwrap_or((&answer, ""));
        let status = head.split(' ').nth(1).and_then(|s| s.parse().ok());
        Ok((status.unwrap_or(0), body.to_owned()))
    }

    fn switch(&self, method: &str, body: Option<&Value>) -> Result<Value, String> {
        let body = body.map(Value::to_string).unwrap_or_default();
        let messages = [
            "the switch is unchanged. Start zipthink serve, then retry",
            "check with zipthink bypass status",
        ];
        let (status, body) =
            self.request(method, ROUTE, "application/json", body.as_bytes(), messages)?;
        match (status, serde_json::from_str::<Value>(&body).ok()) {
            (200, Some(value)) => Ok(value),
            (401, _) => Err("the gateway refused the project key".into()),
            (409, _) => Err("another change came first; run the command again".into()),
            _ => Err(format!("the gateway answered {status}")),
        }
    }
}
