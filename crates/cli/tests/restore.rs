//! A restore drill with the built binary in remote mode: stop admission, back
//! up, go on, restore into a new directory with the current revocation lists,
//! and test access before anyone switches to it.

mod support;

use std::{fs, path::Path};

use serde_json::{Value, json};
use support::{
    Gateway, column, connect, database,
    remote::{Session, call, issuer},
    write_private,
};

const DELETED: &str = "sentinel-deleted-7f3a91";
const KEPT: &str = "sentinel-kept-2c8e05";
fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// J04.3: a restore of a snapshot that predates a deletion and two credential
/// rotations brings back neither the content nor the credentials, reports the
/// same unresolved balance, starts in bypass, and aborts without evidence.
#[tokio::test(flavor = "multi_thread")]
async fn test_j04_3() {
    // The second call loses the provider, and stays without a receipt.
    let answer = support::answer("Done.")["response"].clone();
    let step = |id: &str| json!({"id": id, "method": "POST", "path": "/v1/messages"});
    let mut steps: Vec<Value> = ["a", "lost", "b", "c"].map(step).into();
    for (index, step) in steps.iter_mut().enumerate() {
        match index {
            1 => step["fault"] = json!("connection_loss"),
            _ => step["response"] = answer.clone(),
        }
    }
    let (provider, script) = support::mock_steps(steps).await;

    let root = tempfile::tempdir().unwrap();
    let remote = issuer(root.path());
    let (env, pin) = (&remote.env, remote.pin.as_str());
    let settings = support::settings(&provider.addr().to_string())
        .replacen("capture_content: false", "capture_content: true", 1)
        .replacen("# capture_key_env:", "capture_key_env:", 1);
    let original = root.path().join("original/config.yaml");
    fs::create_dir(root.path().join("original")).unwrap();
    write_private(&original, &settings);

    // Before the backup: an administrator with content access, a token, one
    // captured call to delete later, one to keep and one with no receipt.
    let gateway = Gateway::start(&original, env);
    let owner = Session::sign_in(&gateway.addr, pin).await;
    owner.access("owner", false, true).await;
    let owner = Session::sign_in(&gateway.addr, pin).await;
    let secret = |answer: Value| answer["secret"].as_str().unwrap().to_owned();
    let old_token = secret(owner.access("worker", true, false).await);
    let (status, deleted) = call(&gateway.addr, pin, &old_token, DELETED).await;
    assert_eq!(status, 200);
    let (status, _) = call(&gateway.addr, pin, &old_token, "lost").await;
    assert_ne!(status, 200);
    let (status, kept) = call(&gateway.addr, pin, &old_token, KEPT).await;
    assert_eq!(status, 200);
    let (status, text) = owner.content(&deleted).await;
    assert!(status == 200 && text.contains(DELETED), "{status} {text}");

    // Admission stops, then the backup is taken. It refuses a running gateway.
    let backup = root.path().join("backup.db");
    let running = support::run(&["backup", "--to", path(&backup)], &original, env);
    assert!(!running.status.success() && !backup.exists());
    drop(gateway);
    let taken = support::run(&["backup", "--to", path(&backup)], &original, env);
    assert!(taken.status.success(), "{taken:?}");
    let before: Value = serde_json::from_slice(&taken.stdout).unwrap();
    assert_eq!(before["unresolved_attempts"], 1, "{before}");
    assert!(before["unresolved"].as_u64().unwrap() > 0, "{before}");

    // Afterwards: the content is deleted and both credentials are replaced.
    let gateway = Gateway::start(&original, env);
    let owner = Session::sign_in(&gateway.addr, pin).await;
    let gone = format!("/traces/{deleted}/content");
    assert_eq!(owner.write("DELETE", &gone, "").await.0, 200);
    let new_token = secret(owner.access("worker", true, false).await);
    assert_eq!(call(&gateway.addr, pin, &old_token, "x").await.0, 401);
    owner.access("owner", false, true).await;
    drop(gateway);
    let sends = script.sends();

    let data = original.parent().unwrap().join("data");
    let restored = root.path().join("restored/config.yaml");
    fs::create_dir(root.path().join("restored")).unwrap();
    write_private(&restored, &settings);
    let into = restored.parent().unwrap().join("data");
    let content_list = data.join("content.revoked");
    let access_list = data.join("access.revoked");
    let restore = |from: &Path, content: &Path, access: &Path| {
        let args = [
            "restore",
            "--from",
            path(from),
            "--into",
            path(&into),
            "--content-revocations",
            path(content),
            "--access-revocations",
            path(access),
        ];
        support::run(&args, &restored, env)
    };
    let refused = |from: &Path, content: &Path, access: &Path, why: &str| {
        let out = restore(from, content, access);
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(
            !out.status.success() && said.contains(why),
            "{why}: {out:?}"
        );
        let left: Vec<_> = fs::read_dir(restored.parent().unwrap()).unwrap().collect();
        assert_eq!(left.len(), 1, "a refused restore left {left:?}");
    };

    // Abort: no list, an empty one, another database's, or a backup that never
    // recorded which list its members' revocations are in.
    let missing = root.path().join("missing");
    refused(&backup, &missing, &access_list, "revocation list");
    refused(&backup, &content_list, &missing, "revocation list");
    let empty = root.path().join("empty");
    write_private(&empty, "");
    refused(&backup, &content_list, &empty, "revocation list");
    let foreign = root.path().join("foreign");
    let header = format!("zipthink-access-revocations 1 {}\n", "0".repeat(32));
    write_private(&foreign, &header);
    refused(&backup, &content_list, &foreign, "revocation list");
    let altered = |name: &str| {
        let copy = root.path().join(name);
        fs::copy(&backup, &copy).unwrap();
        copy
    };
    let unlisted = altered("unlisted.db");
    sql(
        &unlisted,
        "DELETE FROM workspace_audit WHERE action = 'revocation_list'",
    )
    .await;
    refused(&unlisted, &content_list, &foreign, "revocation list");
    // Abort: a schema this build does not know.
    let newer = altered("newer.db");
    sql(
        &newer,
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, \
         execution_time) VALUES (9999, 'later', 1, x'00', 0)",
    )
    .await;
    refused(&newer, &content_list, &access_list, "schema");

    let out = restore(&backup, &content_list, &access_list);
    assert!(out.status.success(), "{out:?}");
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("reconcile"));
    // Unresolved balances are the same before and after.
    assert_eq!(report["ledger"], before);
    assert_eq!(report["bypass"], true);
    // The schema is unchanged, so the previous build can be rolled back to.
    assert_eq!(
        (&report["schema"], &report["backup_schema"]),
        (&json!(19), &json!(19))
    );
    eprintln!("restore took {} ms", report["duration_ms"]);

    // Test access before any traffic is switched over.
    let gateway = Gateway::start(&restored, env);
    for token in [&old_token, &new_token] {
        assert_eq!(call(&gateway.addr, pin, token, "again").await.0, 401);
    }
    assert_eq!(
        script.sends(),
        sends,
        "a restore or a refused token sent a call"
    );
    // The administrator the backup knew was replaced since: the configured
    // subject is granted again, without content access.
    let owner = Session::sign_in(&gateway.addr, pin).await;
    assert_ne!(owner.content(&kept).await.0, 200);
    owner.access("owner", false, true).await;
    let owner = Session::sign_in(&gateway.addr, pin).await;
    let (status, text) = owner.content(&kept).await;
    assert!(status == 200 && text.contains(KEPT), "{status} {text}");
    assert_eq!(owner.content(&deleted).await.0, 404);
    let (status, bypass) = owner.send("GET", "/bypass", &[], "").await;
    assert_eq!(
        (status, &bypass["enabled"]),
        (200, &json!(true)),
        "{bypass}"
    );
    let token = secret(owner.access("worker", true, false).await);
    assert_eq!(call(&gateway.addr, pin, &token, "after").await.0, 200);
    assert_eq!(script.sends(), sends + 1);
    drop(gateway);
    let audit = column(
        &database(&restored),
        "SELECT action FROM workspace_audit WHERE action = 'recover_admin'",
    )
    .await;
    assert_eq!(audit.len(), 1);
}

async fn sql(database: &Path, text: &'static str) {
    let mut connection = connect(database).await;
    sqlx::raw_sql(text).execute(&mut connection).await.unwrap();
    sqlx::Connection::close(connection).await.unwrap();
}
