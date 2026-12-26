//! The `zipthink` command. Exit codes: 0 done or usable, 1 local write or listen
//! failure, 2 invalid usage or configuration, 3 the selected connection is
//! unavailable.

mod bypass;
mod compare;
mod doctor;
mod init;
mod inspect;
mod native;
mod policy;
mod report;
mod restore;
mod serve;
/// The web build compiled into this binary; empty unless it is a release build.
mod web {
    include!(concat!(env!("OUT_DIR"), "/web.rs"));
}

use std::{ffi::OsString, path::PathBuf, process::ExitCode};

use serde_json::json;
use zipthink_core::config::default_config_path;

const USAGE: &str = "usage: zipthink --version
       zipthink assets
       zipthink init [--config PATH] [--json]
       zipthink doctor --offline [--config PATH] [--json]
       zipthink serve [--mode observe] [--listen IP:PORT] [--web DIR] [--config PATH]
       zipthink inspect TRACE_ID [--config PATH] [--json]
       zipthink export TRACE_ID [--after CURSOR] [--config PATH]
       zipthink compare --suite NAME --policies LIST [--offline] [--repeat N] [--seed N]
                        [--effort LEVEL] [--config PATH]
       zipthink compare ... --metered --max-spend USD --price-revision REV
       zipthink backup --to FILE [--config PATH]
       zipthink restore --from FILE --into DIR --content-revocations FILE
                        --access-revocations FILE [--config PATH]
       zipthink report JOB_ID [--group-by workload] [--config PATH] [--json]
       zipthink bypass on|off|status [--reason CODE] [--listen IP:PORT] [--config PATH]
       zipthink policy list [ID] | validate|import ID FILE | export ID [--revision REV]
       zipthink policy activate|rollback ID REV [--expected REV|none] [--evidence ID]
       zipthink policy promotions [ID] | plan FILE | attach ID JOB_ID | attest ID FILE
                       | critical ID | grow ID BASIS_POINTS
                       (all: [--reason CODE] [--listen IP:PORT] [--config PATH] [--json])";

#[derive(Default)]
struct Options {
    config: Option<PathBuf>,
    json: bool,
    offline: bool,
    mode: Option<OsString>,
    listen: Option<OsString>,
    web: Option<PathBuf>,
}

fn options(args: &[OsString]) -> Option<Options> {
    let mut options = Options::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.to_str()? {
            "--config" if options.config.is_none() => options.config = Some(args.next()?.into()),
            "--json" => options.json = true,
            "--offline" => options.offline = true,
            "--mode" if options.mode.is_none() => options.mode = Some(args.next()?.clone()),
            "--web" if options.web.is_none() => options.web = Some(args.next()?.into()),
            "--listen" if options.listen.is_none() => options.listen = Some(args.next()?.clone()),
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
    // The web files compiled in, for a release check to compare.
    if command == "assets" && rest.is_empty() {
        for (path, bytes) in web::FILES {
            println!("{}  {path}", zipthink_server::asset_digest(bytes));
        }
        return ExitCode::SUCCESS;
    }
    if command == "export" {
        return inspect::export(rest);
    }
    if command == "compare" {
        return compare::run(rest, &env);
    }
    if command == "report" {
        return report::run(rest, &env);
    }
    if let Some(command @ ("backup" | "restore")) = command.to_str() {
        return restore::run(command, rest, &env);
    }
    if command == "bypass" {
        return bypass::run(rest, &env);
    }
    if command == "policy" {
        return policy::run(rest, &env);
    }
    let init = command == "init";
    let serve = command == "serve";
    let inspect = command == "inspect";
    if !init && !serve && !inspect && command != "doctor" {
        return usage();
    }
    // Only `inspect` takes a value that is not a flag's, and takes it first.
    let (id, rest) = match rest.split_first() {
        Some((id, rest)) if inspect => (id.to_str().filter(|id| !id.starts_with('-')), rest),
        _ => (None, rest),
    };
    if inspect && id.is_none() {
        return usage();
    }
    // Each command takes only its own flags.
    let allowed = |o: &Options| {
        let serving = o.mode.is_some() || o.listen.is_some() || o.web.is_some();
        if inspect {
            !serving && !o.offline
        } else if serve {
            !o.offline && !o.json
        } else {
            !serving && !(init && o.offline)
        }
    };
    let Some(options) = options(rest).filter(allowed) else {
        return usage();
    };
    if !init && !serve && !inspect && !options.offline {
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

    if let Some(id) = id {
        return inspect::run(&path, id, options.json);
    }
    if serve {
        let listen = options.listen.as_deref();
        let mode = options.mode.as_deref();
        return serve::run(&path, mode, listen, options.web, &env);
    }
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
