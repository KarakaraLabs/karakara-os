// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
//
// SPDX-License-Identifier: Apache-2.0

//! Where BAML's `env.X` references to LLM API keys are resolved.

/// Env-key names used for LLM API keys (mapped in secret_mapping with scope_type "llm").
///
/// Agent BAML can read the ones its source names, plus `BAML_TEST_MODEL`. Any other `env.X` is
/// unset.
pub const LLM_SECRET_KEYS: &[&str] = &[
    "OPENROUTER_API_KEY",
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "GOOGLE_API_KEY",
];

/// Resolves LLM API keys (e.g. from fnox + llm mapping), never from the process environment.
///
/// When a key is mapped for the given scope, returns `Some((api_key_value, registered_key))`.
/// The `registered_key` is recorded for provenance (`secret_keys_accessed`).
pub trait LlmSecretResolver: Send + Sync {
    /// Resolve an LLM env key for the given scope (the engine always passes "default").
    /// Returns (secret_value, registered_key_for_provenance) when mapped.
    fn resolve_llm_api_key(&self, scope_id: &str, env_key: &str) -> Option<(String, String)>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn llm_secret_keys_contains_expected() {
        assert!(LLM_SECRET_KEYS.contains(&"OPENAI_API_KEY"));
        assert!(LLM_SECRET_KEYS.contains(&"ANTHROPIC_API_KEY"));
        assert!(LLM_SECRET_KEYS.contains(&"OPENROUTER_API_KEY"));
        assert!(LLM_SECRET_KEYS.contains(&"GOOGLE_API_KEY"));
    }
}
