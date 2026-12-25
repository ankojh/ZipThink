//! What was done to a run: the content-free record of one send, and the paged
//! read of the captured content that record points into.

use std::{collections::BTreeSet, sync::Arc};

use axum::{
    Json, Router,
    extract::{Extension, Path, State},
    http::{Uri, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Serialize;
use serde_json::Value;
use subtle::ConstantTimeEq;
use zipthink_context::{Context, Grant};
use zipthink_core::{
    AttemptId, ChangeRecord, ErrorCode, Fingerprint, NativeEnvelope, Protocol, RunId, Scope,
    SourceMapping, TraceId,
    changes::{Answer, Change, Decision, SentContext, SourceRange},
    run::Operation,
};
use zipthink_runtime::InputRecord;
use zipthink_store::{ContentStage, ContentStore};

use crate::{
    auth::{Client, Identity},
    error::LocalError,
    traces::{Query, hex, unhex},
};

/// Most changes, and sources of one change, that a record keeps, so that it
/// always fits its column.
const MAX_CHANGES: usize = 250;
const MAX_KEPT: usize = 4;
/// Most bytes of text in one page.
const PAGE_BYTES: usize = 16 * 1024;
/// What redaction leaves where it removed something.
const REDACTED: &str = "[redacted]";

/// The record of one send, from what the plan already produced. `sent` is the
/// reduced body, `None` if the request went as it came.
pub(crate) fn record(
    original: &NativeEnvelope,
    sent: Option<&NativeEnvelope>,
    input: Option<&InputRecord>,
    reason: &str,
    answer: Answer,
    attempt_id: Option<AttemptId>,
) -> ChangeRecord {
    // A plan whose body was not sent changed nothing.
    let input = input.filter(|_| sent.is_some());
    let found = input.map_or(&[][..], |input| &input.changes);
    let changes = found.iter().take(MAX_CHANGES).enumerate().map(|(at, c)| {
        let id = format!("c{}", at + 1);
        let replaced = SourceMapping {
            source: c.block.as_str().to_owned(),
            revision: 1,
            ranges: vec![c.bytes],
        };
        let kept = c.depends.iter().take(MAX_KEPT);
        let sources = std::iter::once((&replaced, "replaced"))
            .chain(kept.map(|map| (map, "kept")))
            .flat_map(|(map, role)| map.ranges.iter().map(move |range| (map, role, range)))
            .take(MAX_KEPT + 1)
            .enumerate()
            .map(|(number, (map, role, range))| SourceRange {
                id: format!("{id}.s{}", number + 1),
                role: role.into(),
                block: block_path(&map.source).into(),
                start: range.start,
                end: range.end,
            })
            .collect();
        Change {
            id,
            operation: c.transform.into(),
            restored: c.restored,
            sources,
        }
    });
    let mut notes: Vec<String> =
        input.map_or_else(Vec::new, |i| i.reasons.iter().map(|&r| r.into()).collect());
    if found.len() > MAX_CHANGES {
        notes.push("changes_truncated".into());
    }
    ChangeRecord {
        sent: match sent {
            Some(_) => SentContext::Reduced,
            None => SentContext::Original,
        },
        reason: reason.into(),
        notes,
        token_method: "bytes".into(),
        original_size: original.bytes().len() as u64,
        sent_size: sent.unwrap_or(original).bytes().len() as u64,
        changes: changes.collect(),
        decision: Decision::NotMade,
        answer,
        rejection: None,
        attempt_id,
    }
}

/// A block ID without its run.
fn block_path(id: &str) -> &str {
    id.split_once('/').map_or(id, |(_, path)| path)
}

#[derive(Clone)]
struct Viewer {
    content: Arc<ContentStore>,
    /// Signs cursors. A new one is made at each start, which ends old cursors.
    key: [u8; 32],
}

/// `GET /traces/{id}/content?stage=&cursor=`. `None` if the OS cannot supply
/// randomness.
pub(crate) fn view_routes(content: Arc<ContentStore>) -> Option<Router> {
    let mut key = [0; 32];
    getrandom::fill(&mut key).ok()?;
    Some(
        Router::new()
            .route("/traces/{id}/content", get(page))
            .with_state(Viewer { content, key }),
    )
}

/// Only the signed-in browser reads content here.
fn scope(identity: Identity) -> Scope {
    let operations = match identity.client {
        Client::Browser { .. } => BTreeSet::from([Operation::ReadContent]),
        Client::Native => BTreeSet::new(),
    };
    Scope {
        principal: identity.principal,
        project: identity.project,
        operations,
    }
}

/// A range within a page's text, in UTF-8 bytes.
#[derive(Debug, Serialize)]
struct Highlight {
    source: String,
    start: usize,
    end: usize,
}

#[derive(Serialize)]
struct Page {
    /// Pages of different versions never belong together.
    version: String,
    text: String,
    ranges: Vec<Highlight>,
    /// Sources of the record that have no exact place in the captured text.
    unlocated: Vec<String>,
    next_cursor: Option<String>,
    expires_at_unix_ms: u64,
}

async fn page(
    State(viewer): State<Viewer>,
    Extension(request): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
    uri: Uri,
) -> Response {
    // Every reason to refuse looks the same.
    let found = viewer.page(&request, scope(identity), id, &uri).await;
    let mut response = match found {
        Some(page) => Json(page).into_response(),
        None => LocalError::new(ErrorCode::NotFound, &request).into_response(),
    };
    let private = header::HeaderValue::from_static("private, no-store");
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, private);
    response
}

impl Viewer {
    async fn page(&self, request: &TraceId, scope: Scope, id: String, uri: &Uri) -> Option<Page> {
        let trace = TraceId::new(id).ok()?;
        let query = Query::parse(uri, &["stage"], request).ok()?;
        let text = |name| query.read(name, |v| Some(v.to_owned())).ok().flatten();
        let named = text("stage")?;
        let stage = [
            ContentStage::Request,
            ContentStage::Sent,
            ContentStage::Decision,
            ContentStage::Response,
        ]
        .into_iter()
        .find(|s| s.as_str() == named)?;
        // Rights, expiry and revocation are checked for every page.
        let held = self.content.read_trace(&scope, &trace, stage).await?;
        let version = format!("{}-{}", held.revision, held.expires_unix_ms);
        let sign = |offset: &str| {
            let parts: [&[u8]; 7] = [
                &self.key,
                scope.principal.as_str().as_bytes(),
                scope.project.as_str().as_bytes(),
                trace.as_str().as_bytes(),
                named.as_bytes(),
                version.as_bytes(),
                offset.as_bytes(),
            ];
            *Fingerprint::of(&parts).as_bytes()
        };
        let start = match text("cursor") {
            None => 0,
            Some(cursor) => {
                let (offset, signature) = cursor.split_once('.')?;
                if !bool::from(unhex(signature)?.ct_eq(&sign(offset))) {
                    return None;
                }
                offset.parse().ok()?
            }
        };
        let view = View::of(&held.text, stage, &held.run, &trace)?;
        if start > view.text.len() || !view.text.is_char_boundary(start) {
            return None;
        }
        let end = page_end(&view.text, start);
        let (mut ranges, mut unlocated) = (Vec::new(), Vec::new());
        // Positions are of the original request and of no other body.
        let record = held.changes.filter(|_| stage == ContentStage::Request);
        let sources = record.iter().flat_map(|r| &r.changes);
        for source in sources.flat_map(|c| &c.sources) {
            match view.locate(source) {
                None => unlocated.push(source.id.clone()),
                Some((from, to)) if from < end && to > start => ranges.push(Highlight {
                    source: source.id.clone(),
                    start: from.max(start) - start,
                    end: to.min(end) - start,
                }),
                Some(_) => {}
            }
        }
        let next = (end < view.text.len()).then(|| end.to_string());
        Some(Page {
            text: view.text[start..end].to_owned(),
            ranges,
            unlocated,
            next_cursor: next.map(|at| format!("{at}.{}", hex(&sign(&at)))),
            expires_at_unix_ms: held.expires_unix_ms,
            version,
        })
    }
}

/// The end of the page that begins at `start`: after a line if one ends in the
/// second half, else between two characters.
fn page_end(text: &str, start: usize) -> usize {
    let mut end = text.len().min(start + PAGE_BYTES);
    if end == text.len() {
        return end;
    }
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let half = PAGE_BYTES / 2;
    match text.as_bytes()[start..end]
        .iter()
        .rposition(|&b| b == b'\n')
    {
        Some(line) if line >= half => start + line + 1,
        _ => end,
    }
}

/// A captured body as readable text.
struct View {
    text: String,
    /// The decoded blocks: path, where it begins in `text`, and its length.
    blocks: Vec<(String, usize, usize)>,
}

impl View {
    fn of(body: &[u8], stage: ContentStage, run: &RunId, trace: &TraceId) -> Option<Self> {
        let mut view = Self {
            text: String::new(),
            blocks: Vec::new(),
        };
        let request = matches!(stage, ContentStage::Request | ContentStage::Sent);
        let context = request
            .then(|| NativeEnvelope::parse(Protocol::AnthropicMessages, body.to_vec()).ok())
            .flatten()
            .and_then(|body| Context::index(&body, run, trace, &Grant::default()).ok());
        if let Some(context) = context.filter(|c| !c.blocks().is_empty()) {
            for block in context.blocks() {
                let path = block_path(block.id.as_str());
                view.label(path);
                match &block.text {
                    Some(text) => {
                        let text = text.content();
                        view.blocks.push((path.into(), view.text.len(), text.len()));
                        view.text.push_str(text);
                    }
                    None => view.text.push_str(&String::from_utf8_lossy(
                        &context.bytes()[block.byte_range.range()],
                    )),
                }
                view.text.push_str("\n\n");
            }
            return Some(view);
        }
        let value: Value = serde_json::from_slice(body).ok()?;
        match value.get("content") {
            Some(Value::String(text)) => view.text.push_str(text),
            Some(Value::Array(items)) => {
                for (at, item) in items.iter().enumerate() {
                    view.label(&format!("content.{at}"));
                    match item.get("text").and_then(Value::as_str) {
                        Some(text) => view.text.push_str(text),
                        None => view.text.push_str(&item.to_string()),
                    }
                    view.text.push_str("\n\n");
                }
            }
            _ => view.text = serde_json::to_string_pretty(&value).ok()?,
        }
        Some(view)
    }

    fn label(&mut self, path: &str) {
        self.text.push_str(&format!("── {path} ──\n"));
    }

    /// Where a range of the original stands in this captured text. `None`
    /// unless redaction left everything up to its end as it was.
    fn locate(&self, source: &SourceRange) -> Option<(usize, usize)> {
        let (_, at, length) = self.blocks.iter().find(|b| b.0 == source.block)?;
        let block = &self.text[*at..at + length];
        let start = usize::try_from(source.start).ok()?;
        let end = usize::try_from(source.end).ok()?;
        block.get(start..end)?;
        // A marker may follow separators that redaction rewrote.
        let unchanged = block.find(REDACTED).map_or(block.len(), |marker| {
            block[..marker]
                .trim_end_matches(|c: char| c.is_whitespace() || ":=\"'".contains(c))
                .len()
        });
        (start < end && end <= unchanged).then_some((at + start, at + end))
    }
}
