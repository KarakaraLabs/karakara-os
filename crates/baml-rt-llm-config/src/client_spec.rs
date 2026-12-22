// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! Turns a configured client into the arguments of its BAML v1 client constructor.
//!
//! BAML v1 clients are ordinary values built by calling a constructor such as
//! `openai.OpenRouterClient.new(...)`. This module picks the constructor and maps the string
//! options stored in [`LlmClientConfig`] onto its typed parameters. The runtime then builds the
//! client and passes it to one call.

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value};

use crate::{
    config::{ClientDef, LlmClientConfig, LlmProvider},
    provider_requirements::provider_requires_base_url,
    secret_resolver::{SecretResolver, placeholder_to_key, strip_placeholder_prefix},
};

/// How a configured string option is read before it reaches the constructor.
#[derive(Clone, Copy)]
enum OptionKind {
    Text,
    Number,
    Json,
}

/// Constructor parameters every provider has.
const COMMON_PARAMS: &[(&str, OptionKind)] = &[
    ("model", OptionKind::Text),
    ("temperature", OptionKind::Number),
    ("top_p", OptionKind::Number),
    ("headers", OptionKind::Json),
    ("query_params", OptionKind::Json),
    ("request_body", OptionKind::Json),
];

/// Everything needed to build one BAML v1 client for one call.
#[derive(Clone)]
pub struct LlmClientSpec {
    /// Client name from the config, for provenance and logs.
    pub name: String,
    pub provider: LlmProvider,
    /// Constructor arguments keyed by parameter name. May hold a resolved API key.
    pub arguments: Map<String, Value>,
    /// Total attempts when the client has a retry policy.
    pub max_attempts: Option<u32>,
    /// Names (never values) of the secrets resolved into `arguments`.
    pub secret_keys_accessed: Vec<String>,
}

impl std::fmt::Debug for LlmClientSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `arguments` can hold an API key, so only the parameter names are printed.
        f.debug_struct("LlmClientSpec")
            .field("name", &self.name)
            .field("provider", &self.provider)
            .field("arguments", &self.arguments.keys().collect::<Vec<_>>())
            .field("max_attempts", &self.max_attempts)
            .field("secret_keys_accessed", &self.secret_keys_accessed)
            .finish()
    }
}

impl LlmClientSpec {
    /// Build the spec for `client_name`, resolving `env.X` / `vault:X` placeholders.
    pub fn from_config(
        config: &LlmClientConfig,
        client_name: &str,
        secret_resolver: &dyn SecretResolver,
    ) -> Result<Self> {
        let client = config
            .get_client(client_name)
            .with_context(|| format!("LLM client '{client_name}' is not configured"))?;
        let mut spec = Self {
            name: client_name.to_string(),
            provider: client.provider,
            arguments: Map::new(),
            max_attempts: max_attempts(config, client)?,
            secret_keys_accessed: Vec::new(),
        };

        let mut extra_body = Map::new();
        for (option, raw) in &client.options {
            // The host denies BAML file access, so these could only fail once a call is made.
            ensure!(
                !matches!(option.as_str(), "credentials_file" | "profile"),
                "LLM client '{client_name}' option '{option}' reads a file, which is not allowed; \
                 configure the credentials as secrets"
            );
            let value = if strip_placeholder_prefix(raw).is_some() {
                // Never leave a missing or blank secret out: BAML would fall back to the provider's
                // usual key and could send it to this client's `base_url`.
                let secret = secret_resolver
                    .resolve(raw)
                    .map(|secret| secret.into_string())
                    .filter(|secret| !secret.trim().is_empty())
                    .with_context(|| {
                        format!(
                            "LLM client '{client_name}' option '{option}': secret '{raw}' is not set"
                        )
                    })?;
                spec.secret_keys_accessed
                    .push(placeholder_to_key(raw).to_string());
                secret
            } else {
                raw.clone()
            };
            match constructor_param(client.provider, option) {
                Some((param, kind)) => {
                    let value = parse_option(kind, &value)
                        .with_context(|| format!("LLM client '{client_name}' option '{option}'"))?;
                    spec.arguments.insert(param.to_string(), value);
                }
                // Options the constructor does not name are provider request-body fields.
                None => {
                    let value = serde_json::from_str(&value).unwrap_or(Value::String(value));
                    extra_body.insert(option.clone(), value);
                }
            }
        }
        spec.secret_keys_accessed.sort_unstable();
        spec.secret_keys_accessed.dedup();

        if !spec.arguments.contains_key("model") {
            let model = default_model(client.provider)
                .with_context(|| format!("LLM client '{client_name}' must set model"))?;
            spec.arguments
                .insert("model".to_string(), Value::String(model));
        }
        if !extra_body.is_empty() {
            match spec
                .arguments
                .entry("request_body")
                .or_insert_with(|| Value::Object(Map::new()))
            {
                Value::Object(body) => body.extend(extra_body),
                _ => bail!("LLM client '{client_name}' option 'request_body' must be an object"),
            }
        }
        ensure!(
            !provider_requires_base_url(client.provider.as_str())
                || spec.arguments.contains_key("base_url"),
            "LLM client '{client_name}' must set base_url"
        );
        Ok(spec)
    }

