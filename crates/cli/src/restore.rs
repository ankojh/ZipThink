//! `zipthink backup` and `zipthink restore`. Both send nothing. They print
//! counts, amounts and times, never content, principals or keys.

use std::{
    collections::BTreeSet,
    ffi::OsString,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::Instant,
};

use serde_json::{Value, json};
use zipthink_accounting::Ledger;
use zipthink_core::{
    Clock, InstallationConfig, LimitScope, PrincipalId, ProjectId, ReasonCode, StoreError,
    config::default_config_path, policy::Storage,
};
use zipthink_server::SystemClock;
use zipthink_store::{
    BypassChange, ContentStore, PromotionRow, RestoreSource, Restoring, SqliteStore,
    sqlite::DATABASE_FILE,
};

use crate::{native::DATA_DIRECTORY, usage};

/// What a backup cannot hold, said by both commands.
const SPEND_NOTE: &str = "calls made after a backup are not in it, so its spend is understated: \
     lower the cap or reconcile with the provider before leaving bypass";

#[derive(Default)]
struct Arguments {
    config: Option<PathBuf>,
    to: Option<PathBuf>,
    from: Option<PathBuf>,
    into: Option<PathBuf>,
    content_revocations: Option<PathBuf>,
    access_revocations: Option<PathBuf>,
}

fn parse(args: &[OsString]) -> Option<Arguments> {
    let mut parsed = Arguments::default();
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let slot = match flag.to_str()? {
            "--config" => &mut parsed.config,
            "--to" => &mut parsed.to,
            "--from" => &mut parsed.from,
            "--into" => &mut parsed.into,
            "--content-revocations" => &mut parsed.content_revocations,
            "--access-revocations" => &mut parsed.access_revocations,
            _ => return None,
        };
        if slot.replace(args.next()?.into()).is_some() {
            return None;
        }
    }
    Some(parsed)
}

pub fn run(command: &str, args: &[OsString], env: &dyn Fn(&str) -> Option<OsString>) -> ExitCode {
    let Some(arguments) = parse(args) else {
        return usage();
    };
    let path = arguments
        .config
        .clone()
        .or_else(|| default_config_path(env))
        .and_then(|path| std::path::absolute(path).ok());
    let Some(path) = path else {
        eprintln!("no configuration path; set HOME or pass --config PATH");
        return ExitCode::from(2);
    };
    let config = match InstallationConfig::load(&path) {
        Ok(config) => config,
        Err(error) => {
            eprintln!(
                "{command} refused: configuration {} at {}",
                error.reason, error.field
            );
            return ExitCode::from(2);
        }
    };
    if config.effective_policy().policy().storage == Storage::None {
        eprintln!("{command} refused: storage is none, so there is nothing to keep");
        return ExitCode::from(2);
    }
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        eprintln!("{command} failed: cannot start the runtime");
        return ExitCode::from(1);
    };
    let outcome = runtime.block_on(async {
        match (command, arguments) {
            (
                "backup",
                Arguments {
                    to: Some(to),
                    from: None,
                    into: None,
                    content_revocations: None,
                    access_revocations: None,
                    ..
                },
            ) => Some(backup(&path, &config, &to).await),
            (
                "restore",
                Arguments {
                    to: None,
                    from: Some(from),
                    into: Some(into),
                    content_revocations: Some(content),
                    access_revocations: Some(access),
                    ..
                },
            ) => {
                let source = RestoreSource {
                    backup: &from,
                    content_revocations: &content,
                    access_revocations: &access,
                };
                Some(restore(source, &into, config.project.clone()).await)
            }
            _ => None,
        }
    });
    match outcome {
        None => usage(),
        Some(Ok(figures)) => {
            println!("{figures}");
            eprintln!("note: {SPEND_NOTE}");
            ExitCode::SUCCESS
        }
        Some(Err(message)) => {
            eprintln!("{command} failed: {message}");
            ExitCode::from(1)
        }
    }
}

/// What the ledger of `project` holds with no known cost, in nanodollars.
async fn exposure(ledger: &Ledger, project: ProjectId) -> Result<Value, StoreError> {
    let balance = ledger.balance(project.clone(), LimitScope::Project).await?;
    Ok(json!({
        "unresolved_attempts": ledger.unresolved_attempts(project).await?,
        "unresolved": balance.unresolved,
        "held": balance.held,
        "paid": balance.paid,
        "frozen": balance.frozen,
    }))
}

