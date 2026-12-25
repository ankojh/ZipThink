//! `GET /connections` and `/capabilities` for the signed-in browser.
//!
//! Each answer is built field by field from the types here, never by
//! serializing the configuration. No value of an environment variable enters
//! them, only its name. Nothing is sent to a provider: `ready` means that the
//! local settings are complete, not that a provider accepted anything.

use std::{collections::BTreeSet, ffi::OsString, sync::Arc};

use axum::{
    Json, Router,
    extract::State,
    http::header,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Serialize;
use zipthink_core::{
    InstallationConfig,
    capability::{Feature, Registry, Transform},
    config::{
        ConnectionReadiness, CredentialStatus, LOCAL_PROVIDER, MOCK_PROVIDER, OPENAI_PROVIDER,
    },
    envelope::Protocol,
    policy::{Storage, Usd},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Ready,
    MissingCredential,
    Disabled,
}

#[derive(Serialize)]
struct Connection {
    alias: String,
    auth_kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    env_name: Option<String>,
    /// Set if the connection is the kind `openai` names: it serves Chat
    /// Completions, and unless local also Responses, not Messages.
    #[serde(skip_serializing_if = "Option::is_none")]
    protocol: Option<Protocol>,
    /// A runtime on this machine. Its readiness is checked before each send,
    /// not here.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    local: bool,
    status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
}

/// One client protocol of the gateway.
#[derive(Serialize)]
struct Route {
    protocol: &'static str,
    path: &'static str,
    status: Status,
    /// The variable that holds the project key a client sends.
    #[serde(skip_serializing_if = "Option::is_none")]
    env_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
}

#[derive(Serialize)]
struct Capability {
    id: String,
    provider: String,
    model: String,
    protocol: Protocol,
    endpoint: String,
    api_version: String,
    features: BTreeSet<Feature>,
    native: bool,
    allow: BTreeSet<Transform>,
    reason: String,
    fixture_id: String,
    disabled: bool,
}

#[derive(Serialize)]
struct Connections {
    items: Vec<Connection>,
}

#[derive(Serialize)]
struct Capabilities {
    protocols: Vec<Route>,
    items: Vec<Capability>,
}

struct Public {
    connections: Connections,
    capabilities: Capabilities,
}

/// The routes, for [`Gateway::control_routes`](crate::Gateway::control_routes).
/// The answers are fixed here, as the settings and variables are read at start.
/// `native_open` is whether a project key is configured.
pub fn connection_routes(
    config: &InstallationConfig,
    registry: &Registry,
    env: &dyn Fn(&str) -> Option<OsString>,
    native_open: bool,
) -> Router {
    let public = Public {
        connections: Connections {
            items: config
                .readiness(registry, env)
                .into_iter()
                .map(|found| connection(config, found))
                .collect(),
        },
        capabilities: Capabilities {
            protocols: protocols(config, native_open),
            items: registry
                .rows()
                .map(|row| Capability {
                    id: row.id.clone(),
                    provider: row.key.provider.clone(),
                    model: row.key.model.clone(),
                    protocol: row.key.protocol,
                    endpoint: row.key.endpoint.clone(),
                    api_version: row.key.api_version.clone(),
                    features: row.key.features.clone(),
                    native: row.native,
                    allow: row.allow.clone(),
                    reason: row.reason.as_str().into(),
                    fixture_id: row.fixture_id.clone(),
                    disabled: row.disabled,
                })
                .collect(),
        },
    };
    Router::new()
        .route(
            "/connections",
            get(|State(p): State<Arc<Public>>| async move { no_store(&p.connections) }),
        )
        .route(
            "/capabilities",
            get(|State(p): State<Arc<Public>>| async move { no_store(&p.capabilities) }),
        )
        .with_state(Arc::new(public))
}

fn no_store(body: &impl Serialize) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

/// The status, with the first thing that stops a request.
fn connection(config: &InstallationConfig, found: ConnectionReadiness) -> Connection {
    let listed = config.connection(&found.alias);
    let provider = found.provider.as_str();
    let mock = provider == MOCK_PROVIDER;
    let storage = config.effective_policy().policy().storage;
    let local = provider == LOCAL_PROVIDER;
    // A local runtime is reached as the OpenAI connection, for chat only.
    let openai = provider == OPENAI_PROVIDER || local;
    let chat_one = config.openai.as_ref().map(|alias| alias.as_str());
    let named = chat_one == Some(found.alias.as_str());
    // `openai` names the connection of its own protocols, apart from `selected`.
    let unused = if openai {
        (!named).then_some("not_the_openai_connection")
    } else {
        let selected = found.alias == config.selected.as_str();
        (!selected && !(mock && named)).then_some("not_selected")
    };
    let supported = ["anthropic", OPENAI_PROVIDER, LOCAL_PROVIDER];
    let (status, reason) = if !mock && !supported.contains(&provider) {
        (Status::Disabled, Some("provider_not_supported"))
    } else if found.status == CredentialStatus::Unsupported {
        (Status::Disabled, Some("unsupported_auth"))
    } else if found.status == CredentialStatus::Missing {
        (Status::MissingCredential, Some("variable_unset"))
    } else {
        // The mock needs no address: the gateway runs it.
        let no_address = !mock && listed.is_some_and(|c| c.base_url.is_none());
        let problem = found
            .endpoint_problem
            .or(no_address.then_some("no_base_url"))
            .or(found.policy_problem)
            .or(
                (!mock && !local && config.project_spend_limit == Usd::default())
                    .then_some("zero_spend_limit"),
            )
            .or(found.model_problem)
            .or((storage == Storage::None).then_some("storage_none"))
            .or(unused);
        match problem {
            Some(problem) => (Status::Disabled, Some(problem)),
            None => (Status::Ready, None),
        }
    };
    Connection {
        alias: found.alias,
        auth_kind: found.auth_kind.as_str(),
        env_name: found.env_name,
        protocol: openai.then_some(Protocol::OpenaiChatCompletions),
        local,
        status,
        reason,
    }
}

fn protocols(config: &InstallationConfig, native_open: bool) -> Vec<Route> {
    let served = |protocol, path| Route {
        protocol,
        path,
        status: if native_open {
            Status::Ready
        } else {
            Status::MissingCredential
        },
        env_name: config.api_key_env.clone(),
        reason: (!native_open).then_some("project_key_unset"),
    };
    // Both OpenAI protocols go to the connection `openai` names.
    let openai = |protocol, path| match config.openai {
        Some(_) => served(protocol, path),
        None => Route {
            protocol,
            path,
            status: Status::Disabled,
            env_name: None,
            reason: Some("no_openai_connection"),
        },
    };
    let named = config.openai.as_ref();
    let local = named
        .and_then(|alias| config.connection(alias.as_str()))
        .is_some_and(|c| c.provider.as_str() == LOCAL_PROVIDER);
    let responses = match local {
        false => openai("openai_responses", "/v1/responses"),
        true => Route {
            protocol: "openai_responses",
            path: "/v1/responses",
            status: Status::Disabled,
            env_name: None,
            reason: Some("local_connection_chat_only"),
        },
    };
    vec![
        served("anthropic_messages", "/v1/messages"),
        openai("openai_chat_completions", "/v1/chat/completions"),
        responses,
    ]
}
