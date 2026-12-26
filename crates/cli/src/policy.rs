//! `zipthink policy`: workload policies of the running gateway, over loopback
//! with the project key.

use std::{ffi::OsString, fs::File, io::Read, net::SocketAddr, path::PathBuf, process::ExitCode};

use serde_json::{Value, json};

use crate::{bypass::Gateway, usage};

const ROUTE: &str = "/zipthink/v1/policies";
const PROMOTIONS: &str = "/zipthink/v1/promotions";
/// The largest policy document.
const MAX_FILE: u64 = 64 * 1024;

#[derive(Default)]
struct Arguments {
    /// The action and what follows it that is not a flag.
    words: Vec<String>,
    revision: Option<String>,
    expected: Option<String>,
    evidence: Option<String>,
    reason: Option<String>,
    config: Option<PathBuf>,
    listen: Option<SocketAddr>,
    json: bool,
}

fn parse(args: &[OsString]) -> Option<Arguments> {
    let mut parsed = Arguments::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let arg = arg.to_str()?;
        if arg == "--json" {
            parsed.json = true;
            continue;
        }
        if !arg.starts_with('-') {
            parsed.words.push(arg.into());
            continue;
        }
        let value = args.next()?;
        let slot = match arg {
            "--config" if parsed.config.is_none() => {
                parsed.config = Some(value.into());
                continue;
            }
            "--listen" if parsed.listen.is_none() => {
                parsed.listen = Some(value.to_str()?.parse().ok()?);
                continue;
            }
            "--revision" => &mut parsed.revision,
            "--expected" => &mut parsed.expected,
            "--evidence" => &mut parsed.evidence,
            "--reason" => &mut parsed.reason,
            _ => return None,
        };
        if slot.replace(value.to_str()?.into()).is_some() {
            return None;
        }
    }
    Some(parsed)
}

/// What goes into a request line: nothing that could end it or add to it.
fn plain(value: &str) -> bool {
    let allowed = |b: u8| b.is_ascii_alphanumeric() || b"-_:".contains(&b);
    !value.is_empty() && value.len() <= 128 && value.bytes().all(allowed)
}

pub fn run(args: &[OsString], env: &dyn Fn(&str) -> Option<OsString>) -> ExitCode {
    let Some(mut arguments) = parse(args) else {
        return usage();
    };
    let words = std::mem::take(&mut arguments.words);
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let in_route = [&arguments.revision, &arguments.reason];
    let in_route = in_route.into_iter().flatten().map(String::as_str);
    // The file that `plan` names is not part of a route.
    let id = words.get(1).filter(|_| words.first() != Some(&"plan"));
    if !id.into_iter().copied().chain(in_route).all(plain) {
        return fail(2, "an ID, revision or reason code holds other characters");
    }
    let changes = matches!(words.first(), Some(&("activate" | "rollback")));
    if (!changes && (arguments.expected.is_some() || arguments.evidence.is_some()))
        || (arguments.revision.is_some() && words.first() != Some(&"export"))
    {
        return usage();
    }
    let gateway = match Gateway::local(arguments.config.take(), arguments.listen, env) {
        Ok(gateway) => gateway,
        Err(message) => return fail(2, &message),
    };
    let done = match words[..] {
        ["list"] => call(&gateway, "GET", ROUTE, None).map(|answer| (listing(&answer), answer)),
        ["list", id] => call(&gateway, "GET", &format!("{ROUTE}/{id}"), None)
            .map(|answer| (history(&answer), answer)),
        ["validate", id, file] => send(&gateway, id, "validate", file, None).map(|answer| {
            let approval = match answer["needs_approval"].as_bool() {
                Some(true) => "; activation needs a promotion approval",
                _ => "",
            };
            (
                format!("valid {}{approval}\n", text(&answer["revision"])),
                answer,
            )
        }),
        ["import", id, file] => {
            let reason = arguments.reason.as_deref();
            send(&gateway, id, "revisions", file, reason).map(|answer| {
                let state = match answer["created"].as_bool() {
                    Some(true) => "imported",
                    _ => "unchanged",
                };
                let revision = text(&answer["revision"]);
                (format!("{state} {revision} (not active)\n"), answer)
            })
        }
        ["export", id] => {
            let query = arguments.revision.map(|r| format!("?revision={r}"));
            let route = format!("{ROUTE}/{id}/export{}", query.unwrap_or_default());
            // The document itself, with or without `--json`.
            call(&gateway, "GET", &route, None).map(|answer| (format!("{answer}\n"), answer))
        }
        [action @ ("activate" | "rollback"), id, revision] => {
            change(&gateway, action, id, revision, &arguments)
        }
        ["promotions"] => call(&gateway, "GET", PROMOTIONS, None)
            .map(|answer| (promotions(&answer["promotions"]), answer)),
        ["promotions", id] => promotion(call(&gateway, "GET", &route_of(id, ""), None)),
        ["plan", file] => promotion(posted(&gateway, PROMOTIONS, file)),
        ["attest", id, file] => promotion(posted(&gateway, &route_of(id, "/attestations"), file)),
        ["attach", id, job] => {
            let body = json!({ "job_id": job });
            promotion(post(&gateway, &route_of(id, "/job"), &body))
        }
        ["critical", id] => {
            let body = json!({ "reason_code": arguments.reason });
            promotion(post(&gateway, &route_of(id, "/critical"), &body))
        }
        ["grow", id, share] => {
            let Ok(share) = share.parse::<u32>() else {
                return usage();
            };
            let body = json!({ "basis_points": share });
            promotion(post(&gateway, &route_of(id, "/grow"), &body))
        }
        _ => return usage(),
    };
    match done {
        Ok((_, answer)) if arguments.json => println!("{answer}"),
        Ok((shown, _)) => print!("{shown}"),
        Err(message) => return fail(1, &message),
    }
    ExitCode::SUCCESS
}

