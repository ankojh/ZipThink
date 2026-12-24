//! What each exact combination of provider, model and request features may do.
//!
//! Rows are data (`config/capabilities/`). A row matches one [`CapabilityKey`]
//! exactly: there are no wildcards and nothing is inferred from a URL or a
//! model name. Anything without a row is unsupported. The caller reads the
//! files and passes their text to [`Registry::load`].

mod features;
mod matrix;

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::{
    envelope::{NativeEnvelope, Protocol},
    id::ReasonCode,
};
pub use features::{CALLER_TOOLS, Feature, NativeFeatures, caller_tool_tokens};

/// The only registry document version.
pub const REGISTRY_VERSION: u32 = 1;

/// Stands in a blocking key for a value the registry does not know, so that no
/// input text is repeated.
pub const UNREGISTERED: &str = "unregistered";

/// A change ZipThink may make. Native carriage is certified separately.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Transform {
    /// Reduce the input before the main call.
    InputEdit,
    /// Produce the delivered answer from a compact model result.
    OutputRender,
}

impl Transform {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InputEdit => "input_edit",
            Self::OutputRender => "output_render",
        }
    }
}

/// One exact combination.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CapabilityKey {
    pub provider: String,
    /// A pinned model snapshot, never an alias.
    pub model: String,
    pub protocol: Protocol,
    pub endpoint: String,
    pub api_version: String,
    /// Block types and request flags, sorted and without repeats.
    pub features: BTreeSet<Feature>,
}

/// What is certified for one key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityRow {
    pub id: String,
    pub key: CapabilityKey,
    /// The unchanged native request may be carried. `false` blocks the key.
    pub native: bool,
    /// Permitted changes. Requires `native`.
    pub allow: BTreeSet<Transform>,
    pub reason: ReasonCode,
    pub fixture_id: String,
    /// Withdraws `allow` without removing the native route.
    pub disabled: bool,
}

/// How a request may be handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SupportMode {
    /// Native carriage and at least one transformation.
    Supported,
    /// Send the original bytes, unchanged.
    NativeOnly,
    /// Reject before dispatch.
    Unsupported,
}

impl SupportMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Supported => "supported",
            Self::NativeOnly => "native_only",
            Self::Unsupported => "unsupported",
        }
    }
}

/// The server-side facts about where a request would go. The model and the
/// features come from the body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target<'a> {
    pub provider: &'a str,
    pub endpoint: &'a str,
    /// Such as the `anthropic-version` header. `None` is unsupported.
    pub api_version: Option<&'a str>,
}

/// The answer for one request. It holds no request text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Resolution {
    pub mode: SupportMode,
    pub allowed_ops: BTreeSet<Transform>,
    pub reason: ReasonCode,
    /// Evidence of the row that decided, if a row did.
    pub fixture_id: Option<String>,
    /// The pinned snapshot, when the body's model is registered.
    pub model: Option<String>,
    /// The key that blocked the request or removed a transformation.
    pub blocking: Option<CapabilityKey>,
}

impl Resolution {
    fn unsupported(reason: &str) -> Self {
        Self {
            mode: SupportMode::Unsupported,
            allowed_ops: BTreeSet::new(),
            reason: code(reason),
            fixture_id: None,
            model: None,
            blocking: None,
        }
    }
}

fn code(reason: &str) -> ReasonCode {
    ReasonCode::new(reason).expect("static reason code")
}

/// Resolves a request. Never fails: what is not certified is unsupported.
pub fn resolve_capabilities(
    registry: &Registry,
    target: &Target<'_>,
    features: &NativeFeatures,
) -> Resolution {
    registry.resolve_features(target, features)
}

/// Why the registry was rejected. No rows are usable after any error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryError {
    /// A row ID, or the path of a document.
    pub subject: String,
    pub reason: &'static str,
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "capability registry rejected: {}: {}",
            self.subject, self.reason
        )
    }
}

impl std::error::Error for RegistryError {}

fn rejected<T>(subject: &str, reason: &'static str) -> Result<T, RegistryError> {
    Err(RegistryError {
        subject: subject.into(),
        reason,
    })
}

