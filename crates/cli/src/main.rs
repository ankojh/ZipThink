//! The `zipthink` command. Exit codes: 0 done or usable, 1 local write failure,
//! 2 invalid usage or configuration, 3 the selected connection is unavailable.

mod doctor;
mod init;

use std::{ffi::OsString, path::PathBuf, process::ExitCode};

use serde_json::json;
use zipthink_core::config::default_config_path;

const USAGE: &str = "usage: zipthink --version
       zipthink init [--config PATH] [--json]
       zipthink doctor --offline [--config PATH] [--json]";

#[derive(Default)]
struct Options {
    config: Option<PathBuf>,
    json: bool,
    offline: bool,
}

fn options(args: &[OsString]) -> Option<Options> {
    let mut options = Options::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.to_str()? {
            "--config" if options.config.is_none() => options.config = Some(args.next()?.into()),
            "--json" => options.json = true,
            "--offline" => options.offline = true,
            _ => return None,
        }
    }
    Some(options)
}

fn env(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

/// Arguments are not echoed: a mistyped command can contain a secret.
fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let Some((command, rest)) = args.split_first() else {
        return usage();
    };
    if rest.is_empty() && (command == "--version" || command == "-V") {
        println!("zipthink {}", zipthink_core::VERSION);
        return ExitCode::SUCCESS;
    }
    let init = command == "init";
    if !init && command != "doctor" {
        return usage();
    }
    let Some(options) = options(rest).filter(|o| !(init && o.offline)) else {
        return usage();
    };
    if !init && !options.offline {
        eprintln!("a network check is not available yet; use zipthink doctor --offline");
        return ExitCode::from(2);
    }
    let path = options
        .config
        .or_else(|| default_config_path(&env))
        .and_then(|path| std::path::absolute(path).ok());
    let Some(path) = path else {
        eprintln!("no configuration path; set HOME or pass --config PATH");
        return ExitCode::from(2);
    };

    if init {
        return run_init(&path, options.json);
    }
    let report = doctor::doctor(&path, &env);
    if options.json {
        println!("{}", json!(report));
    } else {
        print!("{}", report.text());
    }
    ExitCode::from(match (report.invalid_config, report.ready) {
        (true, _) => 2,
        (false, true) => 0,
        (false, false) => 3,
    })
}

fn run_init(path: &std::path::Path, as_json: bool) -> ExitCode {
    let shown = path.display().to_string();
    match init::init(path) {
        Ok(created) => {
            let status = if created { "created" } else { "exists" };
            if as_json {
                println!("{}", json!({ "status": status, "config_path": shown }));
            } else if created {
                println!("created {shown}");
            } else {
                println!("exists {shown} (unchanged)");
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            let code = error.code();
            if as_json {
                let report = json!({ "status": "failed", "code": code, "config_path": shown });
                println!("{report}");
            } else {
                eprintln!("init failed: {code}: {shown}");
            }
            ExitCode::from(match error {
                init::InitError::Refused(_) => 2,
                init::InitError::WriteFailed => 1,
            })
        }
    }
}