fn route_of(id: &str, action: &str) -> String {
    format!("{PROMOTIONS}/{id}{action}")
}

fn post(gateway: &Gateway, route: &str, body: &Value) -> Result<Value, String> {
    let body = body.to_string();
    let body = Some(("application/json", body.as_bytes()));
    call(gateway, "POST", route, body)
}

/// Sends a JSON file as written.
fn posted(gateway: &Gateway, route: &str, file: &str) -> Result<Value, String> {
    let mut body = Vec::new();
    File::open(file)
        .and_then(|f| f.take(MAX_FILE + 1).read_to_end(&mut body))
        .map_err(|_| "cannot read the file".to_string())?;
    let body: Value = serde_json::from_slice(&body).map_err(|_| "the file is not JSON")?;
    post(gateway, route, &body)
}

fn promotion(done: Result<Value, String>) -> Result<(String, Value), String> {
    done.map(|answer| (promotions(&json!([answer])), answer))
}

/// The server's decision and reasons, as it gave them.
fn promotions(records: &Value) -> String {
    let mut shown = String::new();
    for record in records.as_array().into_iter().flatten() {
        let decision = record["decision"]["verdict"].as_str().unwrap_or("no study");
        let active = match record["active"].as_bool() {
            Some(true) => " active",
            _ => "",
        };
        shown.push_str(&format!(
            "{} {} {}: {decision}{active}\n",
            text(&record["id"]),
            text(&record["policy_id"]),
            text(&record["revision"]),
        ));
        for check in record["decision"]["checks"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if check["verdict"] != "pass" {
                let (name, reason) = (text(&check["name"]), text(&check["reason"]));
                shown.push_str(&format!("  check {name} {reason}\n"));
            }
        }
        for blocker in record["blockers"].as_array().into_iter().flatten() {
            shown.push_str(&format!("  blocked {}\n", text(blocker)));
        }
        let cohort = &record["cohort"];
        if !cohort.is_null() {
            let paused = cohort["paused"].as_str().map(|r| format!(" paused {r}"));
            shown.push_str(&format!(
                "  cohort {} of 10000, {} runs{}\n",
                cohort["basis_points"],
                cohort["runs"],
                paused.unwrap_or_default(),
            ));
        }
    }
    shown
}

fn fail(code: u8, message: &str) -> ExitCode {
    eprintln!("policy failed: {message}");
    ExitCode::from(code)
}