/// One supplied file. A path with a `fixtures` directory is a fixture;
/// any other is a row document.
#[derive(Debug, Clone, Copy)]
pub struct Document<'a> {
    /// Path from the repository root, with `/` separators.
    pub path: &'a str,
    pub text: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RowDocument {
    version: u32,
    #[serde(default)]
    aliases: Vec<AliasEntry>,
    #[serde(default)]
    rows: Vec<RawRow>,
    #[serde(default)]
    betas: Vec<BetaEntry>,
}

/// One beta feature flag a client may ask a provider for.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BetaEntry {
    provider: String,
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AliasEntry {
    provider: String,
    alias: String,
    model: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRow {
    id: String,
    provider: String,
    model: String,
    protocol: Protocol,
    endpoint: String,
    api_version: String,
    features: Vec<Feature>,
    native: bool,
    #[serde(default)]
    allow: BTreeSet<Transform>,
    reason: ReasonCode,
    fixture_id: String,
    #[serde(default)]
    disabled: bool,
}

/// A recorded request that shows a row's combination. Mock evidence is the
/// only kind this version accepts.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    id: String,
    source: Source,
    provider: String,
    protocol: Protocol,
    endpoint: String,
    api_version: String,
    request: Box<RawValue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    Mock,
}

/// Names end up in Markdown and errors, so their characters are limited.
fn is_name(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-/".contains(&b))
}

/// The validated rows.
#[derive(Debug, Clone, Default)]
pub struct Registry {
    /// `(provider, alias)` to snapshot.
    aliases: BTreeMap<(String, String), String>,
    rows: BTreeMap<CapabilityKey, CapabilityRow>,
    /// Fixture path of each fixture ID.
    evidence: BTreeMap<String, String>,
    /// `(provider, beta name)` that may be forwarded.
    betas: BTreeSet<(String, String)>,
}

impl Registry {
    /// Whether the `anthropic-beta` flag `name` is approved for `provider`. A
    /// flag that is not listed can change what a request does and costs, so it
    /// is not forwarded.
    pub fn approves_beta(&self, provider: &str, name: &str) -> bool {
        self.betas.contains(&(provider.to_owned(), name.to_owned()))
    }

