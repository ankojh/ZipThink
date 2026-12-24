//! Whether each configured connection could be used, judged without a network.

use std::ffi::OsString;

use serde::Serialize;

use super::{AuthKind, Connection, InstallationConfig, MOCK_PROVIDER};
use crate::{capability::Registry, policy::Usd};

/// What is known about a connection's credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialStatus {
    NotRequired,
    /// The variable is unset or empty.
    Missing,
    /// The provider or auth kind is not supported.
    Unsupported,
    /// The variable is set. Nothing has checked its value.
    PresentUnverified,
    /// Accepted by the provider. Only an explicit network check may report it.
    Verified,
}

/// One connection's offline diagnosis. It holds no credential material.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectionReadiness {
    pub alias: String,
    pub provider: String,
    pub auth_kind: AuthKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_name: Option<String>,
    pub models: Vec<String>,
    pub status: CredentialStatus,
    /// Why the destination may not be used, if it may not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint_problem: Option<&'static str>,
    /// Why the installation policy does not permit it, if it does not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_problem: Option<&'static str>,
    /// Why no listed model can be used, if none can.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_problem: Option<&'static str>,
    /// A limit on what is certified. It does not disable the connection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_warning: Option<&'static str>,
}

impl ConnectionReadiness {
    pub fn usable(&self) -> bool {
        matches!(
            self.status,
            CredentialStatus::NotRequired
                | CredentialStatus::PresentUnverified
                | CredentialStatus::Verified
        ) && self.endpoint_problem.is_none()
            && self.policy_problem.is_none()
            && self.model_problem.is_none()
    }
}

impl InstallationConfig {
    /// Diagnoses every connection in file order. `env` is asked only for the
    /// configured variable names, and only whether each value is empty.
    pub fn readiness(
        &self,
        registry: &Registry,
        env: &dyn Fn(&str) -> Option<OsString>,
    ) -> Vec<ConnectionReadiness> {
        self.connections
            .iter()
            .map(|c| self.diagnose(c, registry, env))
            .collect()
    }

    fn diagnose(
        &self,
        connection: &Connection,
        registry: &Registry,
        env: &dyn Fn(&str) -> Option<OsString>,
    ) -> ConnectionReadiness {
        let provider = connection.provider.as_str();
        let mock = provider == MOCK_PROVIDER;
        let supported = match provider {
            MOCK_PROVIDER => connection.auth == AuthKind::None,
            "anthropic" => matches!(connection.auth, AuthKind::ApiKey | AuthKind::Bearer),
            _ => false,
        };
        let status = if !supported {
            CredentialStatus::Unsupported
        } else {
            match &connection.env {
                None => CredentialStatus::NotRequired,
                Some(name) if env(name).is_some_and(|value| !value.is_empty()) => {
                    CredentialStatus::PresentUnverified
                }
                Some(_) => CredentialStatus::Missing,
            }
        };
        // Plain HTTP is for a local mock only.
        let endpoint_problem = connection
            .base_url
            .as_ref()
            .filter(|url| !url.https && !(mock && url.is_loopback()))
            .map(|_| "https_required");

        let policy = self.effective_policy().policy();
        let policy_problem = if !policy.allowed_connections.contains(&connection.alias) {
            Some("not_allowed_by_policy")
        } else if !mock && policy.max_spend == Usd::default() {
            Some("zero_spend_limit")
        } else {
            None
        };

        let certified = connection
            .models
            .iter()
            .all(|model| registry.pin(provider, model.as_str()).is_some());
        let (model_problem, model_warning) = if connection.models.is_empty() {
            (Some("no_models_listed"), None)
        } else if mock && !certified {
            (Some("unknown_mock_model"), None)
        } else if mock {
            (None, Some("mock_evidence_only"))
        } else if !certified {
            (None, Some("no_certified_model"))
        } else {
            (None, None)
        };

        ConnectionReadiness {
            alias: connection.alias.as_str().into(),
            provider: provider.into(),
            auth_kind: connection.auth,
            env_name: connection.env.clone(),
            models: connection
                .models
                .iter()
                .map(|m| m.as_str().into())
                .collect(),
            status,
            endpoint_problem,
            policy_problem,
            model_problem,
            model_warning,
        }
    }
}
