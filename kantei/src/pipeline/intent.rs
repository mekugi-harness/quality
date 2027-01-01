//! Review the proposed outcome before there is a diff to inspect.
mod rollout;
use super::inference::{InferenceArgs, Provider};
use super::{PreflightError, SCHEMA_VERSION, is_rate_limit_error, response_json};
use crate::prompts::{self, StagePrompt};
use crate::runner::{self, StageConfig, StageScope, StageSession};
use crate::types::{StageDiagnostic, UsageSummary};
use anyhow::{Context, Result, ensure};
use rollout::{Harness, Message, Role, Rollout};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt::Write;
use std::time::Instant;

// Only message text, authorship, source numbers and drafts go to inference.
#[derive(Serialize)]
struct Texts {
    #[serde(skip)]
    harness: Harness,
    messages: Vec<Message>,
    documents: Vec<String>,
}

impl Texts {
    fn read(paths: &[String]) -> Result<Self> {
        ensure!(
            paths.iter().filter(|p| *p == "-").count() <= 1,
            "only one document can use stdin (-)"
        );
        let Rollout { harness, messages } = Rollout::load()?;
        let mut documents = Vec::new();
        for path in paths {
            let text = if path == "-" {
                std::io::read_to_string(std::io::stdin().lock())
            } else {
                std::fs::read_to_string(path)
            }
            .with_context(|| format!("read UTF-8 document {path}"))?;
            ensure!(!text.trim().is_empty(), "empty document: {path}");
            documents.push(text);
        }
        Ok(Self {
            harness,
            messages,
            documents,
        })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Citation {
    source: usize,
    quote: String,
    #[serde(skip_deserializing)]
    line: usize,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    role: Option<Role>,
}

impl Citation {
    fn locate(&mut self, text: &str, label: &str) -> Result<()> {
        ensure!(!self.quote.trim().is_empty(), "empty {label} quote");
        let start = text
            .find(&self.quote)
            .with_context(|| format!("quote not found in {label} {}", self.source))?;
        self.line = 1 + text[..start].bytes().filter(|&b| b == b'\n').count();
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Finding {
    kind: String,
    messages: Vec<Citation>,
    documents: Vec<Citation>,
    impact: String,
    correction: String,
}

impl Finding {
    fn verify(value: Value, texts: &Texts) -> Result<Self> {
        // Serde also accepts positional arrays for structs. A finding and
        // each citation must name their fields, as required by the schema.
        ensure!(value.is_object(), "expected a finding object");
        for key in ["messages", "documents"] {
            ensure!(
                value[key]
                    .as_array()
                    .is_some_and(|v| v.iter().all(Value::is_object)),
                "expected an array of citation objects in {key}"
            );
        }
        let mut finding: Self = serde_json::from_value(value)?;
        ensure!(
            prompts::INTENT_KINDS.contains(&finding.kind.as_str()),
            "invalid finding kind"
        );
        ensure!(
            finding.kind == "omission" || !finding.documents.is_empty(),
            "missing document evidence"
        );
        ensure!(
            !finding.impact.trim().is_empty() && !finding.correction.trim().is_empty(),
            "missing impact or correction"
        );
        for citation in &mut finding.messages {
            let index = texts
                .messages
                .binary_search_by_key(&citation.source, |m| m.source)
                .map_err(|_| anyhow::anyhow!("unknown message source {}", citation.source))?;
            let msg = &texts.messages[index];
            citation.locate(&msg.text, "message")?;
            citation.role = Some(msg.role);
        }
        ensure!(
            finding.messages.iter().any(|c| c.role == Some(Role::User)),
            "missing user evidence"
        );
        for citation in &mut finding.documents {
            let text = citation
                .source
                .checked_sub(1)
                .and_then(|i| texts.documents.get(i))
                .with_context(|| format!("unknown document source {}", citation.source))?;
            citation.locate(text, "document")?;
        }
        Ok(finding)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    findings: Vec<Value>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IntentVerdict {
    Aligned,
    Drift,
    Incomplete,
}

#[derive(Serialize)]
pub struct IntentReport {
    schema_version: &'static str,
    pub verdict: IntentVerdict,
    documents: Vec<String>,
    harness: Harness,
    user_messages: usize,
    assistant_messages: usize,
    backend: String,
    model: String,
    thinking_effort: String,
    service_tier: String,
    findings: Vec<Finding>,
    stage_diagnostics: Vec<StageDiagnostic>,
    usage: UsageSummary,
}

async fn assess(
    texts: &Texts,
    provider: &mut Provider,
    session: &StageSession,
    diagnostics: &mut Vec<StageDiagnostic>,
    timeout_secs: u64,
) -> Result<Reply> {
    let started = Instant::now();
    loop {
        let timeout_ms = timeout_secs
            .saturating_mul(1000)
            .saturating_sub(started.elapsed().as_millis() as u64);
        ensure!(timeout_ms >= 1000, "intent review deadline exhausted");
        let cfg = StageConfig {
            stage: "intent".into(),
            auth: provider.auth.clone(),
            model: provider.routing.critic_model.clone(),
            thinking_effort: provider.routing.critic_effort.clone(),
            service_tier: provider.service_tier,
            max_steps: 1,
            timeout_ms,
            prefix_ready: None,
            initial_turn_state: None,
        };
        let prompt = StagePrompt {
            user_input: serde_json::to_string(texts)?,
            stage_input: String::new(),
            role_instructions: String::new(),
            response_schema: prompts::intent_schema(),
        };
        let output =
            match runner::run_stage(&cfg, StageScope::Intent(session), prompt, String::new()).await
            {
                Err(err)
                    if is_rate_limit_error(&format!("{err:#}"))
                        && provider.switch_backend(diagnostics) =>
                {
                    continue;
                }
                result => result?,
            };
        ensure!(!output.budget_exhausted, "intent review budget exhausted");
        let body = response_json(&output.text);
        ensure!(body.starts_with('{'), "expected an intent response object");
        return serde_json::from_str(body).context("invalid intent response");
    }
}

impl IntentReport {
    pub async fn run(documents: Vec<String>, inference: InferenceArgs) -> Result<Self> {
        let (documents, texts) = tokio::task::spawn_blocking(move || {
            Texts::read(&documents).map(|texts| (documents, texts))
        })
        .await?
        .map_err(|err| PreflightError(format!("kantei intent: {err:#}")))?;
        let mut provider = inference.resolve(Default::default(), None)?;
        let session = StageSession::default();
        let mut diagnostics = Vec::new();
        let mut findings = Vec::new();
        let timeout = inference.timeout(&Default::default());
        match assess(&texts, &mut provider, &session, &mut diagnostics, timeout).await {
            Ok(reply) => {
                for (i, value) in reply.findings.into_iter().enumerate() {
                    match Finding::verify(value, &texts) {
                        Ok(finding) => findings.push(finding),
                        Err(err) => diagnostics.push(StageDiagnostic::new(
                            "intent",
                            "error",
                            format!("invalid findings[{i}]: {err:#}"),
                        )),
                    }
                }
            }
            Err(err) => {
                diagnostics.push(StageDiagnostic::new("intent", "error", format!("{err:#}")))
            }
        }
        let verdict = if diagnostics.iter().any(|d| d.status == "error") {
            IntentVerdict::Incomplete
        } else if findings.is_empty() {
            IntentVerdict::Aligned
        } else {
            IntentVerdict::Drift
        };
        let routing = provider.routing;
        let user_messages = texts
            .messages
            .iter()
            .filter(|m| m.role == Role::User)
            .count();
        Ok(Self {
            schema_version: SCHEMA_VERSION,
            verdict,
            documents,
            harness: texts.harness,
            user_messages,
            assistant_messages: texts.messages.len() - user_messages,
            backend: routing.backend,
            model: routing.critic_model,
            thinking_effort: routing.critic_effort,
            service_tier: routing.service_tier,
            findings,
            usage: session.usage.summarize(&mut diagnostics),
            stage_diagnostics: diagnostics,
        })
    }

    pub fn markdown(&self) -> String {
        let mut out = format!(
            "# kantei intent: {:?}\n\n- {:?} rollout: {} user, {} assistant messages\n- Documents: {}\n",
            self.verdict,
            self.harness,
            self.user_messages,
            self.assistant_messages,
            self.documents.join(", ")
        );
        writeln!(
            out,
            "- Model: {} / {} ({}, {})\n- Usage: {} tokens",
            self.backend,
            self.model,
            self.thinking_effort,
            self.service_tier,
            self.usage.total_tokens
        )
        .unwrap();
        for diagnostic in &self.stage_diagnostics {
            writeln!(out, "- {}: {}", diagnostic.status, diagnostic.message).unwrap();
        }
        for (i, f) in self.findings.iter().enumerate() {
            writeln!(out, "\n## {}. {}\n", i + 1, f.kind.replace('_', " ")).unwrap();
            for cite in &f.messages {
                let role = if cite.role == Some(Role::User) {
                    "User"
                } else {
                    "Assistant"
                };
                writeln!(out, "- {role} (rollout:{}): “{}”", cite.source, cite.quote).unwrap();
            }
            for cite in &f.documents {
                writeln!(
                    out,
                    "- Draft ({}:{}): “{}”",
                    self.documents[cite.source - 1],
                    cite.line,
                    cite.quote
                )
                .unwrap();
            }
            writeln!(
                out,
                "- Impact: {}\n- Correction: {}",
                f.impact, f.correction
            )
            .unwrap();
        }
        out
    }
}