    /// Validates every document together. The result does not depend on the
    /// order of documents or rows.
    ///
    /// Each row needs a fixture with its `fixture_id` whose request has exactly
    /// the row's combination.
    pub fn load(documents: &[Document<'_>]) -> Result<Self, RegistryError> {
        let mut documents = documents.to_vec();
        documents.sort_by_key(|d| d.path);

        let mut registry = Self::default();
        let mut fixtures = BTreeMap::new();
        let mut rows = Vec::new();
        for document in &documents {
            let path = document.path;
            if !is_name(path) {
                return rejected("document", "invalid_path");
            }
            let invalid = |_| RegistryError {
                subject: path.into(),
                reason: "invalid_document",
            };
            if path.split('/').any(|part| part == "fixtures") {
                let fixture: Fixture = serde_json::from_str(document.text).map_err(invalid)?;
                if !is_name(&fixture.id) {
                    return rejected(path, "invalid_name");
                }
                let id = fixture.id.clone();
                if fixtures.insert(id, (path, fixture)).is_some() {
                    return rejected(path, "duplicate_fixture");
                }
                continue;
            }
            let parsed: RowDocument = serde_json::from_str(document.text).map_err(invalid)?;
            if parsed.version != REGISTRY_VERSION {
                return rejected(path, "unsupported_version");
            }
            for entry in parsed.aliases {
                if ![&entry.provider, &entry.alias, &entry.model]
                    .into_iter()
                    .all(|name| is_name(name))
                {
                    return rejected(path, "invalid_name");
                }
                let key = (entry.provider, entry.alias);
                if registry
                    .aliases
                    .insert(key, entry.model.clone())
                    .is_some_and(|previous| previous != entry.model)
                {
                    return rejected(path, "contradictory_alias");
                }
            }
            for beta in parsed.betas {
                if !(is_name(&beta.provider) && is_name(&beta.name)) {
                    return rejected(path, "invalid_name");
                }
                registry.betas.insert((beta.provider, beta.name));
            }
            rows.extend(parsed.rows);
        }
        // An alias names a snapshot, not another alias.
        for ((provider, alias), model) in &registry.aliases {
            if registry.is_alias(provider, model) {
                return rejected(alias, "alias_of_alias");
            }
        }

        rows.sort_by(|a, b| a.id.cmp(&b.id));
        let mut ids = BTreeSet::new();
        for raw in rows {
            let row = registry.row(raw)?;
            if !ids.insert(row.id.clone()) {
                return rejected(&row.id, "duplicate_row_id");
            }
            if registry.rows.contains_key(&row.key) {
                return rejected(&row.id, "duplicate_key");
            }
            registry.rows.insert(row.key.clone(), row);
        }

        for row in registry.rows.values() {
            let Some((path, fixture)) = fixtures.get(&row.fixture_id) else {
                return rejected(&row.id, "missing_fixture");
            };
            let Source::Mock = fixture.source;
            let envelope =
                NativeEnvelope::opaque(fixture.protocol, fixture.request.get().as_bytes());
            let shown = NativeFeatures::of(&envelope);
            let target = Target {
                provider: &fixture.provider,
                endpoint: &fixture.endpoint,
                api_version: Some(&fixture.api_version),
            };
            if registry.key(&target, &shown).as_ref() != Ok(&row.key) {
                return rejected(&row.id, "fixture_mismatch");
            }
            registry
                .evidence
                .insert(row.fixture_id.clone(), (*path).into());
        }
        Ok(registry)
    }

    fn row(&self, raw: RawRow) -> Result<CapabilityRow, RegistryError> {
        if !is_name(&raw.id) {
            return rejected("row", "invalid_name");
        }
        let names = [
            &raw.provider,
            &raw.model,
            &raw.endpoint,
            &raw.api_version,
            &raw.fixture_id,
        ];
        if !names.into_iter().all(|name| is_name(name)) || !raw.endpoint.starts_with('/') {
            return rejected(&raw.id, "invalid_name");
        }
        if self.is_alias(&raw.provider, &raw.model) {
            return rejected(&raw.id, "model_is_alias");
        }
        if !raw.native && !raw.allow.is_empty() {
            return rejected(&raw.id, "edit_without_native_route");
        }
        let features: BTreeSet<Feature> = raw.features.into_iter().collect();
        if features.contains(&Feature::Signed) && !raw.allow.is_empty() {
            return rejected(&raw.id, "signed_content_cannot_be_edited");
        }
        let executable = [Feature::ToolUse, Feature::ToolResult];
        if executable.iter().any(|f| features.contains(f)) && !raw.allow.is_empty() {
            return rejected(&raw.id, "executable_content_cannot_be_edited");
        }
        Ok(CapabilityRow {
            id: raw.id,
            key: CapabilityKey {
                provider: raw.provider,
                model: raw.model,
                protocol: raw.protocol,
                endpoint: raw.endpoint,
                api_version: raw.api_version,
                features,
            },
            native: raw.native,
            allow: raw.allow,
            reason: raw.reason,
            fixture_id: raw.fixture_id,
            disabled: raw.disabled,
        })
    }

    /// The validated rows, in key order.
    pub fn rows(&self) -> impl Iterator<Item = &CapabilityRow> {
        self.rows.values()
    }

    /// The path of a row's fixture.
    pub fn evidence_path(&self, fixture_id: &str) -> Option<&str> {
        self.evidence.get(fixture_id).map(String::as_str)
    }

    fn is_alias(&self, provider: &str, name: &str) -> bool {
        self.aliases.contains_key(&(provider.into(), name.into()))
    }

    /// The snapshot that `model` pins to, if the registry knows it.
    pub fn pin(&self, provider: &str, model: &str) -> Option<&str> {
        if let Some(snapshot) = self.aliases.get(&(provider.into(), model.into())) {
            return Some(snapshot);
        }
        self.rows
            .keys()
            .find(|key| key.provider == provider && key.model == model)
            .map(|key| key.model.as_str())
    }

    fn key(
        &self,
        target: &Target<'_>,
        native: &NativeFeatures,
    ) -> Result<CapabilityKey, &'static str> {
        let (model, features) = native.parts()?;
        let api_version = target.api_version.ok_or("missing_api_version")?;
        let model = self
            .pin(target.provider, model.ok_or("missing_model")?)
            .ok_or("unknown_model")?;
        Ok(CapabilityKey {
            provider: target.provider.into(),
            model: model.into(),
            protocol: native.protocol(),
            endpoint: target.endpoint.into(),
            api_version: api_version.into(),
            features: features.clone(),
        })
    }

