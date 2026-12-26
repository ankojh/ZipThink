//! The `local` provider: a `llama-server` that the operator runs with one model
//! file on this machine. Nothing here starts, installs or downloads anything.
//!
//! Before a send, the model file must match the approved digest and the running
//! runtime must report the approved build, that file and enough context. What
//! cannot be seen: whether the process loaded the file before it was replaced,
//! and whether it was started with `--offline`.

use std::{
    fs::File,
    io::Read,
    os::unix::fs::MetadataExt,
    sync::{Arc, Mutex, PoisonError},
    time::SystemTime,
};

#[cfg(feature = "http")]
use http::header::{HeaderName, HeaderValue};
#[cfg(feature = "http")]
use reqwest::{Client, StatusCode, Url};
#[cfg(feature = "http")]
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use zipthink_core::{ErrorCode, config::LocalProfile};

/// How long the runtime has to report its properties.
#[cfg(feature = "http")]
const PROPS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
/// The most of its properties that is read. They include the chat template.
#[cfg(feature = "http")]
const PROPS_LIMIT: usize = 1 << 20;

/// The request fields a local runtime is sent. `llama-server` takes many more,
/// and some name files or addresses for it to read.
const KEYS: &[&str] = &[
    "frequency_penalty",
    "logit_bias",
    "logprobs",
    "max_completion_tokens",
    "max_tokens",
    "messages",
    "model",
    "parallel_tool_calls",
    "presence_penalty",
    "response_format",
    "seed",
    "stop",
    "stream",
    "stream_options",
    "temperature",
    "tool_choice",
    "tools",
    "top_logprobs",
    "top_p",
    "user",
];

/// Why the profile is unavailable. Nothing is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Unready {
    ModelFileMissing,
    ModelFileUnreadable,
    ModelDigestDiffers,
    /// No answer from the runtime in time.
    NotReachable,
    Loading,
    /// The runtime did not report properties that can be read.
    PropertiesUnreadable,
    BuildDiffers,
    ModelPathDiffers,
    ContextTooSmall,
}

impl Unready {
    pub fn field(self) -> &'static str {
        match self {
            Self::ModelFileMissing | Self::ModelFileUnreadable | Self::ModelPathDiffers => {
                "connection.local.model_file"
            }
            Self::ModelDigestDiffers => "connection.local.model_digest",
            Self::NotReachable | Self::Loading | Self::PropertiesUnreadable => {
                "connection.base_url"
            }
            Self::BuildDiffers => "connection.local.runtime_build",
            Self::ContextTooSmall => "connection.local.context_limit",
        }
    }

    pub fn reason(self) -> &'static str {
        match self {
            Self::ModelFileMissing => "model_file_missing",
            Self::ModelFileUnreadable => "model_file_unreadable",
            Self::ModelDigestDiffers => "model_digest_differs",
            Self::NotReachable => "runtime_not_reachable",
            Self::Loading => "runtime_loading_model",
            Self::PropertiesUnreadable => "runtime_properties_unreadable",
            Self::BuildDiffers => "runtime_build_differs",
            Self::ModelPathDiffers => "runtime_model_file_differs",
            Self::ContextTooSmall => "runtime_context_too_small",
        }
    }
}

/// Hashes the model file and compares it with the approved digest. It blocks,
/// for as long as reading the whole file takes, and opens no connection.
pub fn check_model_file(profile: &LocalProfile) -> Result<(), Unready> {
    ModelFile::default().check(profile)
}

/// What shows that a file has not changed since it was hashed.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    length: u64,
    modified: Option<SystemTime>,
    /// Device, inode and status change time.
    node: (u64, u64, i64, i64),
}

impl Stamp {
    fn of(file: &File) -> Result<Self, Unready> {
        let data = file.metadata().map_err(|_| Unready::ModelFileUnreadable)?;
        if !data.is_file() {
            return Err(Unready::ModelFileUnreadable);
        }
        Ok(Self {
            length: data.len(),
            modified: data.modified().ok(),
            node: (data.dev(), data.ino(), data.ctime(), data.ctime_nsec()),
        })
    }
}

/// The last hash of the model file, so that it is read again only after it
/// changes. Callers wait for one another rather than hash it twice.
#[derive(Clone, Default)]
pub(crate) struct ModelFile(Arc<Mutex<Option<(Stamp, bool)>>>);

impl ModelFile {
    pub(crate) fn check(&self, profile: &LocalProfile) -> Result<(), Unready> {
        let mut seen = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut file = File::open(&profile.model_file).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => Unready::ModelFileMissing,
            _ => Unready::ModelFileUnreadable,
        })?;
        let stamp = Stamp::of(&file)?;
        let approved = match *seen {
            Some((last, approved)) if last == stamp => approved,
            _ => {
                let digest = hash(&mut file).map_err(|_| Unready::ModelFileUnreadable)?;
                let approved = digest == profile.model_digest;
                // A file that changed while it was read is read again.
                *seen = (Stamp::of(&file)? == stamp).then_some((stamp, approved));
                approved
            }
        };
        approved.then_some(()).ok_or(Unready::ModelDigestDiffers)
    }
}

fn hash(file: &mut File) -> std::io::Result<String> {
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    loop {
        match file.read(&mut buffer)? {
            0 => break,
            read => hash.update(&buffer[..read]),
        }
    }
    let hex: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("sha256:{hex}"))
}