    /// Qualified name of the BAML v1 constructor for this provider.
    #[must_use]
    pub fn constructor(&self) -> &'static str {
        match self.provider {
            LlmProvider::Openai | LlmProvider::OpenaiBase => "openai.ChatClient.new",
            LlmProvider::OpenaiGeneric => "openai.GenericClient.new",
            LlmProvider::OpenaiResponses => "openai.ResponsesClient.new",
            LlmProvider::AzureOpenai => "openai.AzureClient.new",
            LlmProvider::Ollama => "openai.OllamaClient.new",
            LlmProvider::Openrouter => "openai.OpenRouterClient.new",
            LlmProvider::Anthropic => "anthropic.Client.new",
            LlmProvider::GoogleAi => "google.GeminiClient.new",
            LlmProvider::Vertex => "google.VertexClient.new",
            LlmProvider::AwsBedrock => "aws.BedrockClient.new",
        }
    }
}

/// A policy sets only the number of attempts; BAML chooses the backoff.
fn max_attempts(config: &LlmClientConfig, client: &ClientDef) -> Result<Option<u32>> {
    let Some(name) = client.retry_policy.as_deref() else {
        return Ok(None);
    };
    let policy = config.retry_policies.get(name).with_context(|| {
        format!(
            "LLM client '{}' references unknown retry policy '{name}'",
            client.name
        )
    })?;
    Ok(Some(policy.max_retries.saturating_add(1)))
}

/// Constructor parameter for a configured option, or `None` when it belongs in the request body.
fn constructor_param(provider: LlmProvider, option: &str) -> Option<(&str, OptionKind)> {
    use OptionKind::{Json, Number, Text};
    if let Some(common) = COMMON_PARAMS.iter().find(|(name, _)| *name == option) {
        return Some(*common);
    }
    let kind = match (provider, option) {
        (LlmProvider::AwsBedrock, "api_key") => return Some(("access_key_id", Text)),
        (LlmProvider::AwsBedrock, "base_url") => return Some(("endpoint_url", Text)),
        (
            LlmProvider::AwsBedrock,
            "region" | "access_key_id" | "secret_access_key" | "session_token" | "endpoint_url",
        ) => Text,
        (LlmProvider::AwsBedrock, "max_tokens") => Number,
        (LlmProvider::AwsBedrock, "stop_sequences") => Json,
        (LlmProvider::AwsBedrock, _) => return None,
        (_, "api_key" | "base_url") => Text,
        (LlmProvider::OpenaiResponses, "max_output_tokens") => Number,
        (LlmProvider::OpenaiResponses, "reasoning_effort" | "reasoning_summary" | "verbosity") => {
            Text
        }
        (LlmProvider::OpenaiResponses, _) => return None,
        (LlmProvider::AzureOpenai, "resource_name" | "deployment_id" | "api_version") => Text,
        (
            LlmProvider::Openai | LlmProvider::OpenaiBase | LlmProvider::AzureOpenai,
            "max_completion_tokens",
        ) => Number,
        (
            LlmProvider::Openai
            | LlmProvider::OpenaiBase
            | LlmProvider::OpenaiGeneric
            | LlmProvider::AzureOpenai
            | LlmProvider::Ollama
            | LlmProvider::Openrouter,
            "max_tokens" | "seed",
        ) => Number,
        (
            LlmProvider::Openai
            | LlmProvider::OpenaiBase
            | LlmProvider::OpenaiGeneric
            | LlmProvider::AzureOpenai
            | LlmProvider::Ollama
            | LlmProvider::Openrouter,
            "stop",
        ) => Json,
        (LlmProvider::Anthropic, "max_tokens" | "top_k") => Number,
        (LlmProvider::Anthropic, "stop_sequences") => Json,
        (LlmProvider::GoogleAi | LlmProvider::Vertex, "max_output_tokens" | "top_k") => Number,
        (LlmProvider::GoogleAi | LlmProvider::Vertex, "stop_sequences") => Json,
        (LlmProvider::Vertex, "project_id" | "location" | "credentials_json") => Text,
        _ => return None,
    };
    Some((option, kind))
}

