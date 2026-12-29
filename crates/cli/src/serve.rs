//! `zipthink serve`: the loopback gateway in observe mode. The sign-in code is
//! written to the controlling terminal and nowhere else.

use std::{
    ffi::{OsStr, OsString},
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::Duration,
};

use tokio::signal::unix::{SignalKind, signal};
use zipthink_accounts::{Accounts, AccountsConfig};
use zipthink_core::{
    Clock, InstallationConfig, builtin_registry,
    config::{Endpoint, LOCAL_PROVIDER, stays_local},
};
use zipthink_server::{
    Access, Authenticator, CHAT_PATH, Gateway, LoginCode, NATIVE_BODY_LIMIT, Operations,
    RESPONSES_PATH, Shutdown, SystemClock, accounts_routes, asset_routes, connection_routes,
    embedded_asset_routes, metrics_routes, operations_routes, think_routes,
};

use crate::{
    native::{self, DATA_DIRECTORY, Native},
    web,
};

/// Where `npm run build` puts the web app in the checkout this binary was built
/// from. `--web` names another directory. Never the working directory. A release
/// binary holds the app itself and names no checkout.
#[cfg(not(embedded_web))]
const WEB_BUILD: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../apps/web/dist");

/// How often the alerts read their figures.
const ALERT_INTERVAL: Duration = Duration::from_secs(10);

/// Arguments and values are never echoed: they can contain a secret.
fn refuse(message: &str) -> ExitCode {
    eprintln!("serve refused: {message}");
    ExitCode::from(2)
}

/// The project key from the configured variable, or `None` if native routes
/// stay closed. A key equal to a provider credential is refused.
pub(crate) fn project_key(
    config: &InstallationConfig,
    env: &dyn Fn(&str) -> Option<OsString>,
) -> Result<Option<String>, &'static str> {
    let value = |name: &str| env(name).filter(|v| !v.is_empty());
    let Some(key) = config.api_key_env.as_deref().and_then(value) else {
        return Ok(None);
    };
    let provider_keys = config.connections.iter().filter_map(|c| c.env.as_deref());
    if provider_keys.filter_map(value).any(|other| other == key) {
        return Err("the project key equals a provider credential; use a separate value");
    }
    key.into_string()
        .map(Some)
        .map_err(|_| "the project key is not text")
}

