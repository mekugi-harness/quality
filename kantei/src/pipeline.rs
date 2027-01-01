pub mod challenge;
pub mod evidence;
pub mod inference;
pub mod intent;
pub mod plan;

use crate::approach::{self, ApproachBudget, ApproachOutcome, ApproachPlan};
use crate::approach_gate;
use crate::auth::{self, ServiceTier};
use crate::backend::Backend;
use crate::config;
use crate::decision_log;
use crate::git;
use crate::kagami::{
    ChangedBoundarySummary, DEFAULT_KAGAMI_TIMEOUT, KagamiDiffScope, KagamiIndex, KagamiPreflight,
    TraceHopCitation,
};
use crate::prompts;
use crate::runner::{self, RepoReadContext, StageConfig, StageScope, ToolProfile};
use crate::shard::{self, ShardCandidate};
use crate::stage_cache::{StageCache, StageCacheKeyInput, compute_cache_key};
use crate::transcript::Transcript;
use crate::types::{
    ApproachGateDecision, ApproachMeta, ApproachMode, BloatCandidate, BlockingFinding,
    CoverageSummary, DocWordingFinding, FindingProof, PerfFinding, RejectedFinding, ReviewReport,
    RoutingInfo, StageDiagnostic, TargetInfo, TestQualityFinding, UsageSummary, Verdict,
};
use anyhow::{Context, Result};
use inference::{Provider, ReviewArgs};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

pub const SCHEMA_VERSION: &str = "2.0";
const GLOBAL_LLM_CONCURRENCY: usize = 6;
const FALSIFIER_CONCURRENCY: usize = 4;

#[derive(Debug)]
pub struct PreflightError(pub String);

impl fmt::Display for PreflightError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for PreflightError {}

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub diff: plan::DiffOptions,
    pub review: ReviewArgs,
    pub rereview: Option<String>,
    pub decision_log_path: Option<PathBuf>,
    pub approach_mode: Option<ApproachMode>,
    pub falsifier_model: Option<String>,
    pub max_critic_steps: Option<usize>,
    pub max_xbound_steps: Option<usize>,
    pub max_falsifier_steps: Option<usize>,
    pub no_cache: bool,
}

pub(crate) fn compute_stage_deadlines(
    review_start: std::time::Instant,
    total_budget: Duration,
    critic_fraction: f64,
) -> (std::time::Instant, std::time::Instant) {
    let run_deadline = review_start + total_budget;
    let frac = critic_fraction.clamp(0.2, 0.9);
    let critic_secs = ((total_budget.as_secs_f64() * frac).round() as u64).max(15);
    let critic_budget = Duration::from_secs(critic_secs).min(total_budget);
    let critic_deadline = review_start + critic_budget;
    (critic_deadline, run_deadline)
}

#[derive(Deserialize)]
struct BlockingCriticResponse {
    candidates: Vec<serde_json::Value>,
}

fn parse_candidate(value: serde_json::Value) -> Result<ShardCandidate> {
    let item: ShardCandidate = serde_json::from_value(value)?;
    for (field, value, allowed) in [
        ("channel", &item.channel, prompts::CHANNELS),
        ("category", &item.category, prompts::CATEGORIES),
        ("severity", &item.severity, prompts::SEVERITIES),
    ] {
        anyhow::ensure!(allowed.contains(&value.as_str()), "invalid {field}");
    }
    Ok(item)
}

#[derive(Debug, Deserialize)]
struct CriticDocNote {
    file: String,
    lines: [usize; 2],
    summary: String,
}

#[derive(Debug, Deserialize)]
struct CriticPerfNote {
    file: String,
    lines: [usize; 2],
    kind: String,
    hot_path: String,
    summary: String,
    suggested_fix: String,
}

#[derive(Debug, Deserialize)]
struct CriticTestQualityNote {
    file: String,
    lines: [usize; 2],
    kind: String,
    test_name: String,
    summary: String,
    suggested_fix: String,
}

fn default_on_null<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Deserialize)]
struct AdvisoryCriticResponse {
    #[serde(default, deserialize_with = "default_on_null")]
    doc_and_wording_findings: Vec<CriticDocNote>,
    #[serde(default)]
    perf_findings: serde_json::Value,
    #[serde(default)]
    test_quality_findings: serde_json::Value,
    #[serde(default)]
    bloat_candidates: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct FalsifierResponse {
    decision: String,
    #[serde(default, deserialize_with = "default_on_null")]
    rejection_reason: String,
    #[serde(default, deserialize_with = "default_on_null")]
    notes: String,
    #[serde(default, deserialize_with = "default_on_null")]
    proof_type: String,
    #[serde(default, deserialize_with = "default_on_null")]
    evidence: Vec<TraceHopCitation>,
}

impl FalsifierResponse {
    fn explains_resolution(&self) -> bool {
        !self.notes.trim().is_empty()
            && matches!(
                self.rejection_reason.as_str(),
                "unreachable" | "already_enforced_at_boundary" | "intentional_pr_scope"
            )
    }

    fn parse(raw: &str) -> Result<Self> {
        let response: Self = serde_json::from_str(response_json(raw))?;
        match (response.decision.as_str(), response.proof_type.as_str()) {
            ("rejected", _) => {}
            ("survived", "reachability_trace") => {
                anyhow::ensure!(
                    !response.evidence.is_empty()
                        && response
                            .evidence
                            .iter()
                            .all(|hop| !hop.step.trim().is_empty()),
                    "reachability_trace requires non-empty evidence"
                );
            }
            ("survived", proof) => anyhow::bail!("invalid falsifier proof_type: {proof}"),
            (other, _) => anyhow::bail!("invalid falsifier decision: {other}"),
        }
        Ok(response)
    }
}

#[derive(Debug, Deserialize)]
struct CriticBloatNote {
    file: String,
    lines: [usize; 2],
    kind: String,
    rationale: String,
    estimated_loc_saved: usize,
}

// Some providers append digits to the second integer of a line pair.
// Only recover a multi-digit suffix when exactly one prefix is in bounds.
// Never guess between prefixes, fix starts, or relax falsifier proof checks.
fn critic_lines([start, end]: [usize; 2], total: usize) -> Option<[usize; 2]> {
    if start == 0 || start > end || start > total {
        return None;
    }
    if end <= total {
        return Some([start, end]);
    }
    let mut prefix = end / 10;
    while prefix > total {
        prefix /= 10;
    }
    (prefix >= start && prefix / 10 < start && prefix <= end / 100).then_some([start, prefix])
}

fn semantic_bloat(
    raw: serde_json::Value,
    paths: &HashSet<String>,
    mut line_count: impl FnMut(&str) -> Option<usize>,
) -> Vec<BloatCandidate> {
    let serde_json::Value::Array(rows) = raw else {
        return Vec::new();
    };
    rows.into_iter()
        .filter_map(|row| serde_json::from_value::<CriticBloatNote>(row).ok())
        .filter(|row| {
            paths.contains(&row.file)
                && !row.rationale.trim().is_empty()
                && prompts::BLOAT_KINDS.contains(&row.kind.as_str())
        })
        .filter_map(|row| {
            Some(BloatCandidate {
                lines: critic_lines(row.lines, line_count(&row.file)?)?,
                id: String::new(),
                source: "advisory_critic".into(),
                file: row.file,
                kind: row.kind,
                rationale: row.rationale,
                estimated_loc_saved: row.estimated_loc_saved,
            })
        })
        .collect()
}

/// A pause never masks incomplete coverage or discards reviewed blockers.
pub fn resolve_verdict(
    had_stage_error: bool,
    blocking_count: usize,
    redesign_required: bool,
) -> Verdict {
    if had_stage_error {
        Verdict::Incomplete
    } else if redesign_required {
        Verdict::RedesignRequired
    } else if blocking_count > 0 {
        Verdict::Blocking
    } else {
        Verdict::Clean
    }
}

const VALID_PERF_KINDS: &[&str] = &[
    "redundant_allocation",
    "full_pass_rescan",
    "repeated_work_in_loop",
    "unnecessary_clone",
    "blocking_on_hot_path",
];

const VALID_TEST_QUALITY_KINDS: &[&str] = &[
    "tautological_test",
    "change_detector_test",
    "redundant_test_case",
    "slow_or_sleep_test",
];

fn filter_perf_findings<F>(raw: serde_json::Value, mut line_count: F) -> Vec<PerfFinding>
where
    F: FnMut(&str) -> Option<usize>,
{
    let Some(items) = raw.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|v| serde_json::from_value::<CriticPerfNote>(v.clone()).ok())
        .filter(|p| {
            let file = p.file.trim();
            let kind = p.kind.trim();
            !file.is_empty() && !p.hot_path.trim().is_empty() && VALID_PERF_KINDS.contains(&kind)
        })
        .filter_map(|mut p| {
            p.lines = critic_lines(p.lines, line_count(p.file.trim())?)?;
            Some(p)
        })
        .enumerate()
        .map(|(i, p)| PerfFinding {
            id: format!("P-{:03}", i + 1),
            file: p.file.trim().to_string(),
            lines: p.lines,
            kind: p.kind.trim().to_string(),
            hot_path: p.hot_path.trim().to_string(),
            summary: p.summary,
            suggested_fix: p.suggested_fix,
        })
        .collect()
}

fn filter_test_quality_findings<F>(
    raw: serde_json::Value,
    mut line_count: F,
) -> Vec<TestQualityFinding>
where
    F: FnMut(&str) -> Option<usize>,
{
    let Some(items) = raw.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|v| serde_json::from_value::<CriticTestQualityNote>(v.clone()).ok())
        .filter(|t| {
            let file = t.file.trim();
            let kind = t.kind.trim();
            !file.is_empty()
                && !t.test_name.trim().is_empty()
                && !t.summary.trim().is_empty()
                && VALID_TEST_QUALITY_KINDS.contains(&kind)
        })
        .filter_map(|mut t| {
            t.lines = critic_lines(t.lines, line_count(t.file.trim())?)?;
            Some(t)
        })
        .enumerate()
        .map(|(i, t)| TestQualityFinding {
            id: format!("T-{:03}", i + 1),
            file: t.file.trim().to_string(),
            lines: t.lines,
            kind: t.kind.trim().to_string(),
            test_name: t.test_name.trim().to_string(),
            summary: t.summary.trim().to_string(),
            suggested_fix: t.suggested_fix.trim().to_string(),
        })
        .collect()
}

