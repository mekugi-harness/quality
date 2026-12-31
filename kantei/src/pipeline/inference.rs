//! Provider and profile settings shared by the two online commands.
use super::{PreflightError, build_routing_info};
use crate::auth::{self, ResolvedAuth, ServiceTier};
use crate::backend::{Backend, resolve_run_settings};
use crate::config::{self, InferenceConfig};
use crate::types::{RoutingInfo, StageDiagnostic};
use anyhow::{Context, Result};
use clap::Args;
use std::path::PathBuf;

#[derive(Args, Debug, Clone)]
pub struct ReviewArgs {
    /// Task and scope file in JSON or Markdown
    #[arg(long)]
    pub pr_context: Option<PathBuf>,
    /// Save stage replies and the report to a new private JSONL file outside the repository
    #[arg(long, value_name = "PATH")]
    pub transcript: Option<PathBuf>,
    /// Inference backend (overrides .kantei.toml [inference]; built-in default: openai)
    #[arg(long, value_enum)]
    pub backend: Option<Backend>,
    /// Fallback backend if the primary hits a 429 before producing results
    #[arg(long, value_enum)]
    pub fallback_backend: Option<Backend>,
    /// Harness profile name (reads ${CODEX_HOME:-~/.codex}/<profile>.config.toml on openai or ${CLAUDE_CONFIG_DIR:-~/.claude}/<profile>.settings.json on claude)
    #[arg(short = 'p', long)]
    pub profile: Option<String>,
    /// Primary model (overrides [inference].model; defaults to harness config or built-in fallback: gpt-6.3-astra or opus)
    #[arg(long)]
    pub model: Option<String>,
    /// Reasoning effort (overrides [inference].thinking_effort; built-in fallback: medium on openai, high on claude)
    #[arg(long)]
    pub thinking_effort: Option<String>,
    /// Provider tier (overrides [inference].service_tier; built-in fallback: fast on openai, default on claude)
    #[arg(long, value_enum)]
    pub service_tier: Option<ServiceTier>,
    /// Post-preflight review budget in seconds (minimum 30; overrides [budgets].timeout_secs; default: 420)
    #[arg(long)]
    pub timeout_secs: Option<u64>,
    /// Override the LLM API base URL (OpenAI/Codex base URL on openai, or ANTHROPIC_BASE_URL on claude)
    #[arg(long)]
    pub base_url: Option<String>,
    /// Explicit path to the claude CLI executable when using the Claude backend (overrides CLAUDE_CODE_EXECUTABLE and PATH)
    #[arg(long)]
    pub claude_bin: Option<String>,
}

pub(super) struct Provider {
    pub auth: ResolvedAuth,
    pub routing: RoutingInfo,
    pub service_tier: ServiceTier,
    fallback_backend: Option<Backend>,
    claude_bin: Option<String>,
}

impl ReviewArgs {
    pub(super) fn timeout(&self, budgets: &config::BudgetsConfig) -> u64 {
        self.timeout_secs
            .or(budgets.timeout_secs)
            .unwrap_or(config::DEFAULT_TIMEOUT_SECS)
            .max(30)
    }

    pub(super) fn resolve(
        &self,
        configured: InferenceConfig,
        falsifier_model: Option<String>,
    ) -> Result<Provider> {
        self.provider(configured, falsifier_model)
            .map_err(|err| PreflightError(format!("kantei config error: {err:#}")).into())
    }

    fn provider(
        &self,
        configured: InferenceConfig,
        falsifier_model: Option<String>,
    ) -> Result<Provider> {
        let configured_backend = configured.backend.unwrap_or(Backend::Openai);
        let backend = self.backend.unwrap_or(configured_backend);
        let fallback_backend = self
            .fallback_backend
            .or(configured.fallback_backend)
            .filter(|fb| *fb != backend);
        // Settings for one provider cannot serve as defaults for another.
        let configured = if backend == configured_backend {
            configured
        } else {
            InferenceConfig::default()
        };
        let profile = self.profile.as_deref().or(configured.profile.as_deref());
        let defaults = match profile {
            Some(name) => auth::load_harness_profile_defaults(backend, name)?,
            None => auth::HarnessProfileDefaults::default(),
        };
        // An explicitly selected profile outranks repository defaults.
        let (model, effort, tier) = if self.profile.is_some() {
            (
                defaults.model.or(configured.model),
                defaults.thinking_effort.or(configured.thinking_effort),
                defaults.service_tier.or(configured.service_tier),
            )
        } else {
            (
                configured.model.or(defaults.model),
                configured.thinking_effort.or(defaults.thinking_effort),
                configured.service_tier.or(defaults.service_tier),
            )
        };
        let (model, effort, service_tier) = resolve_run_settings(
            backend,
            self.model.clone().or(model),
            self.thinking_effort.clone().or(effort),
            self.service_tier.or(tier).or(defaults
                .uses_custom_provider
                .then_some(ServiceTier::Default)),
        )?;
        let falsifier_model = falsifier_model.or(configured.falsifier_model);
        let routing = build_routing_info(
            backend,
            &model,
            falsifier_model.as_deref().unwrap_or(&model),
            effort.as_deref(),
            service_tier,
        );
        let auth = auth::resolve_auth(
            backend,
            self.base_url.as_deref(),
            self.claude_bin.as_deref(),
            profile,
        )?;
        Ok(Provider {
            auth,
            routing,
            service_tier,
            fallback_backend,
            claude_bin: self.claude_bin.clone(),
        })
    }
}

impl Provider {
    pub(super) fn switch_backend(&mut self, diagnostics: &mut Vec<StageDiagnostic>) -> bool {
        let Some(next) = self.fallback_backend.take() else {
            return false;
        };
        let previous = self.auth.backend().as_str();
        let message = format!("primary backend '{previous}' hit 429 rate/usage limit");
        let setup = || -> Result<_> {
            let auth = auth::resolve_auth(next, None, self.claude_bin.as_deref(), None)
                .context("fallback auth unavailable")?;
            let (model, effort, tier) = resolve_run_settings(next, None, None, None)?;
            let routing = build_routing_info(next, &model, &model, effort.as_deref(), tier);
            Ok((auth, routing, tier))
        };
        match setup() {
            Ok((auth, routing, tier)) => {
                let message = format!(
                    "{message}; switched to fallback backend '{}' (model={}, tier={})",
                    next.as_str(),
                    routing.critic_model,
                    tier.as_cli_str()
                );
                eprintln!("kantei: {message}");
                diagnostics.push(StageDiagnostic::new("backend_fallback", "warning", message));
                self.auth = auth;
                self.routing = routing;
                self.service_tier = tier;
                true
            }
            Err(err) => {
                diagnostics.push(StageDiagnostic::new(
                    "backend_fallback",
                    "error",
                    format!("{message}; {}: {err:#}", next.as_str()),
                ));
                false
            }
        }
    }
}