pub fn run(
    path: &Path,
    mode: Option<&OsStr>,
    listen: Option<&OsStr>,
    web: Option<PathBuf>,
    env: &dyn Fn(&str) -> Option<OsString>,
) -> ExitCode {
    if mode.is_some_and(|mode| mode != "observe") {
        return refuse("only --mode observe is available");
    }
    let config = match InstallationConfig::load(path) {
        Ok(config) => config,
        Err(error) => {
            return refuse(&format!(
                "configuration {} at {}; see zipthink doctor --offline",
                error.reason, error.field
            ));
        }
    };
    let address = match listen {
        None => config.listen,
        Some(text) => match text.to_str().and_then(|t| t.parse::<SocketAddr>().ok()) {
            Some(address) => address,
            None => return refuse("--listen takes an IP address and port"),
        },
    };
    if !address.ip().is_loopback() {
        return refuse("remote access is disabled; listen on a loopback address");
    }

    let clock = Arc::new(SystemClock::default());
    let remote = match env("ZIPTHINK_REMOTE").as_deref() {
        None => false,
        Some(v) if v == "1" => true,
        _ => return refuse("ZIPTHINK_REMOTE must be 1 or unset"),
    };
    let mut auth = Authenticator::new(config.project.clone(), clock.clone());
    if !remote {
        match project_key(&config, env) {
            Ok(Some(key)) => match auth.with_project_key(&key) {
                Ok(with_key) => auth = with_key,
                Err(error) => return refuse(&error.to_string()),
            },
            Ok(None) => {}
            Err(message) => return refuse(message),
        }
    }
    let Ok(registry) = builtin_registry() else {
        return refuse("the built-in capability registry is invalid");
    };
    let ready = config
        .readiness(&registry, env)
        .iter()
        .any(|c| c.alias == config.selected.as_str() && c.usable());
    let connections = connection_routes(
        &config,
        &registry,
        env,
        remote || auth.accepts_native_clients(),
    );
    #[cfg(not(embedded_web))]
    let web = web.or_else(|| Some(WEB_BUILD.into()));

    let Ok(runtime) = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    else {
        eprintln!("serve failed: cannot start the runtime");
        return ExitCode::from(1);
    };
    runtime.block_on(async {
        let clock: Arc<dyn Clock> = clock;
        match native::open(path, &config, registry, env, clock).await {
            Ok(native) => {
                let Some(control) = native.control_routes(&config) else {
                    eprintln!("serve failed: the operating system cannot supply randomness");
                    return ExitCode::from(1);
                };
                // Figures may be pulled from outside only where the policy
                // lets data leave this machine.
                let origin = match remote {
                    true => env("ZIPTHINK_PUBLIC_ORIGIN").and_then(|v| v.into_string().ok()),
                    // The port does not decide, and may still be unassigned.
                    false => Some(format!("http://{}", SocketAddr::new(address.ip(), 80))),
                };
                let origin = origin.as_deref().and_then(Endpoint::parse);
                let local_only = config.effective_policy().policy().local_only;
                let export = config.metrics_export
                    && (!local_only || stays_local(LOCAL_PROVIDER, origin.as_ref()));
                if config.metrics_export && !export {
                    eprintln!("metrics export is off: privacy.local_only keeps figures here");
                }
                let operations = native.operations(ready, export);
                let control = control
                    .merge(connections)
                    .merge(operations_routes(operations.clone()));
                let mut gateway = Gateway::new(Arc::new(auth))
                    .ready(ready)
                    .control_routes(control);
                let accounts = if remote {
                    None
                } else {
                    let data_dir = path.parent().unwrap_or(Path::new(".")).join(DATA_DIRECTORY);
                    let accounts =
                        Accounts::new(AccountsConfig::from_env(data_dir, local_only, env));
                    gateway = gateway
                        .local_browser_routes(accounts_routes(accounts.clone()))
                        .local_browser_routes(think_routes(accounts.clone()));
                    Some(accounts)
                };
                if remote {
                    let Some(store) = native.storage() else {
                        return refuse("remote requires persistent storage");
                    };
                    if let Err(error) = store.access_revocations().await {
                        return refuse(&format!("remote access: {error}"));
                    }
                    let Some(settings) =
                        zipthink_server::Remote::open(config.project.clone(), store, env).await
                    else {
                        return refuse("invalid remote settings or identity provider unavailable");
                    };
                    gateway = gateway.remote(Some(settings));
                }
                if native.jobs().start().await.is_err() {
                    return refuse("comparison jobs unavailable");
                }

                serve(
                    address,
                    gateway,
                    native,
                    operations,
                    accounts,
                    web.as_deref(),
                )
                .await
            }
            Err(message) => refuse(&message),
        }
    })
}