fn call(
    gateway: &Gateway,
    method: &str,
    route: &str,
    body: Option<(&str, &[u8])>,
) -> Result<Value, String> {
    let (content_type, body) = body.unwrap_or(("application/json", &[]));
    let messages = [
        "nothing is changed. Start zipthink serve, then retry",
        "check with zipthink policy list",
    ];
    let (status, answer) = gateway.request(method, route, content_type, body, messages)?;
    let value: Option<Value> = serde_json::from_str(&answer).ok();
    match (status, value) {
        (200, Some(value)) => Ok(value),
        (401, _) => Err("the gateway refused the project key".into()),
        (status, value) => {
            let value = value.unwrap_or_default();
            let code = value["error"]["code"].as_str().unwrap_or("error");
            let mut message = format!("the gateway answered {status} {code}");
            for field in value["error"]["fields"].as_array().into_iter().flatten() {
                let (name, reason) = (text(&field["field"]), text(&field["reason"]));
                message.push_str(&format!("; {name}: {reason}"));
            }
            if status == 409 {
                let active = value["active"].as_str().unwrap_or("none");
                message.push_str(&format!("; active is {active}"));
            }
            Err(message)
        }
    }
}

/// Sends a `.json` file as JSON and any other as YAML.
fn send(
    gateway: &Gateway,
    id: &str,
    action: &str,
    file: &str,
    reason: Option<&str>,
) -> Result<Value, String> {
    let mut body = Vec::new();
    File::open(file)
        .and_then(|f| f.take(MAX_FILE + 1).read_to_end(&mut body))
        .map_err(|_| "cannot read the file".to_string())?;
    if body.len() as u64 > MAX_FILE {
        return Err("the file is larger than a policy document may be".into());
    }
    let kind = if file.ends_with(".json") {
        "application/json"
    } else {
        "application/yaml"
    };
    let query = reason.map(|r| format!("?reason_code={r}"));
    let route = format!("{ROUTE}/{id}/{action}{}", query.unwrap_or_default());
    call(gateway, "POST", &route, Some((kind, &body)))
}

/// Without `--expected`, what is active now.
fn change(
    gateway: &Gateway,
    action: &str,
    id: &str,
    revision: &str,
    arguments: &Arguments,
) -> Result<(String, Value), String> {
    let expected = match arguments.expected.as_deref() {
        Some("none") => Value::Null,
        Some(expected) => expected.into(),
        None => call(gateway, "GET", &format!("{ROUTE}/{id}"), None)?["active"].take(),
    };
    let body = json!({
        "revision": revision,
        "expected_active": expected,
        "evidence_id": arguments.evidence,
        "reason_code": arguments.reason,
    })
    .to_string();
    let route = format!("{ROUTE}/{id}/{action}");
    let body = Some(("application/json", body.as_bytes()));
    let answer = call(gateway, "POST", &route, body)?;
    let shown = format!(
        "active {} ({})\n",
        text(&answer["active"]),
        text(&answer["audit_id"])
    );
    Ok((shown, answer))
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("-")
}

fn listing(answer: &Value) -> String {
    let policies = answer["policies"].as_array().into_iter().flatten();
    policies
        .map(|policy| {
            let problem = match policy["problem"]["reason"].as_str() {
                Some(reason) => format!(" refused: {reason}"),
                None => String::new(),
            };
            let active = policy["active"].as_str().unwrap_or("none");
            format!("{} active {active}{problem}\n", text(&policy["id"]))
        })
        .collect()
}

fn history(answer: &Value) -> String {
    let active = answer["active"].as_str();
    let revisions = answer["revisions"].as_array().into_iter().flatten();
    let mut shown: String = revisions
        .map(|stored| {
            let revision = text(&stored["revision"]);
            let mark = if active == Some(revision) {
                " active"
            } else {
                ""
            };
            format!("revision {revision}{mark}\n")
        })
        .collect();
    for event in answer["history"].as_array().into_iter().flatten() {
        shown.push_str(&format!(
            "{} {} {} by {} ({})\n",
            text(&event["action"]),
            text(&event["revision"]),
            text(&event["audit_id"]),
            text(&event["actor"]),
            text(&event["reason_code"]),
        ));
    }
    shown
}
