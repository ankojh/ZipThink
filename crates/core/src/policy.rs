//! Policy files and the compiler that layers them.
//!
//! Compilation starts from safe defaults. The installation layer replaces them;
//! it is the only layer that can grant anything. The project, workload and
//! request layers can then only narrow permissions, lower caps and add
//! protections.

pub(crate) mod document;
mod value;

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    sync::{Arc, RwLock},
};

use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::error::FieldError;
use document::{Node, Reject, Step};
use value::Setting;
pub use value::{
    Alias, Audience, ExactSpan, Format, Fraction, Mode, Retention, Storage, Strategy, Streaming,
    Usd,
};

/// The only policy document version.
pub const POLICY_VERSION: u32 = 1;

/// Where an effective value came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Layer {
    Default,
    Installation,
    Project,
    Workload,
    Request,
}

impl Layer {
    fn widens(self) -> &'static str {
        match self {
            Layer::Default | Layer::Installation => "installation_widens_permission",
            Layer::Project => "project_widens_permission",
            Layer::Workload => "workload_widens_permission",
            Layer::Request => "request_widens_permission",
        }
    }
}

fn field_error(field: impl Into<String>, reason: &str) -> FieldError {
    FieldError {
        field: field.into(),
        reason: reason.into(),
    }
}

// Merge rules. `root` is the installation layer, which replaces the default.
// `Err` means the layer tried to widen a permission.

/// A permission ordered from least to most.
fn narrow<T: Ord + Clone>(current: &mut T, new: &T, root: bool) -> Result<(), ()> {
    if !root && new > current {
        return Err(());
    }
    current.clone_from(new);
    Ok(())
}

fn strategy(current: &mut Strategy, new: &Strategy, root: bool) -> Result<(), ()> {
    if !root && !current.covers(*new) {
        return Err(());
    }
    *current = *new;
    Ok(())
}

/// A set of permitted things.
fn subset<T: Ord + Clone>(
    current: &mut BTreeSet<T>,
    new: &BTreeSet<T>,
    root: bool,
) -> Result<(), ()> {
    if !root && !new.is_subset(current) {
        return Err(());
    }
    current.clone_from(new);
    Ok(())
}

/// A cap.
fn least<T: Ord + Clone>(current: &mut T, new: &T, root: bool) -> Result<(), ()> {
    if root || new < current {
        current.clone_from(new);
    }
    Ok(())
}

/// A protection or a required threshold.
fn most<T: Ord + Clone>(current: &mut T, new: &T, root: bool) -> Result<(), ()> {
    if root || new > current {
        current.clone_from(new);
    }
    Ok(())
}

/// A set of protected things.
fn union<T: Ord + Clone>(
    current: &mut BTreeSet<T>,
    new: &BTreeSet<T>,
    root: bool,
) -> Result<(), ()> {
    if root {
        current.clear();
    }
    current.extend(new.iter().cloned());
    Ok(())
}

/// A model role. [`check`] validates it against the whole layer.
fn role(current: &mut Alias, new: &Alias, _root: bool) -> Result<(), ()> {
    current.clone_from(new);
    Ok(())
}