async fn serve(
    address: SocketAddr,
    gateway: Gateway,
    native: Native,
    operations: Arc<Operations>,
    accounts: Option<Accounts>,
    web: Option<&Path>,
) -> ExitCode {
    // Registered before listening, so that no signal is missed.
    let (Ok(mut interrupt), Ok(mut terminate)) = (
        signal(SignalKind::interrupt()),
        signal(SignalKind::terminate()),
    ) else {
        eprintln!("serve failed: cannot watch for signals");
        return ExitCode::from(1);
    };
    let listener = match zipthink_server::bind(address).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("serve failed: cannot listen on {address}: {}", error.kind());
            return ExitCode::from(1);
        }
    };
    let origin = format!("http://{}", listener.addr());
    println!("zipthink serving {origin} (mode observe)");
    if web.is_none_or(|web| web.join("index.html").is_file()) {
        println!("web app: {origin}/");
    } else {
        println!("web app not built: run npm --prefix apps/web run build, then restart");
    }
    if let Some(auth) = gateway.local_auth() {
        if !auth.accepts_native_clients() {
            println!(
                "native API routes are closed: set the variable named by server.api_key_env to open them"
            );
        }
        offer_codes(auth, origin);
    }

    let shutdown = Shutdown::new();
    let stop = shutdown.clone();
    let jobs = native.jobs();
    let scheduler = native.scheduler();
    let signal_accounts = accounts.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
        stop.trigger();
        // Ends the event streams, which would otherwise hold the drain open.
        jobs.halt();
        // Stops any active CLI sign-in or app-server right away.
        if let Some(accounts) = signal_accounts {
            accounts.shutdown().await;
        }
        // Turns new work away, and cancels what outlasts the grace period.
        scheduler.shutdown().await;
    });
    let metrics = metrics_routes(operations.clone());
    let alerts = tokio::spawn(operations.watch(ALERT_INTERVAL));
    gateway
        .access_log(log)
        .native_routes(native.native_routes())
        .local_routes(native.local_routes().merge(metrics))
        .web_app(web.map_or_else(|| embedded_asset_routes(web::FILES), asset_routes))
        // Images arrive inline here too.
        .route_body_limit(CHAT_PATH, NATIVE_BODY_LIMIT)
        .route_body_limit(RESPONSES_PATH, NATIVE_BODY_LIMIT)
        .serve(listener, shutdown)
        .await;
    // It holds the store, which `close` must be the last to hold.
    alerts.abort();
    let _ = alerts.await;
    if let Some(accounts) = accounts {
        accounts.shutdown().await;
    }
    native.close().await;
    println!("zipthink stopped");
    ExitCode::SUCCESS
}

fn log(access: &Access<'_>) {
    // A closed standard error must not stop the gateway.
    let _ = writeln!(
        std::io::stderr(),
        "request {} {} {} {}",
        access.trace_id,
        access.method,
        access.route.unwrap_or("-"),
        access.status,
    );
}

/// Writes a sign-in code and one-click link to the controlling terminal. In the
/// foreground, each Enter replaces it with a new one.
fn offer_codes(auth: Arc<Authenticator>, origin: String) {
    let terminal = OpenOptions::new().read(true).write(true).open("/dev/tty");
    let Ok(mut terminal) = terminal else {
        eprintln!("no terminal: browser sign-in is unavailable; run serve from a terminal");
        return;
    };
    // Reading from a background job would suspend the whole process.
    let foreground = rustix::termios::tcgetpgrp(&terminal)
        .is_ok_and(|group| group == rustix::process::getpgrp());
    show_code(&mut terminal, &auth, &origin, foreground);
    let (true, Ok(input)) = (foreground, terminal.try_clone()) else {
        return;
    };
    // Detached: it ends with the process.
    std::thread::spawn(move || {
        for line in BufReader::new(input).lines() {
            if line.is_err() {
                break;
            }
            show_code(&mut terminal, &auth, &origin, true);
        }
    });
}

fn format_code_lines(code: &LoginCode, origin: &str, foreground: bool) -> String {
    let again = if foreground {
        "; press Enter for a new one"
    } else {
        ""
    };
    format!(
        "sign-in code (one use, {} minutes{again}): {}\nopen: {origin}/#code={}\n",
        code.ttl().as_secs() / 60,
        code.expose(),
        code.expose(),
    )
}

fn show_code(terminal: &mut File, auth: &Authenticator, origin: &str, foreground: bool) {
    let Some(code) = auth.issue_code() else {
        eprintln!("cannot create a sign-in code");
        return;
    };
    let written = terminal.write_all(format_code_lines(&code, origin, foreground).as_bytes());
    if written.is_err() {
        eprintln!("cannot write the sign-in code to the terminal");
    }
}