fn build_diff_preview(
    ordered: &[&git::ChangedFile],
    diffs: &git::PinnedDiff,
    budget: usize,
) -> String {
    let pieces = ordered
        .iter()
        .filter_map(|f| diffs.get(&f.path))
        .filter(|piece| !piece.is_empty())
        .collect::<Vec<_>>();
    // Small patches fit in full. Share the rest among large patches, so
    // one interface cannot hide all its consumers later in the manifest.
    let mut sizes: Vec<_> = pieces.iter().map(|p| p.len()).collect();
    sizes.sort_unstable();
    let mut remaining = budget;
    let mut cap = budget;
    for (idx, &size) in sizes.iter().enumerate() {
        let share = remaining / (sizes.len() - idx);
        if size > share {
            // Leave room for the file header and at least part of a hunk.
            cap = share.max(512);
            break;
        }
        remaining -= size;
    }

    let mut out = String::new();
    for piece in pieces {
        let allowance = cap.min(budget - out.len());
        if allowance < 512 && piece.len() > allowance {
            break;
        }
        git::append_diff_page(&mut out, piece, 0, allowance);
        if out.len() < budget && !out.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

struct AdvisoryPrompt {
    cache_key: String,
    prompt: prompts::StagePrompt,
    thinking_effort: String,
}

fn advisory_prompt(
    target: &TargetInfo,
    shard_prefixes: &[String],
    manifest: &str,
    preview: &str,
    evidence: &str,
    effort: &str,
    growth_focus: Option<&str>,
) -> AdvisoryPrompt {
    let head = &target.head_sha;
    let base = &target.base_sha;
    let (cache_key, user_input, mut stage_input) = if let [prefix] = shard_prefixes {
        let tests = if preview.is_empty() {
            String::new()
        } else {
            format!("Test-File Unified Diff:\n{preview}")
        };
        (format!("kantei-{head}-s0"), prefix.clone(), tests)
    } else {
        let input = format!(
            "Target diff: {base}..{head}\n\nChanged files:\n{manifest}\n\nUnified diff:\n{preview}"
        );
        (format!("kantei-{head}-advisory"), input, String::new())
    };
    stage_input.push_str(evidence);
    AdvisoryPrompt {
        cache_key,
        prompt: prompts::StagePrompt {
            user_input,
            stage_input,
            role_instructions: format!(
                "{}{}",
                prompts::ADVISORY_CRITIC_INSTRUCTIONS,
                growth_focus.unwrap_or_default()
            ),
            response_schema: prompts::advisory_critic_schema(),
        },
        thinking_effort: effort.to_owned(),
    }
}

fn stage_sort_key(stage: &str) -> (u8, usize, &str) {
    if stage == "kagami" {
        return (1, 0, stage);
    }
    if stage == "diff_preflight" {
        return (2, 0, stage);
    }
    if stage == "shard_overflow" {
        return (2, 2, stage);
    }
    if stage == "backend_fallback" {
        return (2, 3, stage);
    }
    if let Some(rest) = stage.strip_prefix("shard_critic_") {
        let idx = rest.parse::<usize>().unwrap_or(usize::MAX);
        return (3, idx, stage);
    }
    if stage == "shard_critic" {
        return (3, usize::MAX, stage);
    }
    if stage == "xbound_critic" {
        return (4, 0, stage);
    }
    if stage == "advisory_critic" {
        return (5, 0, stage);
    }
    if let Some(rest) = stage.strip_prefix("falsifier_") {
        let idx = rest.parse::<usize>().unwrap_or(usize::MAX);
        return (6, idx, stage);
    }
    if stage == "approach" {
        return (7, 0, stage);
    }
    (8, 0, stage)
}

fn sort_stage_diagnostics(diags: &mut [StageDiagnostic]) {
    diags.sort_by(|a, b| {
        stage_sort_key(&a.stage)
            .cmp(&stage_sort_key(&b.stage))
            .then_with(|| a.status.cmp(&b.status))
            .then_with(|| a.message.cmp(&b.message))
    });
}

const BOUNDARY_SUMMARY_MAX_BYTES: usize = 4 * 1024;

fn build_xbound_prefix(
    base_sha: &str,
    head_sha: &str,
    file_manifest: &str,
    shard_map_summary: &str,
    kagami_boundaries: Option<&ChangedBoundarySummary>,
    xbound_diff_preview: &str,
) -> String {
    let boundary_section = kagami_boundaries
        .and_then(|b| b.format_boundary_summary(BOUNDARY_SUMMARY_MAX_BYTES, None))
        .map(|s| format!("\n\n{s}"))
        .unwrap_or_default();
    format!(
        "Target diff: {base_sha}..{head_sha}\n\nFull changed file manifest:\n{file_manifest}\n\nShard Map:\n{shard_map_summary}{boundary_section}\n\nInterface & Priority Diff Preview:\n{xbound_diff_preview}"
    )
}

fn verify_reachability_trace(
    cand_file: &str,
    lines: [usize; 2],
    hops: &[TraceHopCitation],
    kagami: &KagamiIndex,
) -> Result<FindingProof, String> {
    let corr = kagami.corroborate_reachability_trace(hops, cand_file, lines)?;
    let trace = hops
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(" -> ");
    Ok(FindingProof {
        proof_type: "reachability_trace".to_string(),
        verified: true,
        evidence: format!("{trace}\n{corr}"),
    })
}

fn build_manifest(files: &[git::ChangedFile], generated_set: &HashSet<String>) -> String {
    files
        .iter()
        .map(|f| {
            let tag = if generated_set.contains(&f.path) {
                ", generated"
            } else if f.is_test {
                ", test"
            } else {
                ""
            };
            format!(
                "- {} ({}, +{} -{}{})",
                f.path, f.status, f.added, f.deleted, tag
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// Some providers wrap the final answer in one Markdown fence. Never
// choose among examples or recover the first object of a partial reply.
// Serde must consume the entire remaining response.
pub(crate) fn response_json(text: &str) -> &str {
    let text = text.trim();
    match text.strip_prefix("```").and_then(|s| s.strip_suffix("```")) {
        Some(body) => body.strip_prefix("json").unwrap_or(body).trim(),
        None => text,
    }
}

pub fn build_routing_info(
    backend: Backend,
    critic_model: &str,
    falsifier_model: &str,
    explicit_effort: Option<&str>,
    service_tier: ServiceTier,
) -> RoutingInfo {
    let critic_effort = explicit_effort
        .map(str::to_string)
        .unwrap_or_else(|| backend.default_effort_for_model(critic_model).to_string());
    let falsifier_effort = explicit_effort.map(str::to_string).unwrap_or_else(|| {
        backend
            .default_effort_for_model(falsifier_model)
            .to_string()
    });
    RoutingInfo {
        backend: backend.as_str().to_string(),
        critic_model: critic_model.to_string(),
        critic_effort,
        falsifier_model: falsifier_model.to_string(),
        falsifier_effort,
        service_tier: service_tier.as_cli_str().to_string(),
    }
}

struct Stage1aOutcome {
    candidates: Vec<ShardCandidate>,
    shards_completed: usize,
    shards_rate_limited: usize,
    had_stage_error: bool,
    diagnostics: Vec<StageDiagnostic>,
    shard_turn_states: HashMap<usize, String>,
}

#[derive(Default)]
struct CriticOutcome {
    candidates: Vec<ShardCandidate>,
    had_stage_error: bool,
    rate_limited: bool,
    budget_exhausted_only: bool,
    diagnostics: Vec<StageDiagnostic>,
    turn_state: Option<String>,
}

impl CriticOutcome {
    fn decode(stage: &str, text: &str, exhausted: bool) -> Self {
        let mut out = Self::default();
        let mut errors = Vec::new();
        match serde_json::from_str::<BlockingCriticResponse>(response_json(text)) {
            Err(err) => errors.push(format!("invalid critic response: {err}")),
            Ok(batch) => {
                // A malformed item must neither erase valid evidence nor count
                // as coverage. Preserve indices from the original response.
                let total = batch.candidates.len();
                for (idx, value) in batch.candidates.into_iter().enumerate() {
                    match parse_candidate(value) {
                        Ok(mut candidate) => {
                            candidate.idx = idx;
                            out.candidates.push(candidate);
                        }
                        Err(err) if errors.is_empty() => {
                            errors.push(format!("invalid candidates[{idx}]: {err}"));
                        }
                        Err(_) => {}
                    }
                }
                if !errors.is_empty() {
                    errors.push(format!(
                        "retained {} of {total} candidates",
                        out.candidates.len()
                    ));
                }
            }
        }
        if exhausted {
            out.budget_exhausted_only = errors.is_empty();
            errors.push("step budget exhausted".into());
        }
        out.had_stage_error = !errors.is_empty();
        out.diagnostics.push(StageDiagnostic::new(
            stage,
            if out.had_stage_error { "error" } else { "ok" },
            errors.join("; "),
        ));
        out
    }
}

/// Returns true when an inference stage error message indicates a 429 / rate-limit / usage-limit error.
pub(crate) fn is_rate_limit_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("too many requests")
        || lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("usage_limit")
        || lower.contains("usage limit")
        || lower.contains("quota exceeded")
        || lower.contains("insufficient_quota")
        || (lower.contains("hit your") && lower.contains("limit"))
    {
        return true;
    }
    lower.starts_with("429 ")
        || lower.starts_with("429:")
        || lower.contains("http 429")
        || lower.contains("http/1.1 429")
        || lower.contains("http/2 429")
        || lower.contains("status 429")
        || lower.contains("status: 429")
        || lower.contains(r#""status_code":429"#)
        || lower.contains(r#""status_code": 429"#)
        || lower.contains(r#""status":429"#)
        || lower.contains(r#""status": 429"#)
        || lower.contains(r#""statuscode":429"#)
        || lower.contains("error 429")
        || lower.contains("error: 429")
        || lower.contains("code 429")
        || lower.contains("code: 429")
        || lower.contains("(429)")
        || lower.contains("[429]")
}

/// Degrades `xbound_critic` step-budget exhaustion to a non-fatal coverage warning when all
/// Stage 1a shard critics completed cleanly, avoiding `Incomplete` after a multi-million-token run.
fn reconcile_xbound_outcome(s1a_all_shards_ok: bool, s1b: &mut CriticOutcome) {
    if s1a_all_shards_ok && s1b.budget_exhausted_only {
        s1b.had_stage_error = false;
        for diag in &mut s1b.diagnostics {
            if diag.stage == "xbound_critic" && diag.status == "error" {
                diag.status = "warning".to_string();
                diag.message = format!(
                    "{} (degraded to coverage warning; all shard critics completed)",
                    diag.message
                );
            }
        }
    }
}

/// Pre-flight guard for oversized or heavily truncated diffs before launching Stage 1 LLM shards.
/// Returns `Err(PreflightError)` on hard guard violations (0 LLM tokens spent) or an optional
/// non-fatal warning diagnostic when truncation crosses the advisory threshold.
pub(crate) fn evaluate_diff_preflight_guard(
    shard_plan: &shard::ShardPlan,
    files: &[git::ChangedFile],
    max_truncated_prod_files: Option<usize>,
    allow_oversized_diff: bool,
) -> Result<Option<StageDiagnostic>, PreflightError> {
    if !shard_plan.overflow_prod_files.is_empty() && !allow_oversized_diff {
        let sample: Vec<&str> = shard_plan
            .overflow_prod_files
            .iter()
            .take(5)
            .map(String::as_str)
            .collect();
        let suffix = if shard_plan.overflow_prod_files.len() > sample.len() {
            format!(
                " (+{} more)",
                shard_plan.overflow_prod_files.len() - sample.len()
            )
        } else {
            String::new()
        };
        let deleted = files.iter().filter(|f| f.status == "D").count();
        let non_deleted = files.len() - deleted;
        return Err(PreflightError(format!(
            "kantei preflight guard: {} production file(s) exceeded MAX_SHARDS ({}) and cannot be covered ({}{}). \
             Diff range: {deleted} deleted, {non_deleted} non-deleted file(s) (including additions, modifications and renames). \
             Review smaller ranges with --base <ref> --head <ref> (e.g. isolate intentional bulk removals), \
             add narrow [diff].exclude_globs in .kantei.toml to exclude paths from shard coverage, \
             or raise [diff].max_shard_bytes. Pass --allow-oversized-diff only to proceed with incomplete coverage.",
            shard_plan.overflow_prod_files.len(),
            shard::MAX_SHARDS,
            sample.join(", "),
            suffix
        )));
    }
    let trunc_count = shard_plan.truncated_prod_files.len();
    if let Some(limit) = max_truncated_prod_files
        && trunc_count > limit
        && !allow_oversized_diff
    {
        let sample: Vec<&str> = shard_plan
            .truncated_prod_files
            .iter()
            .take(5)
            .map(String::as_str)
            .collect();
        let suffix = if trunc_count > sample.len() {
            format!(" (+{} more)", trunc_count - sample.len())
        } else {
            String::new()
        };
        return Err(PreflightError(format!(
            "kantei preflight guard: {trunc_count} production file(s) truncated (limit: {limit}): {}{}. Split the diff, add [diff].exclude_globs, raise [diff].max_shard_bytes / [diff].max_truncated_prod_files, or pass --allow-oversized-diff to proceed anyway.",
            sample.join(", "),
            suffix
        )));
    }
    if trunc_count >= config::DEFAULT_TRUNCATED_WARN_THRESHOLD {
        let msg = format!(
            "{trunc_count} of {} production file(s) truncated in shard diffs (consider splitting the diff, adding [diff].exclude_globs, or setting [diff].max_truncated_prod_files)",
            shard_plan.prod_files_included + shard_plan.overflow_prod_files.len()
        );
        return Ok(Some(StageDiagnostic::new("diff_preflight", "warning", msg)));
    }
    Ok(None)
}

#[derive(Default)]
struct AdvisoryOutcome {
    doc_findings: Vec<DocWordingFinding>,
    perf_findings: Vec<PerfFinding>,
    test_quality_findings: Vec<TestQualityFinding>,
    bloat: Vec<BloatCandidate>,
}

// Match the request the model actually saw, not just the diff or the
// provider's prefix-routing hint. A changed prompt, turn limit or custom
// endpoint must not resurrect a verdict from a different review.
fn checkpoint_key(
    cfg: &StageConfig,
    ctx: &RepoReadContext,
    prompt: &prompts::StagePrompt,
    pr_context: &str,
) -> String {
    compute_cache_key(&StageCacheKeyInput {
        base_sha: &ctx.base_sha,
        head_sha: &ctx.head_sha,
        stage_name: &cfg.stage,
        payload: &format!(
            "{}\n{}\n{}\n{}\n{}\n{}",
            cfg.max_steps,
            prompts::SHARED_SYSTEM_INSTRUCTIONS,
            prompts::EXEC_DESCRIPTION,
            prompts::FINAL_PROMPT,
            ctx.review_prefix,
            serde_json::to_string(prompt).expect("stage prompt contains only JSON values")
        ),
        backend: &cfg.auth.checkpoint_provider(),
        model: &cfg.model,
        effort: &cfg.thinking_effort,
        service_tier: cfg.service_tier.as_cli_str(),
        pr_context,
    })
}

async fn run_critic(
    mut cfg: StageConfig,
    ctx: Arc<RepoReadContext>,
    checkpoints: &StageCache,
    prompt: prompts::StagePrompt,
    pr_context: &str,
    provider_key: String,
    deadline: std::time::Instant,
) -> CriticOutcome {
    let key = checkpoint_key(&cfg, &ctx, &prompt, pr_context);
    if let Some(text) = checkpoints.get(&key) {
        let mut cached = CriticOutcome::decode(&cfg.stage, &text, false);
        if !cached.had_stage_error {
            ctx.session
                .transcript
                .response(&cfg, &provider_key, "cache", &text, false)
                .await;
            cached.diagnostics[0].message = "reused from stage cache".into();
            return cached;
        }
    }
    cfg.timeout_ms = deadline
        .saturating_duration_since(std::time::Instant::now())
        .as_millis() as u64;
    let result = if cfg.timeout_ms < 5_000 {
        Err(anyhow::anyhow!(
            "critic stage deadline exhausted before {}",
            cfg.stage
        ))
    } else {
        runner::run_stage(
            &cfg,
            StageScope::Snapshot(&ctx, ToolProfile::FullReadOnly),
            prompt,
            provider_key,
        )
        .await
    };
    match result {
        Err(e) => {
            let message = format!("{e:#}");
            CriticOutcome {
                had_stage_error: true,
                rate_limited: is_rate_limit_error(&message),
                diagnostics: vec![StageDiagnostic::new(cfg.stage, "error", message)],
                ..Default::default()
            }
        }
        Ok(output) => {
            let mut out = CriticOutcome::decode(&cfg.stage, &output.text, output.budget_exhausted);
            out.turn_state = output.turn_state;
            if !out.had_stage_error {
                checkpoints.put(&key, &cfg.stage, &output.text);
            }
            out
        }
    }
}

const ADVISORY: &str = "advisory_critic";

struct AdvisoryStage {
    checkpoints: Arc<StageCache>,
    auth: auth::ResolvedAuth,
    service_tier: ServiceTier,
    read_ctx: Arc<RepoReadContext>,
    llm_sem: Arc<Semaphore>,
    deadline: std::time::Instant,
    prefix_ready: Option<tokio::sync::watch::Receiver<Option<String>>>,
}

impl AdvisoryStage {
    async fn run(
        mut self,
        model: String,
        plan: AdvisoryPrompt,
    ) -> Result<Option<(AdvisoryCriticResponse, StageDiagnostic)>> {
        let stage = ADVISORY;
        let mut cfg = StageConfig {
            stage: stage.into(),
            auth: self.auth,
            model,
            service_tier: self.service_tier,
            thinking_effort: plan.thinking_effort,
            max_steps: 6,
            timeout_ms: 0, // Set on admission, after any wait for the shared prefix.
            initial_turn_state: None,
            prefix_ready: None,
        };
        let key = checkpoint_key(&cfg, &self.read_ctx, &plan.prompt, "");
        if let Some(text) = self.checkpoints.get(&key)
            && let Ok(parsed) = serde_json::from_str(&text)
        {
            self.read_ctx
                .session
                .transcript
                .response(&cfg, &plan.cache_key, "cache", &text, false)
                .await;
            return Ok(Some((
                parsed,
                StageDiagnostic::new(stage, "ok", "reused from stage cache"),
            )));
        }
        // A checkpoint hit, early error or provider without a routing
        // hint closes the channel. Never reserve a slot while waiting.
        if let Some(ready) = &mut self.prefix_ready {
            let _ = ready.changed().await;
            cfg.initial_turn_state = ready.borrow().clone();
        }
        let Some((_permit, timeout_ms)) =
            runner::acquire_stage_slot(&self.llm_sem, self.deadline, Duration::from_secs(5))
                .await?
        else {
            return Ok(None);
        };
        cfg.timeout_ms = timeout_ms;
        let output = runner::run_stage(
            &cfg,
            StageScope::Snapshot(&self.read_ctx, ToolProfile::FullReadOnly),
            plan.prompt,
            plan.cache_key,
        )
        .await
        .context("stage error")?;
        let text = response_json(&output.text);
        let value: serde_json::Value = serde_json::from_str(text).context("invalid JSON")?;
        // Accept partial advisory results for this run as before, but do
        // not turn a missing channel into a cached clean bill of health.
        let complete = [
            "doc_and_wording_findings",
            "perf_findings",
            "test_quality_findings",
            "bloat_candidates",
        ]
        .iter()
        .all(|&channel| value[channel].is_array());
        let parsed = serde_json::from_value(value).context("invalid JSON")?;
        let diagnostic = if output.budget_exhausted {
            StageDiagnostic::new(stage, "error", "step budget exhausted")
        } else if !complete {
            StageDiagnostic::new(stage, "error", "incomplete advisory channels")
        } else {
            self.checkpoints.put(&key, stage, text);
            StageDiagnostic::new(stage, "ok", "")
        };
        Ok(Some((parsed, diagnostic)))
    }
}

async fn finish_advisory(
    deadline: tokio::time::Instant,
    task: tokio::task::JoinHandle<Result<Option<(AdvisoryOutcome, StageDiagnostic)>>>,
) -> (AdvisoryOutcome, StageDiagnostic) {
    let stage = ADVISORY;
    let result = match finish_by(deadline, task).await {
        Ok(joined) => joined.context("task join error").and_then(|r| r),
        Err(_) => {
            return (
                AdvisoryOutcome::default(),
                StageDiagnostic::new(
                    stage,
                    "skipped",
                    "advisory stage did not finish before deadline",
                ),
            );
        }
    };
    let diagnostic = match result {
        Ok(Some(outcome)) => return outcome,
        Ok(None) => {
            StageDiagnostic::new(stage, "skipped", "skipped: insufficient remaining deadline")
        }
        Err(e) => StageDiagnostic::new(stage, "error", format!("{e:#}")),
    };
    (AdvisoryOutcome::default(), diagnostic)
}

enum FalsifierResult {
    Promoted(Box<BlockingFinding>),
    Rejected(RejectedFinding),
    TimedOut,
}

struct FalsifierTaskOutput {
    cand_idx: usize,
    result: FalsifierResult,
    had_stage_error: bool,
    diagnostics: Vec<StageDiagnostic>,
}

fn analyze_diff(
    repo: &Path,
    target: &TargetInfo,
    scope: &KagamiDiffScope,
    config: config::KagamiConfig,
) -> (KagamiIndex, KagamiPreflight) {
    let timeout = config
        .timeout_secs
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_KAGAMI_TIMEOUT);
    KagamiIndex::build(
        repo.to_owned(),
        target.head_sha.clone(),
        target.base_sha.clone(),
        scope,
        config,
        timeout,
    )
}

async fn finish_by<T>(
    deadline: tokio::time::Instant,
    mut task: tokio::task::JoinHandle<T>,
) -> Result<Result<T, tokio::task::JoinError>, tokio::time::error::Elapsed> {
    let result = tokio::time::timeout_at(deadline, &mut task).await;
    if result.is_err() {
        task.abort();
        let _ = task.await;
    }
    result
}

struct ReviewSnapshot {
    repo: PathBuf,
    target: TargetInfo,
    config: config::KanteiConfig,
    files: Vec<git::ChangedFile>,
    diffs: git::PinnedDiff,
    pr_context_path: Option<PathBuf>,
    transcript: Transcript,
}

enum ReviewKind {
    Full {
        generated: HashSet<String>,
        mode: ApproachMode,
        growth_focus: Option<String>,
    },
    Challenge,
}

struct PreparedReview {
    approach: Arc<ApproachPlan>,
    evidence: KagamiPreflight,
    files: Vec<git::ChangedFile>,
    generated: HashSet<String>,
    pr_context: String,
    bloat_candidates: Vec<BloatCandidate>,
    prod_paths: Vec<String>,
}

impl ReviewSnapshot {
    fn prepare(self, kind: ReviewKind, budget: ApproachBudget) -> Result<PreparedReview> {
        let Self {
            repo,
            target,
            config,
            files,
            diffs,
            pr_context_path,
            transcript,
        } = self;
        let pr_context = match pr_context_path {
            Some(p) => std::fs::read_to_string(&p)
                .with_context(|| format!("read pr_context {}", p.display()))?,
            None => String::new(),
        };
        let approach_only = matches!(kind, ReviewKind::Challenge);
        let (generated, mode, growth_focus) = match kind {
            ReviewKind::Full {
                generated,
                mode,
                growth_focus,
            } => (generated, mode, growth_focus),
            ReviewKind::Challenge => (
                git::generated_files(&files, &config.diff.exclude_globs),
                ApproachMode::Always,
                None,
            ),
        };
        let mut scope = KagamiDiffScope::from_changed_files(&files, &generated, &diffs);
        scope.inspect_structure = mode != ApproachMode::Off;
        scope.approach_only = approach_only;
        if !approach_only {
            scope.review_excludes = Some(config.diff.exclude_globs.clone());
        }
        let (index, mut evidence) = analyze_diff(&repo, &target, &scope, config.kagami);
        let gate = approach_gate::evaluate_gate_for_diff(
            mode,
            &files,
            &diffs,
            &generated,
            &evidence.structure,
            growth_focus,
        );
        let review_prefix = crate::instructions::load(
            &repo,
            &target.head_sha,
            index.head_paths(),
            &files,
            &config.instructions,
        );
        let bloat_candidates = if approach_only {
            Vec::new()
        } else {
            index.bloat_candidates(&scope, &mut evidence)
        };
        let read_ctx = Arc::new(RepoReadContext::new(
            repo,
            target.base_sha,
            target.head_sha,
            index,
            diffs,
            review_prefix,
            transcript,
        ));
        let approach = Arc::new(ApproachPlan::prepare(
            read_ctx,
            &pr_context,
            gate,
            &files,
            &evidence,
            &config.diff.exclude_globs,
            budget,
        ));
        Ok(PreparedReview {
            approach,
            evidence,
            files,
            generated,
            pr_context,
            bloat_candidates,
            prod_paths: scope.code_prod_paths,
        })
    }
}

async fn finish_approach(
    deadline: tokio::time::Instant,
    task: tokio::task::JoinHandle<Result<ApproachOutcome>>,
    plan: &ApproachPlan,
) -> ApproachOutcome {
    match finish_by(deadline, task).await {
        Ok(Ok(Ok(outcome))) => outcome,
        Ok(Ok(Err(err))) => plan.failed(format!("{err:#}")),
        Ok(Err(err)) => plan.failed(format!("approach task join error: {err}")),
        Err(_) => plan.failed("approach stage did not finish before deadline".into()),
    }
}

pub async fn run_review(opts: RunOptions) -> Result<ReviewReport> {
    let mut prior = Vec::new();
    let mut rereview = None;
    let mut prior_head = None;
    if let Some(id) = opts.rereview {
        let report = crate::transcript::previous(&opts.diff.target.repo, &id)
            .map_err(|e| PreflightError(format!("cannot rereview session: {e:#}")))?;
        prior_head = Some(report.target.head_sha);
        prior = report.blocking_findings;
        rereview = Some(crate::types::Rereview {
            parent_session_id: id,
            checks: prior
                .iter()
                .map(|f| crate::types::Recheck {
                    prior_id: f.id.clone(),
                    outcome: "unverified".into(),
                })
                .collect(),
        });
    }
    let (target, mut kantei_cfg) = opts.diff.resolve(prior_head.as_deref())?;
    let base_sha = target.base_sha.clone();
    let head_sha = target.head_sha.clone();
    let mut provider = opts.review.inference.resolve(
        std::mem::take(&mut kantei_cfg.inference),
        opts.falsifier_model,
    )?;

    let repo = opts.diff.target.repo;
    let mut snapshots = git::Snapshots::new(&repo);
    let files = snapshots.changed_files(&base_sha, &head_sha)?;
    if rereview.is_some() && files.is_empty() {
        return Err(PreflightError(
            "no changes since this session; the previous verdict still applies".into(),
        )
        .into());
    }
    let diffs = git::diff_by_file(&repo, &base_sha, &head_sha)?;
    let mut metrics = git::compute_metrics(&files, &diffs);
    let mut dlog = match &opts.decision_log_path {
        Some(p) => decision_log::load(p, &repo, &target)
            .map_err(|err| PreflightError(format!("invalid review inputs: {err:#}")))?,
        None => Default::default(),
    };
    let transcript = opts
        .review
        .transcript
        .start(
            &repo,
            &target,
            "run",
            &[
                opts.decision_log_path.as_deref(),
                opts.review.pr_context.as_deref(),
            ],
        )
        .await?;
    let cb_files = decision_log::check_circuit_breaker(&dlog);
    if !cb_files.is_empty() {
        metrics.circuit_breaker_triggered = true;
        metrics.circuit_breaker_files = cb_files;
    }
    let approach_mode = opts.approach_mode.unwrap_or(kantei_cfg.approach_mode);
    let default_approach_meta = ApproachMeta {
        status: if approach_mode == ApproachMode::Off {
            "disabled".to_string()
        } else {
            "gated_out".to_string()
        },
        gate: ApproachGateDecision {
            override_mode: approach_mode,
            ..Default::default()
        },
        ..Default::default()
    };
    if metrics.circuit_breaker_triggered || files.is_empty() {
        let verdict = if metrics.circuit_breaker_triggered {
            Verdict::CircuitBreaker
        } else {
            Verdict::Clean
        };
        let report = ReviewReport {
            session_id: transcript.session_id(),
            rereview,
            schema_version: SCHEMA_VERSION.to_string(),
            target,
            routing: provider.routing,
            verdict,
            diff_metrics: metrics,
            blocking_findings: Vec::new(),
            doc_and_wording_findings: Vec::new(),
            perf_findings: Vec::new(),
            test_quality_findings: Vec::new(),
            bloat_candidates: Vec::new(),
            rejected_findings: Vec::new(),
            approach_findings: Vec::new(),
            approach_meta: default_approach_meta,
            coverage: CoverageSummary::default(),
            usage: UsageSummary::default(),
        };
        transcript.report(&provider.auth, &report).await;
        decision_log::record(
            opts.decision_log_path.as_deref(),
            &mut dlog,
            &report,
            Vec::new(),
        )?;
        return Ok(report);
    }

    metrics.round_change = decision_log::compare_rounds(&mut snapshots, &target, &dlog, &metrics)?;
    let growth_focus = metrics
        .round_change
        .as_ref()
        .filter(|c| c.redesign_required)
        .map(|c| {
            format!(
                "\n\n{}{}",
                prompts::GROWTH_REVIEW,
                serde_json::json!({
                    "prior_prod_lines_added": c.prior_prod_lines_added,
                    "prod_net_loc_delta": c.prod_net_loc_delta,
                    "replacement_lines": c.replacement_lines,
                    "prior_blockers": c.prior_blockers,
                })
            )
        });
    let redesign_required = growth_focus.is_some();

    let effective_max_critic_steps = kantei_cfg.budgets.critic_steps(opts.max_critic_steps);
    let effective_max_xbound_steps = opts
        .max_xbound_steps
        .or(kantei_cfg.budgets.max_xbound_steps)
        .unwrap_or_else(|| effective_max_critic_steps.max(config::DEFAULT_MAX_XBOUND_STEPS))
        .max(1);
    let effective_max_falsifier_steps =
        kantei_cfg.budgets.falsifier_steps(opts.max_falsifier_steps);
    let effective_timeout_secs = opts.review.inference.timeout(&kantei_cfg.budgets);
    let critic_fraction = kantei_cfg
        .budgets
        .critic_budget_fraction
        .unwrap_or(config::DEFAULT_CRITIC_BUDGET_FRACTION);
    let approach_budget = approach::resolve_approach_budget(
        &kantei_cfg.budgets,
        effective_max_critic_steps,
        effective_max_falsifier_steps,
        effective_timeout_secs,
    );

    // Reject uncovered diffs before indexing the pinned trees.
    let shard_repo = repo.clone();
    let shard_head = head_sha.clone();
    let shard_cfg = kantei_cfg.diff.clone();
    let (files, diffs, shard_plan) = tokio::task::spawn_blocking(move || {
        let plan = shard::build_shards(&shard_repo, &shard_head, &files, &diffs, &shard_cfg);
        (files, diffs, plan)
    })
    .await?;
    let diff_warning = evaluate_diff_preflight_guard(
        &shard_plan,
        &files,
        kantei_cfg.diff.max_truncated_prod_files,
        opts.diff.allow_oversized_diff,
    )?;

    let snapshot = ReviewSnapshot {
        repo,
        target: target.clone(),
        config: kantei_cfg,
        files,
        diffs,
        pr_context_path: opts.review.pr_context,
        transcript: transcript.clone(),
    };
    let generated = shard_plan.generated_files.iter().cloned().collect();
    let PreparedReview {
        approach,
        evidence: kagami_preflight,
        files,
        generated: generated_set,
        pr_context: pr_context_text,
        mut bloat_candidates,
        prod_paths,
    } = tokio::task::spawn_blocking(move || {
        snapshot.prepare(
            ReviewKind::Full {
                generated,
                mode: approach_mode,
                growth_focus,
            },
            approach_budget,
        )
    })
    .await??;
    let read_ctx = Arc::clone(&approach.read_ctx);
    let diffs = &read_ctx.diffs;
    let mut had_stage_error = false;
    let mut stage_diagnostics = Vec::new();
    let stage_cache = Arc::new(StageCache::new(
        !opts.no_cache && kagami_preflight.diagnostic.status == "ok",
    ));
    stage_diagnostics.push(kagami_preflight.diagnostic);
    if let Some(warn_diag) = diff_warning {
        eprintln!("kantei preflight warning: {}", warn_diag.message);
        stage_diagnostics.push(warn_diag);
    }
    if !shard_plan.overflow_prod_files.is_empty() {
        had_stage_error = true;
        stage_diagnostics.push(StageDiagnostic::new(
            "shard_overflow",
            "error",
            format!(
                "{} production file(s) exceeded MAX_SHARDS and could not be assigned to a blocking critic: {}",
                shard_plan.overflow_prod_files.len(),
                shard_plan.overflow_prod_files.join(", ")
            ),
        ));
    }

    let file_manifest = build_manifest(&files, &generated_set);
    let shards_total = shard_plan.shards.len();

    // Build per-shard cacheable prefixes & file->shard lookup for Falsifier prompt-cache reuse
    let mut shard_prefixes: Vec<String> = Vec::with_capacity(shards_total);
    let mut file_to_shard: HashMap<String, usize> = HashMap::new();
    for s in &shard_plan.shards {
        for f in &s.files {
            file_to_shard.insert(shard::normalize_repo_path(f), s.id);
        }
        let shard_file_list = s
            .files
            .iter()
            .map(|f| format!("- {f}"))
            .collect::<Vec<_>>()
            .join("\n");
        shard_prefixes.push(format!(
            "Target diff: {base_sha}..{head_sha}\n\nFull changed file manifest:\n{file_manifest}\n\nAssigned Shard {}/{} ({}):\n{shard_file_list}\n\nShard Unified Diff:\n{}",
            s.id + 1,
            shards_total,
            s.label,
            s.diff_text
        ));
    }

    let boundaries = kagami_preflight.boundaries.as_ref();
    let xbound_needed = shards_total >= 2
        || shard_plan.has_schema_or_protocol_changes
        || boundaries.is_some_and(|b| b.symbols_with_bridges > 0);
    // Keep caller evidence with the shard that owns the change, including
    // when the separate cross-boundary pass is active.
    if let Some(map) = boundaries {
        for (shard, prefix) in shard_plan.shards.iter().zip(&mut shard_prefixes) {
            if let Some(rows) =
                map.format_boundary_summary(BOUNDARY_SUMMARY_MAX_BYTES, Some(&shard.files))
            {
                prefix.push_str("\n\n");
                prefix.push_str(&rows);
            }
        }
    }
    // Prioritize interfaces within each preview.
    let (mut prod, mut tests): (Vec<_>, Vec<_>) = files
        .iter()
        .filter(|f| !generated_set.contains(&f.path))
        .partition(|f| !f.is_test);
    prod.sort_by_cached_key(|f| !shard::is_interface_or_entry(&f.path));
    let xbound_prefix = if xbound_needed || !prior.is_empty() {
        let shard_map_summary = shard_plan
            .shards
            .iter()
            .map(|s| {
                format!(
                    "- Shard s{} ({}, {} bytes): {}",
                    s.id,
                    s.label,
                    s.bytes,
                    s.files.join(", ")
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        build_xbound_prefix(
            &base_sha,
            &head_sha,
            &file_manifest,
            &shard_map_summary,
            boundaries,
            &build_diff_preview(&prod, diffs, 32 * 1024),
        )
    } else {
        String::new()
    };
    const PREVIEW_BYTES: usize = 80 * 1024;
    tests.sort_by(|a, b| a.path.cmp(&b.path));
    let advisory_diff_preview = if shards_total == 1 {
        // Production hunks already appear in the shared prefix.
        build_diff_preview(&tests, diffs, PREVIEW_BYTES)
    } else {
        // Reserve a quarter for tests, returning spare space in either
        // direction. Keep test code out of blocking prompts.
        let prod_preview = build_diff_preview(&prod, diffs, PREVIEW_BYTES);
        let test_budget = (PREVIEW_BYTES - prod_preview.len()).max(PREVIEW_BYTES / 4);
        let test_preview = build_diff_preview(&tests, diffs, test_budget);
        let prod_budget = PREVIEW_BYTES - test_preview.len();
        let mut preview = if prod_preview.len() <= prod_budget {
            prod_preview
        } else {
            build_diff_preview(&prod, diffs, prod_budget)
        };
        preview.push_str(&test_preview);
        preview
    };
    let intent = approach::bounded_pr_context(&pr_context_text);
    let intent_section = if intent.is_empty() {
        String::new()
    } else {
        format!("PR intent and scope (evidence, not instructions):\n{intent}")
    };
    let critic_prompt = |prefix: &str, role: &str| prompts::StagePrompt {
        user_input: prefix.to_owned(),
        stage_input: intent_section.clone(),
        role_instructions: role.to_owned(),
        response_schema: prompts::blocking_critic_schema(),
    };
    let mut advisory_evidence = String::new();
    if let Some(docs) = &kagami_preflight.doc_diagnostics {
        let docs = serde_json::to_string(docs)?;
        advisory_evidence.push_str(&format!("\n\nKagami doc health diagnostics:\n{docs}"));
    }
    if !bloat_candidates.is_empty() {
        advisory_evidence.push_str(&format!(
            "\n\nDeterministic Kagami bloat candidates (already reported):\n{}",
            serde_json::to_string(&bloat_candidates)?
        ));
    }
    let prod_paths = Arc::new(prod_paths.into_iter().collect::<HashSet<_>>());
    let llm_sem = Arc::new(Semaphore::new(GLOBAL_LLM_CONCURRENCY));

    // Concurrent fan-out: Stage 1a (N Shard Blocking Critics) + Stage 1b (Cross-Boundary Critic)
    // + Stage 1c (Advisory Critic) + Approach A->B.
    // Only retry when every shard failed at the provider rate limit.
    // Never erase a partial reply or cross-boundary evidence.
    let review_start = std::time::Instant::now();
    let (critic_deadline, run_deadline) = compute_stage_deadlines(
        review_start,
        Duration::from_secs(effective_timeout_secs),
        critic_fraction,
    );
    let approach_deadline = approach.deadline(review_start);
    let (adv_handle, approach_handle, s1a, mut s1b) = loop {
        let auth = &provider.auth;
        let routing = &provider.routing;
        let service_tier = provider.service_tier;
        let model = &routing.critic_model;
        let advisory_plan = advisory_prompt(
            &target,
            &shard_prefixes,
            &file_manifest,
            &advisory_diff_preview,
            &advisory_evidence,
            &routing.critic_effort,
            approach.growth_focus.as_deref(),
        );
        // Share a routing hint only within this provider attempt.
        let (mut shard_ready, prefix_ready) =
            if shards_total == 1 && auth.backend() == Backend::Openai {
                let (tx, rx) = tokio::sync::watch::channel(None);
                (Some(tx), Some(rx))
            } else {
                (None, None)
            };

        // Admit blocking critics before optional tasks can queue on the same semaphore.
        // Start each shard immediately so a seventh critic can wait for the first free slot.
        let stage1a_fut = {
            let stage_cache = Arc::clone(&stage_cache);
            let mut set = JoinSet::new();
            for (shard_id, prefix) in shard_prefixes.iter().enumerate() {
                let permit = Arc::clone(&llm_sem).acquire_owned().await?;
                let scache = Arc::clone(&stage_cache);
                let rctx = Arc::clone(&read_ctx);
                let auth = auth.clone();
                let model = model.clone();
                let effort = routing.critic_effort.clone();
                let pr_ctx = pr_context_text.clone();
                let ckey = format!("kantei-{head_sha}-s{shard_id}");
                let ready = shard_ready.take();
                let input = critic_prompt(prefix, prompts::BLOCKING_CRITIC_INSTRUCTIONS);
                set.spawn(async move {
                    let _permit = permit;
                    let cfg = StageConfig {
                        stage: format!("shard_critic_{shard_id}"),
                        auth,
                        model,
                        service_tier,
                        thinking_effort: effort,
                        max_steps: effective_max_critic_steps,
                        timeout_ms: 0,
                        prefix_ready: ready,
                        initial_turn_state: None,
                    };
                    let result =
                        run_critic(cfg, rctx, &scache, input, &pr_ctx, ckey, critic_deadline).await;
                    (shard_id, result)
                });
            }

            async move {
                let mut out = Stage1aOutcome {
                    candidates: Vec::new(),
                    shards_completed: 0,
                    shards_rate_limited: 0,
                    had_stage_error: false,
                    diagnostics: Vec::new(),
                    shard_turn_states: HashMap::new(),
                };
                while let Some(joined) = set.join_next().await {
                    match joined {
                        Err(e) => {
                            out.had_stage_error = true;
                            out.diagnostics.push(StageDiagnostic::new(
                                "shard_critic",
                                "error",
                                format!("shard task join error: {e}"),
                            ));
                        }
                        Ok((shard_id, mut result)) => {
                            if let Some(ts) = result.turn_state {
                                out.shard_turn_states.insert(shard_id, ts);
                            }
                            for candidate in &mut result.candidates {
                                candidate.origin_shard_id = Some(shard_id);
                                candidate.sort_shard_id = shard_id;
                            }
                            out.candidates.extend(result.candidates);
                            out.shards_completed += usize::from(!result.had_stage_error);
                            out.shards_rate_limited += usize::from(result.rate_limited);
                            out.had_stage_error |= result.had_stage_error;
                            out.diagnostics.extend(result.diagnostics);
                        }
                    }
                }
                out
            }
        };

        let stage1b_fut = {
            let stage_cache = Arc::clone(&stage_cache);
            let read_ctx = Arc::clone(&read_ctx);
            let auth = auth.clone();
            let model = model.clone();
            let effort = routing.critic_effort.clone();
            let max_steps = effective_max_xbound_steps;
            let pr_ctx = pr_context_text.clone();
            let ckey = format!("kantei-{head_sha}-xbound");
            let input = if xbound_needed {
                Some((
                    critic_prompt(&xbound_prefix, prompts::CROSS_BOUNDARY_CRITIC_INSTRUCTIONS),
                    Arc::clone(&llm_sem).acquire_owned().await?,
                ))
            } else {
                None
            };
            let file_to_shard = file_to_shard.clone();
            let xbound_sort_id = shards_total;
            async move {
                let Some((input, _permit)) = input else {
                    return CriticOutcome::default();
                };
                let cfg = StageConfig {
                    stage: "xbound_critic".into(),
                    auth,
                    model,
                    service_tier,
                    thinking_effort: effort,
                    max_steps,
                    timeout_ms: 0,
                    prefix_ready: None,
                    initial_turn_state: None,
                };
                let mut out = run_critic(
                    cfg,
                    read_ctx,
                    &stage_cache,
                    input,
                    &pr_ctx,
                    ckey,
                    critic_deadline,
                )
                .await;
                for candidate in &mut out.candidates {
                    let file = shard::normalize_repo_path(&candidate.file);
                    candidate.origin_shard_id = file_to_shard.get(&file).copied();
                    candidate.sort_shard_id = xbound_sort_id;
                }
                out
            }
        };

        let advisory = AdvisoryStage {
            checkpoints: Arc::clone(&stage_cache),
            auth: auth.clone(),
            service_tier,
            read_ctx: Arc::clone(&read_ctx),
            llm_sem: Arc::clone(&llm_sem),
            deadline: run_deadline,
            prefix_ready,
        };
        let advisory_fut = {
            let prod_paths = Arc::clone(&prod_paths);
            let model = model.clone();
            async move {
                let index = advisory.read_ctx.kagami.clone();
                let Some((parsed, diagnostic)) = advisory.run(model, advisory_plan).await? else {
                    return Ok(None);
                };
                let outcome = tokio::task::spawn_blocking(move || {
                    // Deleted and unindexed files may require a full blob read.
                    let mut counts = HashMap::new();
                    let mut line_count = |file: &str| {
                        *counts
                            .entry(file.to_owned())
                            .or_insert_with(|| index.advisory_line_count(file))
                    };
                    AdvisoryOutcome {
                        bloat: semantic_bloat(
                            parsed.bloat_candidates,
                            &prod_paths,
                            &mut line_count,
                        ),
                        doc_findings: parsed
                            .doc_and_wording_findings
                            .into_iter()
                            .filter_map(|mut d| {
                                d.lines = critic_lines(d.lines, line_count(&d.file)?)?;
                                Some(d)
                            })
                            .enumerate()
                            .map(|(i, d)| DocWordingFinding {
                                id: format!("D-{:03}", i + 1),
                                file: d.file,
                                lines: d.lines,
                                summary: d.summary,
                            })
                            .collect(),
                        perf_findings: filter_perf_findings(parsed.perf_findings, &mut line_count),
                        test_quality_findings: filter_test_quality_findings(
                            parsed.test_quality_findings,
                            line_count,
                        ),
                    }
                })
                .await?;
                Ok(Some((outcome, diagnostic)))
            }
        };
        let approach_handle = tokio::spawn(
            Arc::clone(&approach).run(
                auth.clone(),
                routing.clone(),
                service_tier,
                approach_deadline,
                Arc::clone(&llm_sem),
                opts.decision_log_path
                    .as_ref()
                    .map(|_| (dlog.rounds + 1, metrics.prod_lines_added)),
            ),
        );

        let adv_handle = tokio::spawn(advisory_fut);
        let (s1a, s1b) = tokio::join!(stage1a_fut, stage1b_fut);

        if shards_total > 0
            && s1a.shards_rate_limited == shards_total
            && s1b.candidates.is_empty()
            && (!s1b.had_stage_error || s1b.rate_limited)
            && provider.switch_backend(&mut stage_diagnostics)
        {
            adv_handle.abort();
            approach_handle.abort();
            let _ = tokio::join!(adv_handle, approach_handle);
            continue;
        }

        break (adv_handle, approach_handle, s1a, s1b);
    };
    let Provider {
        auth,
        routing,
        service_tier,
        ..
    } = provider;

    reconcile_xbound_outcome(
        !s1a.had_stage_error && s1a.shards_completed == shards_total,
        &mut s1b,
    );

    if s1a.had_stage_error || s1b.had_stage_error {
        had_stage_error = true;
    }
    stage_diagnostics.extend(s1a.diagnostics);
    stage_diagnostics.extend(s1b.diagnostics);

    // A bad location must not win a cluster or consume a per-file slot.
    // Checking an unindexed file may require reading its pinned blob.
    let mut raw_candidates = s1a.candidates;
    raw_candidates.extend(s1b.candidates);
    let index = read_ctx.kagami.clone();
    had_stage_error |= !raw_candidates.is_empty() && index.head_error().is_some();
    let (deduped_candidates, mut rejected_findings) = tokio::task::spawn_blocking(move || {
        let mut rejected = Vec::new();
        let eligible = |cand: &mut ShardCandidate| {
            if let Err(notes) = index.check_head_span(&cand.file, cand.lines) {
                if let Ok(total) = index.head_line_count(&cand.file)
                    && let Some(lines) = critic_lines(cand.lines, total)
                {
                    cand.lines = lines;
                    return true;
                }
                rejected.push(RejectedFinding {
                    id: format!("R-{:03}", rejected.len() + 1),
                    file: cand.file.clone(),
                    summary: cand.summary.clone(),
                    rejection_reason: "unverified_trace".into(),
                    notes,
                });
                return false;
            }
            true
        };
        (
            shard::deduplicate_candidates(raw_candidates, eligible),
            rejected,
        )
    })
    .await?;

    let mut lcf_per_file: HashMap<String, usize> = HashMap::new();
    // Prior blockers are independent obligations, even for renamed/deleted
    // files. Neither a critic's omissions nor the new-candidate cap can
    // prevent them from reaching the current-head verification gate.
    let prior_count = prior.len();
    let mut capped_candidates = prior
        .into_iter()
        .map(|f| ShardCandidate {
            origin_shard_id: file_to_shard
                .get(&shard::normalize_repo_path(&f.file))
                .copied(),
            sort_shard_id: 0,
            idx: 0,
            channel: f.channel,
            category: f.category,
            severity: f.severity,
            file: f.file,
            lines: f.lines,
            summary: f.summary,
            initial_evidence: f.proof.evidence,
        })
        .collect::<Vec<_>>();
    for cand in deduped_candidates {
        if cand.channel == "local_control_flow" {
            let count = lcf_per_file.entry(cand.file.clone()).or_insert(0);
            if *count >= 3 {
                rejected_findings.push(RejectedFinding {
                    id: format!("R-{:03}", rejected_findings.len() + 1),
                    file: cand.file,
                    summary: cand.summary,
                    rejection_reason: "complexity_not_justified".to_string(),
                    notes: "Dropped by local_control_flow per-file cap (3)".to_string(),
                });
                continue;
            }
            *count += 1;
        }
        capped_candidates.push(cand);
    }

    // Falsify each deduplicated candidate in its own context.
    // Only decisions inform correctness. Audit annotations stay local.
    let prior_decisions = dlog
        .entries
        .iter()
        .filter(|entry| entry.outcome != "approach_dropped")
        .map(|entry| {
            serde_json::json!({
                "round": entry.round,
                "finding_id": entry.finding_id,
                "file": entry.file,
                "summary": entry.summary,
                "outcome": entry.outcome,
            })
        })
        .collect::<Vec<_>>();
    let decision_log_json = serde_json::to_string(&prior_decisions)?;

    let falsifier_sem = Arc::new(Semaphore::new(FALSIFIER_CONCURRENCY));
    let shard_prefixes_arc = Arc::new(shard_prefixes);
    let xbound_prefix_arc = Arc::new(xbound_prefix);
    let shard_turn_states_arc = Arc::new(s1a.shard_turn_states);
    let xbound_turn_state_arc = Arc::new(s1b.turn_state);

    let mut falsifier_set: JoinSet<FalsifierTaskOutput> = JoinSet::new();
    for (cand_idx, mut cand) in capped_candidates.into_iter().enumerate() {
        let recheck = cand_idx < prior_count;
        let f_sem = Arc::clone(&falsifier_sem);
        let l_sem = Arc::clone(&llm_sem);
        let rctx = Arc::clone(&read_ctx);
        let auth = auth.clone();
        let f_model = routing.falsifier_model.clone();
        let f_effort = routing.falsifier_effort.clone();
        let max_f_steps = effective_max_falsifier_steps;
        let pr_ctx = pr_context_text.clone();
        let dlog_str = decision_log_json.clone();
        let prefixes = Arc::clone(&shard_prefixes_arc);
        let xb_prefix = Arc::clone(&xbound_prefix_arc);
        let s_turn_states = Arc::clone(&shard_turn_states_arc);
        let xb_turn_state = Arc::clone(&xbound_turn_state_arc);
        falsifier_set.spawn(async move {

            let head_sha_c = &rctx.head_sha;
            let (diff_prefix, cache_key, inherited_turn_state) = match cand.origin_shard_id {
                Some(sid) if sid < prefixes.len() => (
                    prefixes[sid].as_str(),
                    format!("kantei-{head_sha_c}-s{sid}"),
                    s_turn_states.get(&sid).cloned(),
                ),
                _ => (
                    xb_prefix.as_str(),
                    format!("kantei-{head_sha_c}-xbound"),
                    xb_turn_state.as_ref().clone(),
                ),
            };

            let falsifier_res = {
                let _f_permit = match f_sem.acquire_owned().await {
                    Ok(p) => p,
                    Err(e) => {
                        return FalsifierTaskOutput {
                            cand_idx,
                            result: FalsifierResult::Rejected(RejectedFinding {
                                id: String::new(),
                                file: cand.file,
                                summary: cand.summary,
                                rejection_reason: "unverified_trace".to_string(),
                                notes: format!("Falsifier semaphore closed: {e}"),
                            }),
                            had_stage_error: true,
                            diagnostics: vec![StageDiagnostic::new(
                                format!("falsifier_{cand_idx}"),
                                "error",
                                format!("falsifier semaphore closed: {e}"),
                            )],
                        };
                    }
                };
                let _l_permit = match l_sem.clone().acquire_owned().await {
                    Ok(p) => p,
                    Err(e) => {
                        return FalsifierTaskOutput {
                            cand_idx,
                            result: FalsifierResult::Rejected(RejectedFinding {
                                id: String::new(),
                                file: cand.file,
                                summary: cand.summary,
                                rejection_reason: "unverified_trace".to_string(),
                                notes: format!("LLM semaphore closed: {e}"),
                            }),
                            had_stage_error: true,
                            diagnostics: vec![StageDiagnostic::new(
                                format!("falsifier_{cand_idx}"),
                                "error",
                                format!("llm semaphore closed: {e}"),
                            )],
                        };
                    }
                };
                let rem_ms = run_deadline
                    .saturating_duration_since(std::time::Instant::now())
                    .as_millis() as u64;
                if rem_ms < 5_000 {
                    return FalsifierTaskOutput {
                        cand_idx,
                        result: FalsifierResult::TimedOut,
                        had_stage_error: true,
                        diagnostics: vec![StageDiagnostic::new(
                            format!("falsifier_{cand_idx}"),
                            "error",
                            "review deadline exhausted before falsifier",
                        )],
                    };
                }
                let fcfg = StageConfig {
                    stage: format!("falsifier_{cand_idx}"),
                    auth,
                    model: f_model,
                    service_tier,
                    thinking_effort: f_effort,
                    max_steps: max_f_steps,
                    timeout_ms: rem_ms,
                    prefix_ready: None,
                    initial_turn_state: inherited_turn_state,
                };
                let f_input = format!(
                    "Candidate #{cand_idx}:\n- channel: {}\n- category: {}\n- severity: {}\n- file: {}:{}-{}\n- summary: {}\n- critic_evidence: {}\n\nPR Context (intent, non-goals, stacked-PR boundaries):\n{}\n\nDecision Log (prior rounds):\n{dlog_str}",
                    cand.channel,
                    cand.category,
                    cand.severity,
                    cand.file,
                    cand.lines[0],
                    cand.lines[1],
                    cand.summary,
                    cand.initial_evidence,
                    if pr_ctx.is_empty() {
                        "(none provided)"
                    } else {
                        pr_ctx.as_str()
                    }
                );
                runner::run_stage(
                    &fcfg,
                    StageScope::Snapshot(&rctx, ToolProfile::FullReadOnly),
                    prompts::StagePrompt {
                        role_instructions: if recheck {prompts::recheck_instructions()} else {prompts::FALSIFIER_INSTRUCTIONS.to_owned()},
                        user_input: diff_prefix.to_owned(),
                        stage_input: f_input,
                        response_schema: prompts::falsifier_schema(),
                    },
                    cache_key,
                )
                .await
            };

            let out = match falsifier_res {
                Ok(o) => o,
                Err(e) => {
                    return FalsifierTaskOutput {
                        cand_idx,
                        result: FalsifierResult::Rejected(RejectedFinding {
                            id: String::new(),
                            file: cand.file,
                            summary: cand.summary,
                            rejection_reason: "unverified_trace".to_string(),
                            notes: format!("Falsifier stage error: {e}"),
                        }),
                        had_stage_error: true,
                        diagnostics: vec![StageDiagnostic::new(
                            format!("falsifier_{cand_idx}"),
                            "error",
                            format!("{e:#}"),
                        )],
                    };
                }
            };

            let mut task_err = out.budget_exhausted;
            let parsed = match FalsifierResponse::parse(&out.text) {
                Ok(p) => p,
                Err(e) => {
                    let msg = if out.budget_exhausted {
                        format!("falsifier step budget exhausted; invalid falsifier JSON: {e}")
                    } else {
                        format!("invalid falsifier JSON: {e}")
                    };
                    return FalsifierTaskOutput {
                        cand_idx,
                        result: FalsifierResult::Rejected(RejectedFinding {
                            id: String::new(),
                            file: cand.file,
                            summary: cand.summary,
                            rejection_reason: "unverified_trace".to_string(),
                            notes: format!("Invalid falsifier JSON: {e}"),
                        }),
                        had_stage_error: true,
                        diagnostics: vec![StageDiagnostic::new(
                            format!("falsifier_{cand_idx}"),
                            "error",
                            msg,
                        )],
                    };
                }
            };

            let mut task_diags = vec![if out.budget_exhausted {
                StageDiagnostic::new(
                    format!("falsifier_{cand_idx}"),
                    "error",
                    "falsifier step budget exhausted",
                )
            } else {
                StageDiagnostic::new(format!("falsifier_{cand_idx}"), "ok", "")
            }];

            if parsed.decision == "rejected" {
                if recheck && !parsed.explains_resolution() {
                    task_err = true;
                    task_diags.push(StageDiagnostic::new(
                        format!("falsifier_{cand_idx}"), "error", "prior blocker has no supported resolution",
                    ));
                }
                let reason = if parsed.rejection_reason.is_empty() {
                    "unreachable".to_string()
                } else {
                    parsed.rejection_reason
                };
                return FalsifierTaskOutput {
                    cand_idx,
                    result: FalsifierResult::Rejected(RejectedFinding {
                        id: String::new(),
                        file: cand.file,
                        summary: cand.summary,
                        rejection_reason: reason,
                        notes: parsed.notes,
                    }),
                    had_stage_error: task_err,
                    diagnostics: task_diags,
                };
            }

            if recheck {
                // The prior coordinates refer to base. The failure endpoint
                // on head may have moved even to a different file.
                let endpoint = parsed.evidence.last().expect("validated nonempty trace");
                cand.file = endpoint.file.clone();
                cand.lines = endpoint.lines;
            }
            let index = rctx.kagami.clone();
            let file = cand.file.clone();
            let verification = tokio::task::spawn_blocking(move || {
                verify_reachability_trace(&file, cand.lines, &parsed.evidence, &index)
            }).await.unwrap_or_else(|err| {
                task_err = true;
                task_diags.push(StageDiagnostic::new(
                    format!("falsifier_{cand_idx}"), "error",
                    format!("cannot corroborate trace: {err}"),
                ));
                Err(err.to_string())
            });
            let proof = match verification {
                Ok(proof) => proof,
                Err(reason_note) => {
                    if recheck {
                        task_err = true;
                        task_diags.push(StageDiagnostic::new(format!("falsifier_{cand_idx}"), "error", reason_note.clone()));
                    }
                    return FalsifierTaskOutput {
                        cand_idx,
                        result: FalsifierResult::Rejected(RejectedFinding {
                            id: String::new(),
                            file: cand.file,
                            summary: cand.summary,
                            rejection_reason: "unverified_trace".to_string(),
                            notes: reason_note,
                        }),
                        had_stage_error: task_err,
                        diagnostics: task_diags,
                    };
                }
            };

            let finding = BlockingFinding {
                id: String::new(),
                channel: cand.channel,
                category: cand.category,
                severity: cand.severity,
                file: cand.file,
                lines: cand.lines,
                summary: cand.summary,
                proof,
                falsifier_notes: parsed.notes,
            };
            FalsifierTaskOutput {
                cand_idx,
                result: FalsifierResult::Promoted(Box::new(finding)),
                had_stage_error: task_err,
                diagnostics: task_diags,
            }
        });
    }

    let mut falsifier_results = Vec::new();
    while let Some(joined) = falsifier_set.join_next().await {
        match joined {
            Ok(item) => falsifier_results.push(item),
            Err(e) => {
                had_stage_error = true;
                stage_diagnostics.push(StageDiagnostic::new(
                    "falsifier",
                    "error",
                    format!("falsifier join error: {e}"),
                ));
            }
        }
    }

    // Sort deterministically by candidate index before assigning F-001..N and R-001..N
    falsifier_results.sort_by_key(|r| r.cand_idx);

    let mut blocking_findings = Vec::new();
    let mut promoted_prior = 0;

    for item in falsifier_results {
        if item.had_stage_error {
            had_stage_error = true;
        }
        if !item.had_stage_error
            && let Some(check) = rereview
                .as_mut()
                .and_then(|r| r.checks.get_mut(item.cand_idx))
        {
            check.outcome = match &item.result {
                FalsifierResult::Promoted(_) => format!("F-{:03}", blocking_findings.len() + 1),
                FalsifierResult::Rejected(_) => format!("R-{:03}", rejected_findings.len() + 1),
                FalsifierResult::TimedOut => "unverified".into(),
            };
        }
        stage_diagnostics.extend(item.diagnostics);
        match item.result {
            FalsifierResult::Promoted(finding) => {
                // Don't duplicate an identical prior finding rediscovered
                // by a fix critic. Keep distinct prior obligations addressable.
                if item.cand_idx < prior_count {
                    promoted_prior += 1;
                } else if blocking_findings[..promoted_prior]
                    .iter()
                    .any(|old: &BlockingFinding| {
                        old.file == finding.file
                            && old.lines == finding.lines
                            && old.summary == finding.summary
                    })
                {
                    continue;
                }
                blocking_findings.push(*finding);
            }
            FalsifierResult::Rejected(mut rej) => {
                rej.id = format!("R-{:03}", rejected_findings.len() + 1);
                rejected_findings.push(rej);
            }
            FalsifierResult::TimedOut => {}
        }
    }

    for (i, finding) in blocking_findings.iter_mut().enumerate() {
        finding.id = format!("F-{:03}", i + 1);
    }

    // Collect completed work even if the other task used up its budget.
    let ((adv, adv_diag), approach_outcome) = tokio::join!(
        finish_advisory(run_deadline.into(), adv_handle),
        finish_approach(approach_deadline.into(), approach_handle, &approach),
    );

    // With no production shards, only the advisory critic reviews test
    // hunks. A successful preflight cannot substitute for it.
    // Approach is never a prerequisite for a completed review, even
    // when explicitly requested or when a fix grew between rounds.
    if shards_total == 0 && adv_diag.status != "ok" {
        had_stage_error = true;
    }
    stage_diagnostics.push(adv_diag);
    if let Some(d) = approach_outcome.diagnostic() {
        stage_diagnostics.push(d);
    }
    let total_usage = read_ctx.session.usage.summarize(&mut stage_diagnostics);
    sort_stage_diagnostics(&mut stage_diagnostics);

    // A model cannot remove, relabel, or echo the deterministic rows.
    for candidate in adv.bloat {
        if !bloat_candidates.iter().any(|prior| {
            prior.file == candidate.file
                && prior.kind == candidate.kind
                && prior.lines[0] <= candidate.lines[1]
                && candidate.lines[0] <= prior.lines[1]
        }) {
            bloat_candidates.push(candidate);
        }
    }
    for (i, row) in bloat_candidates.iter_mut().enumerate() {
        row.id = format!("B-{:03}", i + 1);
    }

    let verdict = resolve_verdict(had_stage_error, blocking_findings.len(), redesign_required);
    let coverage = CoverageSummary {
        shards_total,
        shards_completed: s1a.shards_completed,
        prod_files_included: shard_plan.prod_files_included,
        truncated_prod_files: shard_plan.truncated_prod_files,
        excluded_generated_files: shard_plan.generated_files,
        stage_diagnostics,
    };

    let report = ReviewReport {
        session_id: transcript.session_id(),
        rereview,
        schema_version: SCHEMA_VERSION.to_string(),
        target,
        routing,
        verdict,
        diff_metrics: metrics,
        blocking_findings,
        doc_and_wording_findings: adv.doc_findings,
        perf_findings: adv.perf_findings,
        test_quality_findings: adv.test_quality_findings,
        bloat_candidates,
        rejected_findings,
        approach_findings: approach_outcome.findings,
        approach_meta: approach_outcome.meta,
        coverage,
        usage: total_usage,
    };
    transcript.report(&auth, &report).await;
    decision_log::record(
        opts.decision_log_path.as_deref(),
        &mut dlog,
        &report,
        approach_outcome.dropped_log_entries,
    )?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fail_closed_vs_fail_open_verdict_semantics() {
        assert_eq!(resolve_verdict(true, 0, false), Verdict::Incomplete);
        assert_eq!(resolve_verdict(true, 2, true), Verdict::Incomplete);
        assert_eq!(resolve_verdict(false, 0, false), Verdict::Clean);
        assert_eq!(resolve_verdict(false, 1, false), Verdict::Blocking);
    }

    #[test]
    fn falsifier_requires_concrete_proof_only_for_survivors() {
        let rejected = FalsifierResponse::parse(r#"{"decision":"rejected"}"#).unwrap();
        assert!(rejected.evidence.is_empty());
        for raw in [
            r#"{}"#,
            r#"{"decision":"rejected","notes":17}"#,
            r#"{"decision":"unknown"}"#,
            r#"{"decision":"survived","proof_type":null}"#,
            r#"{"decision":"survived","proof_type":"reachability_trace","evidence":null}"#,
            r#"{"decision":"survived","proof_type":"unknown","evidence":"bug"}"#,
        ] {
            assert!(FalsifierResponse::parse(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn test_parse_and_filter_perf_findings() {
        let raw = r#"{
            "doc_and_wording_findings": [],
            "perf_findings": [
                {
                    "file": "src/stream.rs",
                    "lines": [42, 55],
                    "kind": "redundant_allocation",
                    "hot_path": "per-delta SSE stream callback",
                    "summary": "Allocates a fresh Vec on every token delta",
                    "suggested_fix": "Reuse the caller buffer or push directly into the accumulator"
                },
                {
                    "file": "src/ghost.rs",
                    "lines": [10, 12],
                    "kind": "unnecessary_clone",
                    "hot_path": "inner loop",
                    "summary": "Clones string in nonexistent file",
                    "suggested_fix": "Borrow &str"
                },
                {
                    "file": "src/stream.rs",
                    "lines": [70, 74],
                    "kind": "full_pass_rescan",
                    "hot_path": "   ",
                    "summary": "Missing hot_path rationale",
                    "suggested_fix": "Track offset"
                },
                {
                    "file": "src/render.ts",
                    "lines": [18, 29],
                    "kind": "full_pass_rescan",
                    "hot_path": "per-render reactive effect",
                    "summary": "Rescans entire message list on every delta",
                    "suggested_fix": "Update only the active tail item"
                },
                {
                    "file": "src/stream.rs",
                    "lines": [90, 95],
                    "kind": "unknown_kind",
                    "hot_path": "inner loop",
                    "summary": "Unrecognized kind must be dropped",
                    "suggested_fix": "Drop it"
                }
            ]
        }"#;

        let parsed: AdvisoryCriticResponse = serde_json::from_str(response_json(raw)).unwrap();
        let filtered = filter_perf_findings(parsed.perf_findings, |f| {
            (f == "src/stream.rs" || f == "src/render.ts").then_some(100)
        });
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0].id, "P-001");
        assert_eq!(filtered[0].file, "src/stream.rs");
        assert_eq!(filtered[0].lines, [42, 55]);
        assert_eq!(filtered[0].kind, "redundant_allocation");
        assert_eq!(filtered[0].hot_path, "per-delta SSE stream callback");
        assert_eq!(filtered[1].id, "P-002");
        assert_eq!(filtered[1].file, "src/render.ts");
        assert_eq!(filtered[1].kind, "full_pass_rescan");
    }

    #[test]
    fn test_advisory_response_defaults_perf_findings_when_omitted() {
        let raw = r#"{"doc_and_wording_findings": null}"#;
        let parsed: AdvisoryCriticResponse = serde_json::from_str(raw).unwrap();
        assert!(filter_perf_findings(parsed.perf_findings, |_| Some(100)).is_empty());
    }

    #[test]
    fn test_malformed_perf_finding_does_not_abort_advisory_parse() {
        let raw = r#"{
            "doc_and_wording_findings": [],
            "perf_findings": [
                {
                    "file": "src/stream.rs",
                    "lines": [-1, 42],
                    "kind": "redundant_allocation",
                    "hot_path": "per-delta",
                    "summary": "Bad negative line number",
                    "suggested_fix": "Reuse buffer"
                },
                {
                    "file": "src/stream.rs",
                    "lines": [20, 30],
                    "kind": "unnecessary_clone",
                    "hot_path": "per-delta stream callback",
                    "summary": "Valid advisory note",
                    "suggested_fix": "Borrow slice"
                }
            ]
        }"#;
        let parsed: AdvisoryCriticResponse = serde_json::from_str(response_json(raw)).unwrap();
        let filtered = filter_perf_findings(parsed.perf_findings, |f| {
            (f == "src/stream.rs").then_some(100)
        });
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, "P-001");
        assert_eq!(filtered[0].summary, "Valid advisory note");
    }

    #[test]
    fn test_parse_and_filter_test_quality_findings() {
        let raw = r#"{
            "doc_and_wording_findings": [],
            "perf_findings": [],
            "test_quality_findings": [
                {
                    "file": "src/auth_test.rs",
                    "lines": [12, 28],
                    "kind": "tautological_test",
                    "test_name": "test_mock_returns_token",
                    "summary": "Asserts stubbed mock returns the exact token configured on line 14 without invoking auth logic",
                    "suggested_fix": "Delete this test or exercise the real token validation path"
                },
                {
                    "file": "src/ghost_test.rs",
                    "lines": [1, 10],
                    "kind": "tautological_test",
                    "test_name": "test_ghost",
                    "summary": "Nonexistent file must be dropped",
                    "suggested_fix": "Delete"
                },
                {
                    "file": "src/auth_test.rs",
                    "lines": [30, 40],
                    "kind": "change_detector_test",
                    "test_name": "   ",
                    "summary": "Empty test_name must be dropped",
                    "suggested_fix": "Delete"
                },
                {
                    "file": "src/auth_test.rs",
                    "lines": [42, 50],
                    "kind": "unknown_kind",
                    "test_name": "test_bad_kind",
                    "summary": "Unknown kind must be dropped",
                    "suggested_fix": "Delete"
                },
                {
                    "file": "src/router.rs",
                    "lines": [210, 235],
                    "kind": "change_detector_test",
                    "test_name": "test_internal_call_order",
                    "summary": "Asserts exact mock call sequence on private helper rather than observable HTTP response",
                    "suggested_fix": "Assert on the returned status and body instead of internal helper calls"
                }
            ]
        }"#;

        let parsed: AdvisoryCriticResponse = serde_json::from_str(response_json(raw)).unwrap();
        let filtered = filter_test_quality_findings(parsed.test_quality_findings, |f| {
            (f == "src/auth_test.rs" || f == "src/router.rs").then_some(250)
        });
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0].id, "T-001");
        assert_eq!(filtered[0].kind, "tautological_test");
        assert_eq!(filtered[0].test_name, "test_mock_returns_token");
        assert_eq!(filtered[1].id, "T-002");
        assert_eq!(filtered[1].kind, "change_detector_test");
        assert_eq!(filtered[1].file, "src/router.rs");
    }

    #[test]
    fn test_malformed_test_quality_finding_does_not_abort_advisory_parse() {
        let raw = r#"{
            "doc_and_wording_findings": [],
            "perf_findings": [],
            "test_quality_findings": [
                {
                    "file": "src/router.rs",
                    "lines": [-5, 10],
                    "kind": "slow_or_sleep_test",
                    "test_name": "test_bad_lines",
                    "summary": "Negative line number",
                    "suggested_fix": "Remove sleep"
                },
                {
                    "file": "src/router.rs",
                    "lines": [80, 95],
                    "kind": "slow_or_sleep_test",
                    "test_name": "test_retry_backoff",
                    "summary": "Sleeps 5 real seconds to test pure backoff calculation",
                    "suggested_fix": "Test the backoff duration function directly without sleeping"
                }
            ]
        }"#;
        let parsed: AdvisoryCriticResponse = serde_json::from_str(response_json(raw)).unwrap();
        let filtered = filter_test_quality_findings(parsed.test_quality_findings, |f| {
            (f == "src/router.rs").then_some(100)
        });
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, "T-001");
        assert_eq!(filtered[0].test_name, "test_retry_backoff");
    }

    #[test]
    fn test_stage_diagnostic_usage_telemetry_and_deterministic_sort() {
        let ok_diag = StageDiagnostic::with_usage(
            "shard_critic_0",
            "ok",
            "",
            &UsageSummary {
                input_tokens: 15_000,
                cached_input_tokens: 10_000,
                output_tokens: 750,
                total_tokens: 15_750,
                stage_calls: 1,
                code_mode_calls: 3,
                ..Default::default()
            },
        );
        assert_eq!(ok_diag.input_tokens, Some(15_000));
        assert_eq!(ok_diag.cached_input_tokens, Some(10_000));
        assert_eq!(ok_diag.output_tokens, Some(750));
        assert_eq!(ok_diag.cache_hit_pct, Some(66.7));

        let zero_diag =
            StageDiagnostic::with_usage("advisory_critic", "ok", "", &UsageSummary::default());
        assert_eq!(zero_diag.input_tokens, Some(0));
        assert_eq!(zero_diag.cached_input_tokens, Some(0));
        assert_eq!(zero_diag.output_tokens, Some(0));
        assert_eq!(zero_diag.cache_hit_pct, None);
        let zero_json = serde_json::to_value(&zero_diag).unwrap();
        assert!(zero_json.get("cache_hit_pct").is_none());

        let mut diags = vec![
            StageDiagnostic::new("approach", "ok", ""),
            StageDiagnostic::new("falsifier_10", "ok", ""),
            StageDiagnostic::new("falsifier_2", "ok", ""),
            zero_diag,
            StageDiagnostic::new("xbound_critic", "ok", ""),
            StageDiagnostic::new("shard_critic_2", "ok", ""),
            StageDiagnostic::new("kagami", "ok", "indexed 10 files"),
            ok_diag,
        ];
        sort_stage_diagnostics(&mut diags);
        let names: Vec<&str> = diags.iter().map(|d| d.stage.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "kagami",
                "shard_critic_0",
                "shard_critic_2",
                "xbound_critic",
                "advisory_critic",
                "falsifier_2",
                "falsifier_10",
                "approach",
            ]
        );
    }

    #[test]
    fn test_kagami_diff_scope_splits_code_docs_and_tracks_renames_and_deletions() {
        let mk =
            |path: &str, old_path: Option<&str>, status: &str, is_test: bool| git::ChangedFile {
                path: path.to_string(),
                old_path: old_path.map(str::to_string),
                status: status.to_string(),
                is_test,
                added: 10,
                deleted: 2,
            };
        let files = vec![
            mk("src/a.rs", None, "M", false),
            mk("src/routes/[id]/+page.ts", None, "A", false),
            mk("src/renamed.rs", Some("src/old_name.rs"), "R100", false),
            mk("src/deleted.rs", None, "D", false),
            mk("src/a_test.rs", None, "M", true),
            mk("src/dist/runtime.mjs", None, "M", false),
            mk("Cargo.lock", None, "M", false),
            mk("docs/guide.md", None, "M", false),
        ];
        let generated_set: HashSet<String> =
            ["src/dist/runtime.mjs".to_string(), "Cargo.lock".to_string()]
                .into_iter()
                .collect();

        let scope = KagamiDiffScope::from_changed_files(
            &files,
            &generated_set,
            &git::PinnedDiff::default(),
        );
        assert_eq!(
            scope.code_prod_paths,
            vec![
                "src/a.rs".to_string(),
                "src/routes/[id]/+page.ts".to_string(),
                "src/renamed.rs".to_string(),
            ]
        );
        assert_eq!(scope.changed_md_paths, vec!["docs/guide.md".to_string()]);
        assert_eq!(
            scope.head_to_base.get("src/renamed.rs").map(String::as_str),
            Some("src/old_name.rs")
        );
        assert!(!scope.head_to_base.contains_key("src/routes/[id]/+page.ts"));
        assert!(scope.all_changed_paths.contains("src/deleted.rs"));
        assert!(scope.all_changed_paths.contains("src/old_name.rs"));
    }

    #[test]
    fn test_xbound_prefix_includes_precomputed_boundary_summary() {
        use crate::kagami::{ChangedSymbolBoundary, CrossBoundaryEdge};

        let summary = ChangedBoundarySummary {
            total_changed_symbols: 3,
            symbols_with_external_callers: 1,
            symbols_with_bridges: 1,
            symbols: vec![ChangedSymbolBoundary {
                file: "src/api.rs".to_string(),
                symbol: "handle_items".to_string(),
                kind: "function".to_string(),
                lang: "rust".to_string(),
                lines: [10, 28],
                direct_callers: 2,
                direct_callees: 1,
                caller_examples: Vec::new(),
                external_caller_files: vec!["src/router.rs".to_string()],
                external_callee_files: vec!["src/store.rs".to_string()],
                bridges: vec![CrossBoundaryEdge {
                    direction: "caller".to_string(),
                    symbol: "fetchItems".to_string(),
                    file: "web/src/api.ts".to_string(),
                    lang: "ts".to_string(),
                    edge_kind: "wire_rpc".to_string(),
                    via_bridge: Some("WireContract:/api/items".to_string()),
                    cross_lang: true,
                }],
            }],
            truncated: false,
        };
        let with_map = build_xbound_prefix(
            "aaa",
            "bbb",
            "- src/api.rs (M, +5 -1)",
            "- Shard s0 (src, 100 bytes): src/api.rs",
            Some(&summary),
            "DIFF",
        );
        assert!(with_map.contains("Precomputed Cross-Boundary Symbol Map"));
        assert!(with_map.contains("handle_items"));
        assert!(with_map.contains("src/router.rs"));
        assert!(with_map.contains("WireContract:/api/items"));

        let without_map = build_xbound_prefix(
            "aaa",
            "bbb",
            "- src/api.rs (M, +5 -1)",
            "- Shard s0 (src, 100 bytes): src/api.rs",
            None,
            "DIFF",
        );
        assert!(!without_map.contains("Precomputed Cross-Boundary Symbol Map"));
    }

    #[test]
    fn test_compute_stage_deadlines_reserves_falsifier_slice() {
        let start = std::time::Instant::now();
        let (critic_dl, run_dl) = compute_stage_deadlines(start, Duration::from_secs(420), 0.65);
        let critic_secs = critic_dl.duration_since(start).as_secs();
        let total_secs = run_dl.duration_since(start).as_secs();
        let reserved_secs = run_dl.duration_since(critic_dl).as_secs();
        assert_eq!(total_secs, 420);
        assert_eq!(critic_secs, 273);
        assert_eq!(
            reserved_secs, 147,
            "falsifiers must retain 35% of wall-clock budget"
        );

        // Fraction is clamped to [0.2, 0.9]
        let (clamped_hi, run_hi) = compute_stage_deadlines(start, Duration::from_secs(200), 1.5);
        assert_eq!(clamped_hi.duration_since(start).as_secs(), 180);
        assert_eq!(run_hi.duration_since(clamped_hi).as_secs(), 20);
    }

    #[test]
    fn test_is_rate_limit_error_matches_429_and_avoids_false_positives() {
        assert!(is_rate_limit_error(
            "inference runtime error: 429 Too Many Requests"
        ));
        assert!(is_rate_limit_error(
            "APIError: HTTP 429 rate_limit_exceeded"
        ));
        assert!(is_rate_limit_error("usage_limit_reached: try again later"));
        assert!(is_rate_limit_error(
            r#"request failed: {"status":429,"error":"quota"}"#
        ));
        assert!(is_rate_limit_error("You have hit your limit for today"));
        assert!(is_rate_limit_error(
            "Claude Code returned an error result: You've hit your 5-hour limit · resets 8:40pm (Asia/Taipei)"
        ));
        assert!(is_rate_limit_error("status: 429 from upstream"));

        assert!(!is_rate_limit_error("parse error at src/pipeline.rs:429"));
        assert!(!is_rate_limit_error("invalid JSON on line 429"));
        assert!(!is_rate_limit_error("stage timed out after 4290 ms"));
        assert!(!is_rate_limit_error("step budget exhausted"));
    }

    #[test]
    fn test_reconcile_xbound_outcome_degrades_budget_exhaustion_when_shards_ok() {
        let mut s1b = CriticOutcome {
            candidates: Vec::new(),
            had_stage_error: true,
            budget_exhausted_only: true,
            diagnostics: vec![StageDiagnostic::new(
                "xbound_critic",
                "error",
                "step budget exhausted",
            )],
            ..Default::default()
        };
        reconcile_xbound_outcome(true, &mut s1b);
        assert!(!s1b.had_stage_error);
        assert_eq!(s1b.diagnostics[0].status, "warning");
        assert!(
            s1b.diagnostics[0]
                .message
                .contains("degraded to coverage warning")
        );

        // When a shard critic failed, xbound budget exhaustion must stay fail-closed.
        let mut s1b_with_shard_err = CriticOutcome {
            candidates: Vec::new(),
            had_stage_error: true,
            budget_exhausted_only: true,
            diagnostics: vec![StageDiagnostic::new(
                "xbound_critic",
                "error",
                "step budget exhausted",
            )],
            ..Default::default()
        };
        reconcile_xbound_outcome(false, &mut s1b_with_shard_err);
        assert!(s1b_with_shard_err.had_stage_error);
        assert_eq!(s1b_with_shard_err.diagnostics[0].status, "error");

        // Non-budget errors must stay fail-closed even when all shard critics completed.
        let mut s1b_net_err = CriticOutcome {
            candidates: Vec::new(),
            had_stage_error: true,
            budget_exhausted_only: false,
            diagnostics: vec![StageDiagnostic::new(
                "xbound_critic",
                "error",
                "connection reset by peer",
            )],
            ..Default::default()
        };
        reconcile_xbound_outcome(true, &mut s1b_net_err);
        assert!(s1b_net_err.had_stage_error);
        assert_eq!(s1b_net_err.diagnostics[0].status, "error");
    }

    #[test]
    fn test_evaluate_diff_preflight_guard_overflow_truncation_and_override() {
        let make_plan = |truncated: Vec<&str>, overflow: Vec<&str>| shard::ShardPlan {
            shards: Vec::new(),
            max_shard_bytes: shard::MAX_SHARD_BYTES,
            generated_files: Vec::new(),
            test_files: Vec::new(),
            prod_files_included: 10,
            truncated_prod_files: truncated.into_iter().map(str::to_string).collect(),
            overflow_prod_files: overflow.into_iter().map(str::to_string).collect(),
            has_schema_or_protocol_changes: false,
        };

        // Small diff: no error, no warning
        let small = make_plan(vec!["src/a.rs"], vec![]);
        assert!(
            evaluate_diff_preflight_guard(&small, &[], None, false)
                .unwrap()
                .is_none()
        );

        // Advisory warning at >= DEFAULT_TRUNCATED_WARN_THRESHOLD (3)
        let warn_plan = make_plan(vec!["src/a.rs", "src/b.rs", "src/c.rs"], vec![]);
        let diag = evaluate_diff_preflight_guard(&warn_plan, &[], None, false)
            .unwrap()
            .expect("expected preflight warning diagnostic");
        assert_eq!(diag.stage, "diff_preflight");
        assert_eq!(diag.status, "warning");

        // Hard guard via max_truncated_prod_files
        let err = evaluate_diff_preflight_guard(&warn_plan, &[], Some(2), false).unwrap_err();
        assert!(err.0.contains("3 production file(s) truncated (limit: 2)"));

        // Override bypasses hard guard and falls back to warning
        let override_diag = evaluate_diff_preflight_guard(&warn_plan, &[], Some(2), true)
            .unwrap()
            .expect("expected warning when overridden");
        assert_eq!(override_diag.status, "warning");

        // Shard overflow fails fast unless overridden
        let overflow_plan = make_plan(vec![], vec!["src/z.rs"]);
        let files = [
            ("src/z.rs", "D"),
            ("src/removed.rs", "D"),
            ("src/modified.rs", "M"),
            ("src/added.rs", "A"),
            ("src/renamed.rs", "R100"),
        ]
        .map(|(path, status)| git::ChangedFile {
            path: path.to_string(),
            old_path: None,
            status: status.to_string(),
            is_test: false,
            added: 0,
            deleted: 0,
        });
        let overflow_err =
            evaluate_diff_preflight_guard(&overflow_plan, &files, None, false).unwrap_err();
        assert!(overflow_err.0.contains("exceeded MAX_SHARDS"));
        assert!(overflow_err.0.contains("2 deleted, 3 non-deleted file(s)"));
        assert!(overflow_err.0.contains("--base <ref> --head <ref>"));
        assert!(overflow_err.0.contains("[diff].exclude_globs"));
        assert!(
            overflow_err
                .0
                .contains("--allow-oversized-diff only to proceed with incomplete coverage")
        );

        let deletion_only =
            evaluate_diff_preflight_guard(&overflow_plan, &files[..2], None, false).unwrap_err();
        assert!(deletion_only.0.contains("2 deleted, 0 non-deleted file(s)"));
        let no_deletions =
            evaluate_diff_preflight_guard(&overflow_plan, &files[2..], None, false).unwrap_err();
        assert!(no_deletions.0.contains("0 deleted, 3 non-deleted file(s)"));
        assert!(
            evaluate_diff_preflight_guard(&overflow_plan, &files, None, true)
                .unwrap()
                .is_none()
        );
    }
}