/// The model file alone, read off the async threads.
pub(crate) async fn approved(profile: &Arc<LocalProfile>, file: &ModelFile) -> Result<(), Unready> {
    let (approved, model) = (profile.clone(), file.clone());
    tokio::task::spawn_blocking(move || model.check(&approved))
        .await
        .unwrap_or(Err(Unready::ModelFileUnreadable))
}

/// The model file, then the runtime at `base`, asked on the connection's own
/// client, which follows no redirect and uses no proxy.
#[cfg(feature = "http")]
pub(crate) async fn ready(
    profile: &Arc<LocalProfile>,
    file: &ModelFile,
    client: &Client,
    base: &Url,
    credential: Option<(HeaderName, HeaderValue)>,
) -> Result<(), Unready> {
    approved(profile, file).await?;

    let mut url = base.clone();
    url.set_path("/props");
    let mut request = client.get(url);
    if let Some((name, value)) = credential {
        request = request.header(name, value);
    }
    let read = async {
        let mut response = request.send().await.map_err(|_| Unready::NotReachable)?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::SERVICE_UNAVAILABLE => return Err(Unready::Loading),
            _ => return Err(Unready::PropertiesUnreadable),
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Unready::NotReachable)? {
            if chunk.len() > PROPS_LIMIT - body.len() {
                return Err(Unready::PropertiesUnreadable);
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice::<Properties>(&body).map_err(|_| Unready::PropertiesUnreadable)
    };
    let properties = tokio::time::timeout(PROPS_TIMEOUT, read)
        .await
        .unwrap_or(Err(Unready::NotReachable))?;

    if properties.build_info != profile.runtime_build {
        Err(Unready::BuildDiffers)
    } else if properties.model_path != profile.model_file {
        Err(Unready::ModelPathDiffers)
    } else if properties.default_generation_settings.n_ctx < profile.context_limit {
        Err(Unready::ContextTooSmall)
    } else {
        Ok(())
    }
}

/// The parts of `llama-server`'s `GET /props` that are compared.
#[cfg(feature = "http")]
#[derive(Deserialize)]
struct Properties {
    build_info: String,
    model_path: String,
    default_generation_settings: Settings,
}

#[cfg(feature = "http")]
#[derive(Deserialize)]
struct Settings {
    /// The context of one slot.
    n_ctx: u64,
}

/// Why a request is not sent to a local runtime. No value of it is repeated.
pub(crate) type Refused = (ErrorCode, &'static str, &'static str);

/// Only text and caller-run function tools go to a local runtime, and streaming
/// and structured output only where the profile was checked for them.
pub(crate) fn check_request(body: &[u8], profile: &LocalProfile) -> Result<(), Refused> {
    let fields: Map<String, Value> = serde_json::from_slice(body).unwrap_or_default();
    let given = |key: &str| fields.get(key).filter(|value| !value.is_null());
    let unsupported = |field, reason| Err((ErrorCode::Unsupported, field, reason));
    let malformed = |field, reason| Err((ErrorCode::MalformedRequest, field, reason));

    let unlisted = |(key, value): (&String, &Value)| !value.is_null() && !KEYS.contains(&&**key);
    if fields.iter().any(unlisted) {
        return unsupported("body", "local_connection_takes_listed_fields_only");
    }
    let messages = given("messages").and_then(Value::as_array);
    for message in messages.into_iter().flatten() {
        let text = match message.get("content") {
            None | Some(Value::Null | Value::String(_)) => true,
            Some(Value::Array(parts)) => parts.iter().all(|part| {
                matches!(
                    part.get("type").and_then(Value::as_str),
                    Some("text" | "refusal")
                )
            }),
            Some(_) => false,
        };
        if !text || message.get("audio").is_some_and(|audio| !audio.is_null()) {
            return unsupported("messages", "local_connection_takes_text_only");
        }
    }
    let tools = given("tools").and_then(Value::as_array);
    if given("tools").is_some() && tools.is_none()
        || !tools
            .into_iter()
            .flatten()
            .all(|tool| tool.get("type").and_then(Value::as_str) == Some("function"))
    {
        return unsupported("tools", "local_connection_takes_function_tools_only");
    }
    let streams = match given("stream") {
        None | Some(Value::Bool(false)) => false,
        Some(Value::Bool(true)) => true,
        Some(_) => return malformed("stream", "not_a_boolean"),
    };
    if streams && !profile.streaming {
        return unsupported("stream", "local_profile_has_no_streaming");
    }
    if let Some(options) = given("stream_options") {
        let only_usage = options
            .as_object()
            .is_some_and(|options| options.keys().all(|key| key == "include_usage"));
        if !only_usage {
            return unsupported("stream_options", "only_include_usage");
        }
    }
    let plain = |format: &Value| format.get("type").and_then(Value::as_str) == Some("text");
    if given("response_format").is_some_and(|format| !plain(format)) && !profile.structured_output {
        return unsupported("response_format", "local_profile_has_no_structured_output");
    }
    let limit = given("max_completion_tokens").or_else(|| given("max_tokens"));
    match limit.and_then(Value::as_u64) {
        Some(limit) if limit > 0 && limit < profile.context_limit => Ok(()),
        _ => malformed("max_tokens", "set_an_output_limit_below_the_context_limit"),
    }
}