fn parse_option(kind: OptionKind, raw: &str) -> Result<Value> {
    match kind {
        OptionKind::Text => Ok(Value::String(raw.to_string())),
        OptionKind::Number => {
            let value: Value = serde_json::from_str(raw.trim()).context("expected a number")?;
            ensure!(value.is_number(), "expected a number");
            Ok(value)
        }
        OptionKind::Json => serde_json::from_str(raw).context("expected JSON"),
    }
}

fn default_model(provider: LlmProvider) -> Option<String> {
    match provider {
        // OpenRouter and openai-generic both route through OpenRouter: use the env-controlled
        // test model so CI can swap it (see crate::test_model and issue #429).
        LlmProvider::Openrouter | LlmProvider::OpenaiGeneric => Some(crate::test_model_default()),
        LlmProvider::Openai
        | LlmProvider::OpenaiBase
        | LlmProvider::OpenaiResponses
        | LlmProvider::AzureOpenai
        | LlmProvider::Ollama => Some("gpt-4o-mini".to_string()),
        LlmProvider::Anthropic => Some("claude-3-5-sonnet-20241022".to_string()),
        LlmProvider::GoogleAi | LlmProvider::Vertex => Some("gemini-2.0-flash".to_string()),
        // Bedrock model ids are account- and region-specific.
        LlmProvider::AwsBedrock => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_json::json;

    use super::*;
    use crate::{
        provider_requirements::DEFAULT_OPENROUTER_BASE_URL, secret_resolver::EmptySecretResolver,
    };

    fn openrouter_client(options: &[(&str, &str)]) -> LlmClientSpec {
        let client = ClientDef {
            name: "Default".to_string(),
            provider: LlmProvider::Openrouter,
            options: options
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
            retry_policy: None,
        };
        let mut config = LlmClientConfig {
            default: "Default".to_string(),
            clients: HashMap::from([("Default".to_string(), client)]),
            ..Default::default()
        };
        config.normalize(); // OpenRouter gets base_url at config level, not when building a client.
        LlmClientSpec::from_config(&config, "Default", &EmptySecretResolver).unwrap()
    }

    /// Config → client substitution: the configured "Default" client yields a spec the host can
    /// use in place of the client the schema declares.
    #[test]
    fn client_from_config_substitutes_default_client() {
        let spec = openrouter_client(&[("model", "openai/gpt-4o-mini"), ("api_key", "sk-test")]);
        assert_eq!(spec.name, "Default");
        assert_eq!(spec.constructor(), "openai.OpenRouterClient.new");
    }

    /// Regression: a user-declared `model` must never be replaced by the provider default.
    #[test]
    fn client_preserves_user_declared_model() {
        let spec = openrouter_client(&[("model", "openai/gpt-4o-mini"), ("api_key", "sk-test")]);
        assert_eq!(spec.arguments["model"], "openai/gpt-4o-mini");
        assert_eq!(spec.arguments["api_key"], "sk-test");
        assert_eq!(spec.arguments["base_url"], DEFAULT_OPENROUTER_BASE_URL);
    }

    /// Regression: arbitrary user-declared options must survive, whether the constructor names
    /// them or they are provider request-body fields.
    #[test]
    fn client_preserves_arbitrary_user_options() {
        let spec = openrouter_client(&[
            ("model", "openai/gpt-4o-mini"),
            ("api_key", "sk-test"),
            ("temperature", "0.2"),
            ("route", "fallback"),
        ]);
        // Compared as f64: serde_json/arbitrary_precision keeps the source text.
        assert_eq!(spec.arguments["temperature"].as_f64(), Some(0.2));
        assert_eq!(spec.arguments["request_body"], json!({"route": "fallback"}));
    }

    #[test]
    fn client_preserves_user_headers() {
        let spec = openrouter_client(&[
            ("api_key", "sk-test"),
            ("headers", r#"{"X-Title":"karakara"}"#),
        ]);
        assert_eq!(spec.arguments["headers"], json!({"X-Title": "karakara"}));
    }

    #[test]
    fn client_falls_back_to_provider_default_when_model_missing() {
        let spec = openrouter_client(&[("api_key", "sk-test")]);
        assert_eq!(spec.arguments["model"], crate::test_model_default());
    }
}