    /// Extracts the features of `request` and resolves them.
    pub fn resolve(&self, target: &Target<'_>, request: &NativeEnvelope) -> Resolution {
        self.resolve_features(target, &NativeFeatures::of(request))
    }

    fn resolve_features(&self, target: &Target<'_>, native: &NativeFeatures) -> Resolution {
        match self.key(target, native) {
            Ok(key) => self.resolve_key(&key),
            Err(reason) => Resolution::unsupported(reason),
        }
    }

    /// The most restrictive of the exact row and the rows for each of its block
    /// types alone (same flags). The exact row must exist. A block without its
    /// own row removes every transformation but not a certified native route.
    fn resolve_key(&self, key: &CapabilityKey) -> Resolution {
        let model = Some(key.model.clone());
        let Some(row) = self.rows.get(key) else {
            return Resolution {
                model: self.pin(&key.provider, &key.model).map(String::from),
                blocking: Some(self.public(key)),
                ..Resolution::unsupported("no_certified_route")
            };
        };
        let blocked = |row: &CapabilityRow| Resolution {
            fixture_id: Some(row.fixture_id.clone()),
            model: model.clone(),
            blocking: Some(row.key.clone()),
            reason: row.reason.clone(),
            ..Resolution::unsupported("no_certified_route")
        };
        if !row.native {
            return blocked(row);
        }

        let edits = |row: &CapabilityRow| {
            if row.disabled {
                BTreeSet::new()
            } else {
                row.allow.clone()
            }
        };
        let mut allowed = edits(row);
        let mut reason = if row.disabled {
            code("row_disabled")
        } else {
            row.reason.clone()
        };
        let mut blocking = None;
        let blocks: Vec<Feature> = key
            .features
            .iter()
            .copied()
            .filter(|f| f.is_block())
            .collect();
        if blocks.len() > 1 {
            for block in &blocks {
                let mut alone = key.clone();
                alone.features.retain(|f| !f.is_block() || f == block);
                let part = self.rows.get(&alone);
                if let Some(part) = part.filter(|part| !part.native) {
                    return blocked(part);
                }
                let permitted = part.map(edits).unwrap_or_default();
                if !allowed.is_subset(&permitted) {
                    allowed.retain(|op| permitted.contains(op));
                    reason = code("restricted_by_block");
                    blocking.get_or_insert(alone);
                }
            }
        }
        Resolution {
            mode: if allowed.is_empty() {
                SupportMode::NativeOnly
            } else {
                SupportMode::Supported
            },
            allowed_ops: allowed,
            reason,
            fixture_id: Some(row.fixture_id.clone()),
            model,
            blocking: blocking.map(|key| self.public(&key)),
        }
    }

    /// `key` with every unregistered value replaced, so it repeats no input.
    fn public(&self, key: &CapabilityKey) -> CapabilityKey {
        let keep = |value: &String, field: fn(&CapabilityKey) -> &String| {
            if self.rows.keys().any(|known| field(known) == value) {
                value.clone()
            } else {
                UNREGISTERED.into()
            }
        };
        CapabilityKey {
            provider: keep(&key.provider, |k| &k.provider),
            model: keep(&key.model, |k| &k.model),
            protocol: key.protocol,
            endpoint: keep(&key.endpoint, |k| &k.endpoint),
            api_version: keep(&key.api_version, |k| &k.api_version),
            features: key.features.clone(),
        }
    }
}
