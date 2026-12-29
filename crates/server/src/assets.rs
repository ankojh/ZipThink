//! The built web app, served on the API origin.
//!
//! The build directory is read once into memory, so a request path is only ever
//! a lookup among the files found: it cannot name anything else. Replacing the
//! build takes a restart. Use it with
//! [`Gateway::web_app`](crate::Gateway::web_app), which answers API paths first.

use std::{collections::BTreeMap, fs, path::Path, sync::Arc};

use axum::{
    Router,
    body::Bytes,
    extract::Extension,
    http::{Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use sha2::{Digest, Sha256};
use zipthink_core::{ErrorCode, TraceId};

use crate::error::LocalError;

/// First path segments of the app's own routes. Each answers with the shell.
const SHELL_SEGMENTS: [&str; 12] = [
    "",
    "advanced",
    "setup",
    "access",
    "sessions",
    "traces",
    "experiments",
    "playground",
    "policies",
    "review",
    "settings",
    "operations",
];
/// More than a web build needs. A file beyond it is not served.
const MAX_BUILD_BYTES: u64 = 32 * 1024 * 1024;
/// No inline script or style, and nothing from another origin.
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
    img-src 'self' data:; font-src 'self'; connect-src 'self'; base-uri 'none'; \
    form-action 'none'; frame-ancestors 'none'";
const NOT_BUILT: &str = "<!doctype html><title>ZipThink</title><p>The web app is not built. \
    Run <code>npm --prefix apps/web run build</code> and restart zipthink serve. The API is running.</p>";

type Files = Arc<BTreeMap<String, Bytes>>;

/// Routes for the files under `build`, the output of `npm run build`. A missing
/// or empty directory is allowed: the app routes then say it is not built.
pub fn asset_routes(build: &Path) -> Router {
    let mut files = BTreeMap::new();
    read(build, "", &mut 0, &mut files);
    routes(files)
}

/// The same routes for a build that was compiled into the binary.
pub fn embedded_asset_routes(build: &[(&str, &'static [u8])]) -> Router {
    let files = build
        .iter()
        .map(|(path, bytes)| ((*path).to_owned(), Bytes::from_static(bytes)));
    routes(files.collect())
}

/// The SHA-256 of one file, as `zipthink assets` and a release manifest name it.
pub fn asset_digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn routes(files: BTreeMap<String, Bytes>) -> Router {
    Router::new()
        .fallback(serve)
        .layer(Extension(Files::new(files)))
}

/// Symbolic links and hidden files are left out.
fn read(directory: &Path, prefix: &str, total: &mut u64, files: &mut BTreeMap<String, Bytes>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let (Ok(kind), Ok(name)) = (entry.file_type(), entry.file_name().into_string()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let path = format!("{prefix}/{name}");
        if kind.is_dir() {
            read(&entry.path(), &path, total, files);
        } else if kind.is_file() {
            *total = total.saturating_add(entry.metadata().map_or(u64::MAX, |m| m.len()));
            if *total <= MAX_BUILD_BYTES
                && let Ok(bytes) = fs::read(entry.path())
            {
                files.insert(path, bytes.into());
            }
        }
    }
}

async fn serve(
    Extension(files): Extension<Files>,
    Extension(trace): Extension<TraceId>,
    method: Method,
    uri: Uri,
) -> Response {
    let missing = || LocalError::new(ErrorCode::NotFound, &trace).into_response();
    if method != Method::GET && method != Method::HEAD {
        return missing();
    }
    let path = uri.path();
    let first = path.split('/').nth(1).unwrap_or("");
    if let Some(bytes) = files.get(path) {
        let cache = if is_hashed(path) {
            "public, max-age=31536000, immutable"
        } else {
            "no-store"
        };
        return reply(StatusCode::OK, content_type(path), cache, bytes.clone());
    }
    if !SHELL_SEGMENTS.contains(&first) {
        return missing();
    }
    let html = content_type(".html");
    match files.get("/index.html") {
        Some(shell) => reply(StatusCode::OK, html, "no-store", shell.clone()),
        None => reply(
            StatusCode::SERVICE_UNAVAILABLE,
            html,
            "no-store",
            NOT_BUILT.into(),
        ),
    }
}

fn reply(status: StatusCode, kind: &'static str, cache: &'static str, body: Bytes) -> Response {
    let headers = [
        (header::CONTENT_TYPE, kind),
        (header::CACHE_CONTROL, cache),
        (header::CONTENT_SECURITY_POLICY, POLICY),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ];
    (status, headers, body).into_response()
}

/// A file the bundler named after its content: `/assets/name-HASH.ext`.
fn is_hashed(path: &str) -> bool {
    let Some(name) = path.strip_prefix("/assets/") else {
        return false;
    };
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let bytes = stem.as_bytes();
    bytes.len() > 9
        && bytes[bytes.len() - 9] == b'-'
        && bytes[bytes.len() - 8..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(b))
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map_or("", |(_, extension)| extension) {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}
