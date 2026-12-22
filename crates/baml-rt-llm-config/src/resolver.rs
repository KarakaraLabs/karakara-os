// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
//
// SPDX-License-Identifier: Apache-2.0

//! LlmClientResolver trait and StaticResolver implementation.

use std::sync::Arc;

use async_trait::async_trait;
use baml_rt_core::{Result, context};

use crate::{client_spec::LlmClientSpec, config::LlmClientConfig, secret_resolver::SecretResolver};

/// Resolves the LLM client for a BAML invocation from scope and function name.
/// The resolved client overrides the one the BAML function declares.
#[async_trait]
pub trait LlmClientResolver: Send + Sync {
    /// Resolve the client for this invocation. `None` keeps the declared client.
    async fn resolve(
        &self,
        scope: &context::RuntimeScope,
        function_name: &str,
    ) -> Result<Option<LlmClientSpec>>;
}

/// Static resolver: uses config overrides (agent package, agent_function) and default.
pub struct StaticResolver {
    config: Arc<LlmClientConfig>,
    secret_resolver: Arc<dyn SecretResolver>,
    /// Deployed agent package — keys `overrides.agent` (same as Settings / GET /agents).
    agent_package: Option<Arc<str>>,
}

impl StaticResolver {
    pub fn new(config: Arc<LlmClientConfig>, secret_resolver: Arc<dyn SecretResolver>) -> Self {
        Self::with_agent_package(config, secret_resolver, None::<&str>)
    }

    pub fn with_agent_package(
        config: Arc<LlmClientConfig>,
        secret_resolver: Arc<dyn SecretResolver>,
        agent_package: Option<impl Into<Arc<str>>>,
    ) -> Self {
        Self {
            config,
            secret_resolver,
            agent_package: agent_package.map(Into::into),
        }
    }
}

#[async_trait]
impl LlmClientResolver for StaticResolver {
    async fn resolve(
        &self,
        _scope: &context::RuntimeScope,
        function_name: &str,
    ) -> Result<Option<LlmClientSpec>> {
        let primary = self
            .config
            .resolve(self.agent_package.as_deref(), function_name);
        if primary.is_empty() {
            return Ok(None);
        }
        if !self.config.clients.contains_key(primary) {
            let available: Vec<&str> = self.config.clients.keys().map(String::as_str).collect();
            return Err(baml_rt_core::BamlRtError::InvalidArgument(format!(
                "LLM routing override references client '{primary}' which does not exist; \
                 available clients: {available:?}"
            )));
        }
        LlmClientSpec::from_config(self.config.as_ref(), primary, self.secret_resolver.as_ref())
            .map(Some)
            .map_err(|source| baml_rt_core::BamlRtError::LlmClientBuild { source })
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, sync::Arc};

    use baml_rt_core::{
        context::RuntimeScope,
        ids::{AgentId, ContextId, MessageId, UuidId},
    };

    use super::{LlmClientResolver, StaticResolver};
    use crate::{
        config::{ClientDef, LlmClientConfig},
        secret_resolver::EmptySecretResolver,
    };

    #[tokio::test]
    async fn static_resolver_returns_default_client() {
        let mut options = HashMap::new();
        options.insert("model".to_string(), "openai/gpt-4o-mini".to_string());
        options.insert("api_key".to_string(), "sk-test".to_string());
        let client = ClientDef {
            name: "Default".to_string(),
            provider: crate::config::LlmProvider::Openrouter,
            options,
            retry_policy: None,
        };
        let mut clients = HashMap::new();
        clients.insert("Default".to_string(), client);
        let mut config = LlmClientConfig {
            default: "Default".to_string(),
            clients,
            ..Default::default()
        };
        config.normalize();
        let resolver = StaticResolver::new(Arc::new(config), Arc::new(EmptySecretResolver));
        let scope = RuntimeScope::message_scope(
            ContextId::new(1, 1),
            AgentId::from_uuid(UuidId::parse_str("00000000-0000-0000-0000-000000000001").unwrap()),
            MessageId::from("msg-1"),
        );
        let client = resolver.resolve(&scope, "AddNumbers").await.unwrap();
        assert_eq!(client.expect("client").name, "Default");
    }

    #[tokio::test]
    async fn static_resolver_uses_agent_package_override_key() {
        let mut options = HashMap::new();
        options.insert("model".to_string(), "openai/gpt-4o-mini".to_string());
        options.insert("api_key".to_string(), "sk-test".to_string());
        let default_client = ClientDef {
            name: "Default".to_string(),
            provider: crate::config::LlmProvider::Openrouter,
            options: options.clone(),
            retry_policy: None,
        };
        let override_client = ClientDef {
            name: "Override".to_string(),
            provider: crate::config::LlmProvider::Openrouter,
            options,
            retry_policy: None,
        };
        let mut clients = HashMap::new();
        clients.insert("Default".to_string(), default_client);
        clients.insert("Override".to_string(), override_client);
        let mut overrides = crate::config::LlmOverrides::default();
        overrides
            .agent
            .insert("my-agent".to_string(), "Override".to_string());
        let mut config = LlmClientConfig {
            default: "Default".to_string(),
            clients,
            overrides,
            ..Default::default()
        };
        config.normalize();
        let resolver = StaticResolver::with_agent_package(
            Arc::new(config),
            Arc::new(EmptySecretResolver),
            Some("my-agent"),
        );
        let scope = RuntimeScope::message_scope(
            ContextId::new(1, 1),
            AgentId::from_uuid(UuidId::parse_str("00000000-0000-0000-0000-000000000001").unwrap()),
            MessageId::from("msg-1"),
        );
        let client = resolver.resolve(&scope, "AddNumbers").await.unwrap();
        assert_eq!(client.expect("client").name, "Override");
    }

    #[tokio::test]
    async fn static_resolver_errors_when_override_references_missing_client() {
        let mut options = HashMap::new();
        options.insert("model".to_string(), "openai/gpt-4o-mini".to_string());
        let client = ClientDef {
            name: "Default".to_string(),
            provider: crate::config::LlmProvider::Openrouter,
            options,
            retry_policy: None,
        };
        let mut clients = HashMap::new();
        clients.insert("Default".to_string(), client);
        let mut overrides = crate::config::LlmOverrides::default();
        overrides
            .agent
            .insert("my-agent".to_string(), "MissingClient".to_string());
        let mut config = LlmClientConfig {
            default: "Default".to_string(),
            clients,
            overrides,
            ..Default::default()
        };
        config.normalize();
        let resolver = StaticResolver::with_agent_package(
            Arc::new(config),
            Arc::new(EmptySecretResolver),
            Some("my-agent"),
        );
        let scope = RuntimeScope::message_scope(
            ContextId::new(1, 1),
            AgentId::from_uuid(UuidId::parse_str("00000000-0000-0000-0000-000000000001").unwrap()),
            MessageId::from("msg-1"),
        );
        let result = resolver.resolve(&scope, "AddNumbers").await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("MissingClient"), "got: {err}");
    }
}