/// The single list of settings: parsing, schema, defaults, merging and export
/// all come from it.
macro_rules! settings {
    ($($(#[$doc:meta])* $field:ident: $ty:ty = $path:literal, $default:expr, $merge:ident;)*) => {
        /// What one layer says. `None` is omitted, which differs from `false`,
        /// zero and an empty list.
        #[derive(Debug, Clone, Default, PartialEq)]
        pub struct PartialPolicy {
            $($(#[$doc])* pub $field: Option<$ty>,)*
        }

        /// Every setting of version 1 with a value.
        #[derive(Debug, Clone, PartialEq)]
        pub struct PolicyV1 {
            $($(#[$doc])* pub $field: $ty,)*
        }

        /// The safe values in force before any layer.
        impl Default for PolicyV1 {
            fn default() -> Self {
                Self { $($field: $default,)* }
            }
        }

        const PATHS: &[&str] = &[$($path,)*];

        impl PartialPolicy {
            fn set(&mut self, path: &str, node: &Node) -> Result<(), FieldError> {
                match path {
                    $($path => {
                        self.$field = Some(<$ty>::read(node).map_err(|e| match e.index {
                            Some(index) => field_error(format!("{path}[{index}]"), e.reason),
                            None => field_error(path, e.reason),
                        })?);
                    })*
                    _ => {}
                }
                Ok(())
            }
        }

        fn setting_schemas() -> Vec<(&'static str, Value)> {
            vec![$(($path, <$ty>::schema()),)*]
        }

        impl PartialPolicy {
            /// The settings this layer sets.
            fn values(&self) -> Vec<(&'static str, Value)> {
                [$(($path, self.$field.as_ref().map(Setting::write)),)*]
                    .into_iter()
                    .filter_map(|(path, value)| Some((path, value?)))
                    .collect()
            }
        }

        impl PolicyV1 {
            fn values(&self) -> Vec<(&'static str, Value)> {
                vec![$(($path, self.$field.write()),)*]
            }

            fn merge(
                &mut self,
                layer: Layer,
                partial: &PartialPolicy,
                origins: &mut BTreeMap<&'static str, Layer>,
            ) -> Result<(), FieldError> {
                $(if let Some(new) = &partial.$field {
                    let before = self.$field.clone();
                    $merge(&mut self.$field, new, layer == Layer::Installation)
                        .map_err(|()| field_error($path, layer.widens()))?;
                    let first = origins.get($path) == Some(&Layer::Default) && self.$field == *new;
                    if self.$field != before || first {
                        origins.insert($path, layer);
                    }
                })*
                Ok(())
            }
        }
    };
}

settings! {
    mode: Mode = "mode", Mode::Observe, narrow;
    strategy: Strategy = "strategy", Strategy::Direct, strategy;
    /// `requested`, or a substitute model.
    main_model: Alias = "models.main", Alias::reserved(Alias::REQUESTED), role;
    /// `none`, or a helper model.
    compressor_model: Alias = "models.compressor", Alias::reserved(Alias::NONE), role;
    /// `none`, or a helper model.
    renderer_model: Alias = "models.renderer", Alias::reserved(Alias::NONE), role;
    /// Models that a role may name. When the installation omits it, it is the
    /// models in the installation's roles.
    allowed_models: BTreeSet<Alias> = "models.allowed", BTreeSet::new(), subset;
    allow_main_model_substitution: bool = "allow_main_model_substitution", false, narrow;
    protect_current_user_message: bool = "protect_current_user_message", true, most;
    preserve_cached_prefix: bool = "preserve_cached_prefix", true, most;
    exact_spans: BTreeSet<ExactSpan> = "exact_spans",
        ExactSpan::ALL.iter().copied().collect(), union;
    audience: Audience = "output.audience", Audience::Human, narrow;
    format: Format = "output.format", Format::Auto, most;
    streaming: Streaming = "output.streaming", Streaming::Preserve, narrow;
    max_extra_calls: u32 = "limits.max_extra_calls", 0, least;
    max_recovery_rounds: u32 = "limits.max_recovery_rounds", 0, least;
    max_repairs: u32 = "limits.max_repairs", 0, least;
    deadline_ms: u64 = "limits.deadline_ms", 30_000, least;
    /// Zero permits free mock work only.
    max_spend: Usd = "limits.max_spend_usd", Usd::default(), least;
    min_savings: Fraction = "limits.min_estimated_savings_fraction",
        Fraction::from_billionths(150_000_000).unwrap_or_default(), most;
    capture_content: bool = "privacy.capture_content", false, narrow;
    source_retention: Retention = "privacy.source_retention", Retention::Request, narrow;
    storage: Storage = "privacy.storage", Storage::Metadata, narrow;
    /// Connection aliases that may receive data.
    allowed_connections: BTreeSet<Alias> = "privacy.allowed_connections", BTreeSet::new(), subset;
    /// Only a local runtime or a loopback mock may receive data. Any layer may
    /// turn it on and none can turn it off. Off is left out of an export, so
    /// that earlier documents keep their revisions.
    local_only: bool = "privacy.local_only", false, most;
}

fn section(name: &str) -> bool {
    PATHS
        .iter()
        .any(|path| path.split_once('.').is_some_and(|(s, _)| s == name))
}

/// The longest prefix of a rejected path made of known names, so that an error
/// never repeats an input key.
pub(crate) fn known_path(path: &[Step]) -> String {
    let mut known = String::new();
    for step in path {
        match step {
            Step::Key(key) => {
                let next = if known.is_empty() {
                    key.clone()
                } else {
                    format!("{known}.{key}")
                };
                let is_known = !key.contains('.')
                    && (PATHS.contains(&next.as_str()) || section(&next) || next == "version");
                if !is_known {
                    break;
                }
                known = next;
            }
            Step::Index(index) if !known.is_empty() => {
                let _ = write!(known, "[{index}]");
            }
            Step::Index(_) => break,
        }
    }
    if known.is_empty() { "$".into() } else { known }
}

impl PartialPolicy {
    /// Reads one YAML document. Errors name a field and never quote the input.
    pub fn from_yaml(bytes: &[u8]) -> Result<Self, FieldError> {
        Self::read(bytes, document::yaml)
    }

    /// Reads one JSON document.
    pub fn from_json(bytes: &[u8]) -> Result<Self, FieldError> {
        Self::read(bytes, document::json)
    }

    fn read(bytes: &[u8], parse: fn(&str) -> Result<Node, Reject>) -> Result<Self, FieldError> {
        if bytes.len() > document::MAX_BYTES {
            return Err(field_error("$", "too_large"));
        }
        let text = std::str::from_utf8(bytes).map_err(|_| field_error("$", "not_utf8"))?;
        let root = parse(text).map_err(|e| field_error(known_path(&e.path), e.reason))?;
        Self::from_node(&root)
    }

    /// Reads a parsed document, or one embedded in a larger one.
    pub(crate) fn from_node(root: &Node) -> Result<Self, FieldError> {
        let Node::Map(entries) = root else {
            return Err(field_error("$", "expected_object"));
        };
        // The version comes first: a newer shape reports its version.
        match entries.iter().find(|(key, _)| key == "version") {
            None => return Err(field_error("version", "required")),
            Some((_, Node::Number(n))) if *n == POLICY_VERSION.to_string() => {}
            Some(_) => return Err(field_error("version", "unsupported_version")),
        }
        let mut policy = Self::default();
        for (key, node) in entries {
            if key == "version" {
                continue;
            }
            if PATHS.contains(&key.as_str()) && !key.contains('.') {
                policy.set(key, node)?;
            } else if section(key) {
                let Node::Map(members) = node else {
                    return Err(field_error(key.as_str(), "expected_object"));
                };
                for (member, node) in members {
                    let path = format!("{key}.{member}");
                    if member.contains('.') || !PATHS.contains(&path.as_str()) {
                        return Err(field_error(key.as_str(), "unknown_key"));
                    }
                    policy.set(&path, node)?;
                }
            } else {
                return Err(field_error("$", "unknown_key"));
            }
        }
        Ok(policy)
    }

    /// Canonical JSON of the settings it sets, and no others: sorted keys and
    /// sets and decimal strings, the same whether it was read from JSON or
    /// YAML. An explicit `false`, zero or empty list stays.
    pub fn export(&self) -> String {
        canonical(self.values())
    }

    /// `sha256:` and the hex digest of [`export`](Self::export).
    pub fn revision(&self) -> String {
        digest(&self.export())
    }

    /// The JSON schema of a policy document, kept in `contracts/v1/`.
    pub fn schema() -> Value {
        let object = |properties: Map<String, Value>| json!({ "type": "object", "additionalProperties": false, "properties": properties });
        let mut top = Map::new();
        let mut sections: BTreeMap<&str, Map<String, Value>> = BTreeMap::new();
        top.insert("version".into(), json!({ "const": POLICY_VERSION }));
        for (path, schema) in setting_schemas() {
            match path.split_once('.') {
                Some((name, member)) => {
                    sections
                        .entry(name)
                        .or_default()
                        .insert(member.into(), schema);
                }
                None => {
                    top.insert(path.into(), schema);
                }
            }
        }
        for (name, members) in sections {
            top.insert(name.into(), object(members));
        }
        let mut schema = object(top);
        schema["$schema"] = "https://json-schema.org/draft/2020-12/schema".into();
        schema["title"] = "PartialPolicy".into();
        schema["required"] = json!(["version"]);
        schema
    }
}

/// Rules between settings, applied after each layer. A layer that asks for a
/// forbidden combination is rejected. A layer that only removes a permission
/// also removes what depended on it.
fn check(
    policy: &mut PolicyV1,
    layer: Layer,
    partial: &PartialPolicy,
    origins: &mut BTreeMap<&'static str, Layer>,
) -> Result<(), FieldError> {
    if layer == Layer::Installation && partial.allowed_models.is_none() {
        policy.allowed_models = [
            &policy.main_model,
            &policy.compressor_model,
            &policy.renderer_model,
        ]
        .into_iter()
        .filter(|alias| alias.is_model())
        .cloned()
        .collect();
        if !policy.allowed_models.is_empty() {
            origins.insert("models.allowed", layer);
        }
    }
    let mut enforce = |broken: bool, asked: bool, path: &'static str, reason: &str| {
        if broken && asked {
            return Err(field_error(path, reason));
        }
        if broken {
            origins.insert(path, layer);
        }
        Ok(broken)
    };
    let main = &policy.main_model;
    let substitute = main.is_model();
    if enforce(
        substitute && !policy.allow_main_model_substitution,
        partial.main_model.is_some(),
        "models.main",
        "substitution_not_allowed",
    )? || enforce(
        substitute && !policy.allowed_models.contains(main),
        partial.main_model.is_some(),
        "models.main",
        "model_not_allowed",
    )? {
        policy.main_model = Alias::reserved(Alias::REQUESTED);
    }
    for (model, asked, path) in [
        (
            &mut policy.compressor_model,
            partial.compressor_model.is_some(),
            "models.compressor",
        ),
        (
            &mut policy.renderer_model,
            partial.renderer_model.is_some(),
            "models.renderer",
        ),
    ] {
        let broken = model.is_model() && !policy.allowed_models.contains(model);
        if enforce(broken, asked, path, "model_not_allowed")? {
            *model = Alias::reserved(Alias::NONE);
        }
    }
    // Without storage nothing can outlive the request.
    let no_storage = policy.storage == Storage::None;
    if enforce(
        no_storage && policy.capture_content,
        partial.capture_content == Some(true),
        "privacy.capture_content",
        "requires_storage",
    )? {
        policy.capture_content = false;
    }
    if enforce(
        no_storage && policy.source_retention != Retention::Request,
        partial
            .source_retention
            .is_some_and(|r| r != Retention::Request),
        "privacy.source_retention",
        "requires_storage",
    )? {
        policy.source_retention = Retention::Request;
    }
    Ok(())
}

/// The settings in force, where each came from, and their revision.
#[derive(Debug, Clone, PartialEq)]
pub struct EffectivePolicy {
    policy: PolicyV1,
    origins: BTreeMap<&'static str, Layer>,
    revision: String,
}

/// One effective value and the layer that set it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Sourced {
    pub field: &'static str,
    /// The canonical form, as in the export.
    pub value: Value,
    pub layer: Layer,
}

/// Compiles the four layers in order. An absent layer is `PartialPolicy::default()`.
pub fn compile_policy(
    installation: &PartialPolicy,
    project: &PartialPolicy,
    workload: &PartialPolicy,
    request: &PartialPolicy,
) -> Result<EffectivePolicy, FieldError> {
    let mut policy = PolicyV1::default();
    let mut origins = PATHS.iter().map(|&path| (path, Layer::Default)).collect();
    for (layer, partial) in [
        (Layer::Installation, installation),
        (Layer::Project, project),
        (Layer::Workload, workload),
        (Layer::Request, request),
    ] {
        apply(&mut policy, &mut origins, layer, partial)?;
    }
    Ok(EffectivePolicy::new(policy, origins))
}

fn apply(
    policy: &mut PolicyV1,
    origins: &mut BTreeMap<&'static str, Layer>,
    layer: Layer,
    partial: &PartialPolicy,
) -> Result<(), FieldError> {
    policy.merge(layer, partial, origins)?;
    check(policy, layer, partial, origins)
}

impl PolicyV1 {
    /// `sha256:` and the hex digest of the canonical values, as
    /// [`EffectivePolicy::revision`].
    pub fn revision(&self) -> String {
        digest(&canonical(self.stored_values()))
    }

    /// The values that an export and a revision are made of.
    fn stored_values(&self) -> Vec<(&'static str, Value)> {
        let mut values = self.values();
        values.retain(|(path, _)| self.local_only || *path != "privacy.local_only");
        values
    }
}

impl EffectivePolicy {
    fn new(policy: PolicyV1, origins: BTreeMap<&'static str, Layer>) -> Self {
        let revision = policy.revision();
        Self {
            policy,
            origins,
            revision,
        }
    }

    /// Applies one more request layer to this snapshot, with the same result as
    /// passing it to [`compile_policy`].
    pub fn restrict(&self, request: &PartialPolicy) -> Result<Self, FieldError> {
        let (mut policy, mut origins) = (self.policy.clone(), self.origins.clone());
        apply(&mut policy, &mut origins, Layer::Request, request)?;
        Ok(Self::new(policy, origins))
    }

    pub fn policy(&self) -> &PolicyV1 {
        &self.policy
    }

    /// `sha256:` and the hex digest of [`export`](Self::export).
    pub fn revision(&self) -> &str {
        &self.revision
    }

    /// Canonical JSON of every value: sorted keys and sets, decimal strings,
    /// no origins. It is a valid installation policy with the same revision.
    pub fn export(&self) -> String {
        canonical(self.policy.stored_values())
    }

    /// Each value with its source, ordered by field.
    pub fn sources(&self) -> Vec<Sourced> {
        let mut sources: Vec<_> = self
            .policy
            .values()
            .into_iter()
            .map(|(field, value)| Sourced {
                field,
                value,
                layer: self.origin(field).unwrap_or(Layer::Default),
            })
            .collect();
        sources.sort_by_key(|source| source.field);
        sources
    }

    /// The layer that set a field such as `limits.deadline_ms`.
    pub fn origin(&self, field: &str) -> Option<Layer> {
        self.origins.get(field).copied()
    }
}

fn digest(document: &str) -> String {
    let mut revision = String::from("sha256:");
    for byte in Sha256::digest(document) {
        let _ = write!(revision, "{byte:02x}");
    }
    revision
}

/// Sorted here, so the bytes do not depend on `serde_json` map features.
fn canonical(values: Vec<(&'static str, Value)>) -> String {
    #[derive(Serialize)]
    #[serde(untagged)]
    enum Entry {
        Value(Value),
        Section(BTreeMap<&'static str, Value>),
    }
    let mut top = BTreeMap::new();
    top.insert("version", Entry::Value(POLICY_VERSION.into()));
    for (path, value) in values {
        match path.split_once('.') {
            Some((name, member)) => {
                let entry = top
                    .entry(name)
                    .or_insert_with(|| Entry::Section(BTreeMap::new()));
                if let Entry::Section(members) = entry {
                    members.insert(member, value);
                }
            }
            None => {
                top.insert(path, Entry::Value(value));
            }
        }
    }
    // Strings, booleans, integers and lists always serialize.
    serde_json::to_string(&top).unwrap_or_default()
}

/// The snapshot in use. Readers keep the `Arc` they took.
#[derive(Debug)]
pub struct ActivePolicy(RwLock<Arc<EffectivePolicy>>);

impl ActivePolicy {
    pub fn new(policy: EffectivePolicy) -> Self {
        Self(RwLock::new(Arc::new(policy)))
    }

    pub fn snapshot(&self) -> Arc<EffectivePolicy> {
        // The lock only guards a pointer swap, so a poisoned value is whole.
        Arc::clone(&self.0.read().unwrap_or_else(|e| e.into_inner()))
    }

    /// Runs `build` to parse and compile a whole candidate, then swaps it in.
    /// On failure the previous revision stays active and the error is returned.
    pub fn reload(
        &self,
        build: impl FnOnce() -> Result<EffectivePolicy, FieldError>,
    ) -> Result<Arc<EffectivePolicy>, FieldError> {
        let candidate = Arc::new(build()?);
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = Arc::clone(&candidate);
        Ok(candidate)
    }
}