/// Takes the store's lock, so the gateway is stopped and admits nothing while
/// the copy is made.
async fn backup(path: &Path, config: &InstallationConfig, to: &Path) -> Result<Value, String> {
    let directory = path.parent().unwrap_or(Path::new(".")).join(DATA_DIRECTORY);
    if !directory.join(DATABASE_FILE).is_file() {
        return Err("there is no database to back up".into());
    }
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::default());
    let store = SqliteStore::open(&directory, clock.clone())
        .await
        .map_err(|e| format!("{e}; stop zipthink serve first"))?;
    let store = Arc::new(store);
    let copied = async {
        // Both lists exist from here on, so that every restore can ask for them.
        ContentStore::open(store.clone(), clock.clone())
            .await
            .map_err(|e| e.to_string())?;
        store
            .access_revocations()
            .await
            .map_err(|e| e.to_string())?;
        let ledger = Ledger::open(store.clone(), clock)
            .await
            .map_err(|e| e.to_string())?;
        let figures = exposure(&ledger, config.project.clone())
            .await
            .map_err(|e| e.to_string())?;
        match store.backup(to).await {
            Ok(()) => Ok(figures),
            Err(StoreError::Conflict) => Err("the backup file exists".into()),
            Err(error) => {
                // Ours: an existing file is a `Conflict`.
                let _ = std::fs::remove_file(to);
                Err(error.to_string())
            }
        }
    }
    .await;
    if let Some(store) = Arc::into_inner(store) {
        store.close().await;
    }
    copied
}

async fn restore(
    source: RestoreSource<'_>,
    into: &Path,
    project: ProjectId,
) -> Result<Value, String> {
    let started = Instant::now();
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::default());
    let restoring = Restoring::prepare(source, into, clock.clone())
        .await
        .map_err(|e| e.to_string())?;
    let figures = {
        let store = restoring.store().map_err(|e| e.to_string())?;
        verify_and_bypass(store, clock, project).await?
    };
    let (schema, backup_schema) = (
        zipthink_store::MIGRATOR.iter().map(|m| m.version).max(),
        restoring.backup_schema,
    );
    restoring.commit().await.map_err(|e| e.to_string())?;
    Ok(json!({
        "schema": schema,
        "backup_schema": backup_schema,
        "ledger": figures,
        "bypass": true,
        "duration_ms": started.elapsed().as_millis() as u64,
    }))
}

/// The restored ledger must replay to its totals, and the gateway must start in
/// bypass, with every promotion invalidated. Holds of attempts that were never
/// marked for dispatch are released.
async fn verify_and_bypass(
    store: Arc<SqliteStore>,
    clock: Arc<dyn Clock>,
    project: ProjectId,
) -> Result<Value, String> {
    let failed = |_: StoreError| "the restored store cannot be read or written".to_string();
    let ledger = Ledger::open(store.clone(), clock.clone())
        .await
        .map_err(failed)?;
    if !ledger.verify().await.map_err(failed)? {
        return Err("the ledger does not match its journal".into());
    }
    let figures = exposure(&ledger, project.clone()).await.map_err(failed)?;
    let current = store.bypass(&project).await.map_err(failed)?;
    let at = clock
        .now()
        .map_err(|_| "cannot read the clock".to_string())?;
    let change = BypassChange {
        enabled: true,
        reason_code: ReasonCode::new("restore").map_err(|e| e.to_string())?,
        principal: PrincipalId::new("prn_restore").map_err(|e| e.to_string())?,
        at_unix_ms: at.unix_ms,
    };
    store
        .set_bypass(&project, current.map_or(0, |c| c.revision), &change)
        .await
        .map_err(failed)?;
    // What was withdrawn after the backup is not in it, so nothing restored
    // approves anything.
    let rows = store.promotion_rows(&project).await.map_err(failed)?;
    let records: BTreeSet<String> = rows.into_iter().map(|r| r.record_id).collect();
    for record_id in records {
        let row = PromotionRow {
            record_id,
            kind: "invalidated".into(),
            body: json!({ "reason": "restored" }).to_string(),
            actor: change.principal.clone().into(),
            at_unix_ms: i64::try_from(change.at_unix_ms).unwrap_or(i64::MAX),
        };
        let appended = store.append_promotion(&project, row, Box::new(|_| true));
        appended.await.map_err(failed)?;
    }
    Ok(figures)
}
