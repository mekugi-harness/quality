//! A design assessment on a pinned diff, without a correctness verdict.
use super::inference::ReviewArgs;
use super::plan::TargetOptions;
use super::{PreparedReview, ReviewKind, ReviewSnapshot, SCHEMA_VERSION, finish_approach};
use crate::approach::{self, ApproachOutcome};
use crate::git;
use crate::types::{
    ApproachFinding, ApproachMeta, ApproachMode, StageDiagnostic, TargetInfo, UsageSummary,
};
use anyhow::Result;
use serde::Serialize;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::Semaphore;

#[derive(Serialize)]
pub struct ChallengeReport {
    schema_version: &'static str,
    target: TargetInfo,
    backend: String,
    model: String,
    thinking_effort: String,
    service_tier: String,
    approach_findings: Vec<ApproachFinding>,
    approach_meta: ApproachMeta,
    stage_diagnostics: Vec<StageDiagnostic>,
    usage: UsageSummary,
}

impl ChallengeReport {
    pub async fn run(opts: TargetOptions, review: ReviewArgs) -> Result<Self> {
        let (target, mut config) = opts.resolve(None)?;
        let mut provider = review
            .inference
            .resolve(std::mem::take(&mut config.inference), None)?;
        let files =
            git::Snapshots::new(&opts.repo).changed_files(&target.base_sha, &target.head_sha)?;
        let transcript = review
            .transcript
            .start(
                &opts.repo,
                &target,
                "challenge",
                &[review.pr_context.as_deref()],
            )
            .await?;
        let mut diagnostics = Vec::new();
        let (outcome, usage) = if files.is_empty() {
            let mut skipped = ApproachOutcome::default();
            skipped.meta.gate.override_mode = ApproachMode::Always;
            skipped.meta.gate.reasons.push("empty_diff".into());
            (skipped, UsageSummary::default())
        } else {
            let timeout = review.inference.timeout(&config.budgets);
            let budget = approach::resolve_approach_budget(
                &config.budgets,
                config.budgets.critic_steps(None),
                config.budgets.falsifier_steps(None),
                timeout,
            );
            let head = target.clone();
            let transcript = transcript.clone();
            let PreparedReview {
                approach, evidence, ..
            } = tokio::task::spawn_blocking(move || {
                let diffs = git::diff_by_file(&opts.repo, &head.base_sha, &head.head_sha)?;
                ReviewSnapshot {
                    repo: opts.repo,
                    target: head,
                    config,
                    files,
                    diffs,
                    pr_context_path: review.pr_context,
                    transcript,
                }
                .prepare(ReviewKind::Challenge, budget)
            })
            .await??;
            diagnostics.push(evidence.diagnostic);
            let deadline = approach.deadline(Instant::now());
            let outcome = loop {
                let task = tokio::spawn(Arc::clone(&approach).run(
                    provider.auth.clone(),
                    provider.routing.clone(),
                    provider.service_tier,
                    deadline,
                    Arc::new(Semaphore::new(2)),
                    None,
                ));
                let outcome = finish_approach(deadline.into(), task, &approach).await;
                if !outcome.stage_a_rate_limited || !provider.switch_backend(&mut diagnostics) {
                    break outcome;
                }
            };
            if let Some(diag) = outcome.diagnostic() {
                diagnostics.push(diag);
            }
            let usage = approach.read_ctx.session.usage.summarize(&mut diagnostics);
            (outcome, usage)
        };
        let routing = provider.routing;
        let report = Self {
            schema_version: SCHEMA_VERSION,
            target,
            backend: routing.backend,
            model: routing.critic_model,
            thinking_effort: routing.critic_effort,
            service_tier: routing.service_tier,
            approach_findings: outcome.findings,
            approach_meta: outcome.meta,
            stage_diagnostics: diagnostics,
            usage,
        };
        transcript.report(&provider.auth, &report).await;
        Ok(report)
    }

    pub fn failed(&self) -> bool {
        self.stage_diagnostics.iter().any(|d| d.status == "error")
    }

    pub fn markdown(&self) -> String {
        let mut out = format!(
            "# kantei challenge\n\n- Target: {}..{}\n- Model: {} / {} ({}, {})\n- Usage: {} tokens, {} stages, {} Code Mode calls\n\n",
            self.target.base_ref,
            self.target.head_ref,
            self.backend,
            self.model,
            self.thinking_effort,
            self.service_tier,
            self.usage.total_tokens,
            self.usage.stage_calls,
            self.usage.code_mode_calls,
        );
        for diag in &self.stage_diagnostics {
            if diag.status != "ok" {
                out.push_str(&format!(
                    "**{} ({}):** {}\n\n",
                    diag.stage, diag.status, diag.message
                ));
            }
        }
        if !self.approach_meta.gate.triggered {
            out.push_str("No changes to assess.\n");
        } else if self.approach_findings.is_empty() && !self.failed() {
            out.push_str("No architectural challenges upheld.\n");
        } else {
            render_findings(&mut out, &self.approach_findings);
        }
        out
    }
}

pub(crate) fn render_findings(out: &mut String, findings: &[ApproachFinding]) {
    for a in findings {
        let cost = &a.current_approach_cost;
        let alternative = &a.proposed_alternative;
        let reduction = &a.estimated_reduction;
        let defense = &a.steelman_defense_considered;
        out.push_str(&format!(
            concat!(
                "- **{}**: {}\n",
                "  - Current cost ({} prod LoC in {}): {}\n",
                "  - Failure class risk: {}\n",
                "  - Proposed alternative ({}): {} (primitives: {})\n",
                "  - Implementation sketch: {}\n",
                "  - Trade-offs: {}\n",
                "  - Estimated reduction: ~{}% LoC, ~{}% state, eliminates failure class={}: {}\n",
                "  - Steelman defense considered: {} -> {}\n",
            ),
            a.id,
            a.problem_statement,
            cost.prod_loc,
            cost.files.join(", "),
            cost.complexity_summary,
            a.failure_class_risk,
            alternative.abstraction_boundary,
            alternative.summary,
            alternative.grounded_primitives.join(", "),
            alternative.implementation_sketch,
            if a.tradeoffs.is_empty() {
                "none stated".to_string()
            } else {
                a.tradeoffs.join("; ")
            },
            reduction.loc_reduction_pct,
            reduction.state_reduction_pct,
            reduction.eliminates_failure_class,
            reduction.rationale,
            defense.strongest_defense,
            defense.why_alternative_still_wins,
        ));
    }
    out.push('\n');
}
