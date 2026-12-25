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
const MAX_ANSWER: u64 = 16 * 1024;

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
    let path = arguments
        .config
        .or_else(|| default_config_path(env))
        .and_then(|path| std::path::absolute(path).ok());
    let Some(path) = path else {
        return fail(2, "no configuration path; set HOME or pass --config PATH");
    };
    let config = match InstallationConfig::load(&path) {
        Ok(config) => config,
        Err(error) => {
            return fail(
                2,
                &format!("configuration: {}: {}", error.field, error.reason),
            );
        }
    };
    let address = arguments.listen.unwrap_or(config.listen);
    if !address.ip().is_loopback() {
        return fail(2, "--listen takes a loopback address");
    }
    let key = match project_key(&config, env) {
        Ok(Some(key)) => key,
        Ok(None) => {
            return fail(
                2,
                "no project key; set server.api_key_env and that variable, for this command and for serve",
            );
        }
        Err(message) => return fail(2, message),
    };
    let gateway = Gateway { address, key };
    let state = match gateway.call("GET", None) {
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
            match gateway.call("PUT", Some(&change)) {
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

struct Gateway {
    address: SocketAddr,
    key: String,
}

impl Gateway {
    /// One HTTP/1.1 request to the local gateway. No message holds the key.
    fn call(&self, method: &str, body: Option<&Value>) -> Result<Value, String> {
        let address = self.address;
        let stopped = || {
            format!(
                "no gateway answers at {address}; the switch is unchanged. Start zipthink serve, then retry"
            )
        };
        let lost = |_| "the gateway did not answer; check with zipthink bypass status".to_string();
        let mut stream = TcpStream::connect_timeout(&address, WAIT).map_err(|_| stopped())?;
        stream.set_read_timeout(Some(WAIT)).map_err(lost)?;
        stream.set_write_timeout(Some(WAIT)).map_err(lost)?;
        let body = body.map(Value::to_string).unwrap_or_default();
        write!(
            stream,
            "{method} {ROUTE} HTTP/1.1\r\nhost: {address}\r\nx-api-key: {}\r\n\
             content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            self.key,
            body.len()
        )
        .map_err(lost)?;
        let mut answer = String::new();
        stream
            .take(MAX_ANSWER)
            .read_to_string(&mut answer)
            .map_err(lost)?;
        let status = answer.split(' ').nth(1).unwrap_or_default();
        // A sized body, so there is nothing to decode.
        let value = answer
            .split_once("\r\n\r\n")
            .and_then(|(_, body)| serde_json::from_str::<Value>(body).ok());
        match (status, value) {
            ("200", Some(value)) => Ok(value),
            ("401", _) => Err("the gateway refused the project key".into()),
            ("409", _) => Err("another change came first; run the command again".into()),
            _ => Err(format!(
                "the gateway answered {}",
                status.parse::<u16>().unwrap_or(0)
            )),
        }
    }
}
