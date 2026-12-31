use crate::approach_gate::{self, FileGateSummary, GateEvaluation};
use crate::auth::{ResolvedAuth, ServiceTier};
use crate::config::{
    BudgetsConfig, DEFAULT_APPROACH_STAGE_A_STEPS, DEFAULT_APPROACH_STAGE_B_STEPS,
    DEFAULT_APPROACH_STAGE_TIMEOUT_SECS, DEFAULT_APPROACH_TOTAL_TIMEOUT_SECS,
};
use crate::git;
use crate::kagami::{
    ChangedBoundarySummary, DeadFindings, FileStructure, KagamiPreflight, SimilarFindings,
};
use crate::pipeline::extract_json_object;
use crate::prompts;
use crate::runner::{self, RepoReadContext, StageConfig, ToolProfile};
use crate::types::{
    ApproachCurrentCost, ApproachEstimatedReduction, ApproachFinding, ApproachGateDecision,
    ApproachMeta, ApproachMode, ApproachProposedAlternative, ApproachSteelmanDefense,
    DecisionEntry, RoutingInfo, StageDiagnostic,
};
use anyhow::{Context, Result, bail};
use kagami::model::{Confidence, SymbolKind};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub const MAX_CONTEXT_PACKET_BYTES: usize = 18 * 1024;
const MAX_PR_CONTEXT_BYTES: usize = 4 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApproachBudget {
    pub stage_a_max_steps: usize,
    pub stage_b_max_steps: usize,
    pub stage_timeout_secs: u64,
    pub total_cap_secs: u64,
}

pub fn resolve_approach_budget(
    cfg: &BudgetsConfig,
    effective_critic_steps: usize,
    effective_falsifier_steps: usize,
    effective_timeout_secs: u64,
) -> ApproachBudget {
    let stage_a_max_steps = cfg
        .approach_stage_a_steps
        .unwrap_or_else(|| {
            DEFAULT_APPROACH_STAGE_A_STEPS
                .max(effective_critic_steps / 2)
                .min(24)
        })
        .max(1);
    let stage_b_max_steps = cfg
        .approach_stage_b_steps
        .unwrap_or_else(|| {
            DEFAULT_APPROACH_STAGE_B_STEPS
                .max(effective_falsifier_steps)
                .min(28)
        })
        .max(1);
    let total_cap_secs = cfg
        .approach_total_timeout_secs
        .unwrap_or_else(|| {
            DEFAULT_APPROACH_TOTAL_TIMEOUT_SECS.max((effective_timeout_secs * 2) / 3)
        })
        .min(effective_timeout_secs.max(30))
        .max(15);
    let stage_timeout_secs = cfg
        .approach_stage_timeout_secs
        .unwrap_or_else(|| DEFAULT_APPROACH_STAGE_TIMEOUT_SECS.max(effective_timeout_secs / 3))
        .min(total_cap_secs)
        .max(15);
    ApproachBudget {
        stage_a_max_steps,
        stage_b_max_steps,
        stage_timeout_secs,
        total_cap_secs,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ApproachPrIntent {
    pub pr_context: String,
    pub commit_subjects: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NewSurfaceInventory {
    pub public_types: Vec<String>,
    pub unsafe_and_syscalls: Vec<String>,
    pub routes: Vec<String>,
    pub manifest_deltas: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RepoPrimitives {
    pub manifests: Vec<String>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeadScaffoldingItem {
    pub file: String,
    pub symbol: String,
    pub kind: SymbolKind,
    pub reason: String,
    pub lines: [usize; 2],
    pub confidence: Confidence,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeadScaffoldingSummary {
    pub total_dead: usize,
    pub unreferenced: usize,
    pub unreachable_clusters: usize,
    pub items: Vec<DeadScaffoldingItem>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub truncated: bool,
}

impl DeadScaffoldingSummary {
    fn from_findings(dead: &DeadFindings) -> Option<Self> {
        let report = &dead.report;
        (report.total_dead > 0).then(|| Self {
            total_dead: report.total_dead,
            unreferenced: report.unreferenced,
            unreachable_clusters: report.unreachable_clusters,
            items: report
                .symbols
                .iter()
                .take(15)
                .map(|s| DeadScaffoldingItem {
                    file: s.file.clone(),
                    symbol: s.symbol.clone(),
                    kind: s.kind,
                    reason: s.reason.clone(),
                    lines: [s.span.start_line, s.span.end_line],
                    confidence: s.confidence,
                })
                .collect(),
            truncated: dead.truncated || report.symbols.len() > 15,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SimilarImplementationItem {
    pub file_a: String,
    pub symbol_a: String,
    pub lines_a: [usize; 2],
    pub file_b: String,
    pub symbol_b: String,
    pub lines_b: [usize; 2],
    pub score: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SimilarImplementationsSummary {
    pub total_pairs: usize,
    pub items: Vec<SimilarImplementationItem>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub truncated: bool,
}

impl SimilarImplementationsSummary {
    fn from_findings(similar: &SimilarFindings) -> Option<Self> {
        (!similar.pairs.is_empty()).then(|| Self {
            total_pairs: similar.total_pairs,
            items: similar
                .pairs
                .iter()
                .take(10)
                .map(|p| SimilarImplementationItem {
                    file_a: p.file_a.clone(),
                    symbol_a: p.symbol_a.clone(),
                    lines_a: [p.span_a.start_line, p.span_a.end_line],
                    file_b: p.file_b.clone(),
                    symbol_b: p.symbol_b.clone(),
                    lines_b: [p.span_b.start_line, p.span_b.end_line],
                    score: (p.score * 1000.0).round() / 1000.0,
                })
                .collect(),
            truncated: similar.truncated || similar.pairs.len() > 10,
        })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct KagamiBoundaryMap {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_symbol_boundaries: Option<ChangedBoundarySummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dead_scaffolding: Option<DeadScaffoldingSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub similar_implementations: Option<SimilarImplementationsSummary>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ApproachContextPacket {
    pub pr_intent: ApproachPrIntent,
    pub file_concentration: Vec<FileGateSummary>,
    pub kagami_boundary_map: KagamiBoundaryMap,
    pub new_surface_inventory: NewSurfaceInventory,
    pub repo_primitives: RepoPrimitives,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ApproachCandidate {
    pub problem_statement: String,
    pub current_approach_cost: ApproachCurrentCost,
    pub failure_class_risk: String,
    pub proposed_alternative: ApproachProposedAlternative,
    pub tradeoffs: Vec<String>,
    pub estimated_reduction: ApproachEstimatedReduction,
}

#[derive(Debug, Deserialize)]
struct StageAResponse {
    candidates: Vec<ApproachCandidate>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
enum StageBDecision {
    #[serde(rename = "UPHOLD")]
    Uphold,
    #[serde(rename = "DROP")]
    Drop,
}

#[derive(Debug, Deserialize)]
struct StageBResponse {
    decision: StageBDecision,
    #[serde(default)]
    drop_reason: String,
    steelman_defense_considered: ApproachSteelmanDefense,
    #[serde(default)]
    refined_reduction: Option<ApproachEstimatedReduction>,
}

#[derive(Default)]
pub struct ApproachOutcome {
    pub findings: Vec<ApproachFinding>,
    pub meta: ApproachMeta,
    pub dropped_log_entries: Vec<DecisionEntry>,
}

impl ApproachOutcome {
    pub fn diagnostic(&self) -> Option<StageDiagnostic> {
        self.meta.gate.triggered.then(|| match &self.meta.error {
            Some(error) => StageDiagnostic::new("approach", "error", error),
            None => StageDiagnostic::new("approach", "ok", ""),
        })
    }
}

/// Rust-core invariant from SPEC-0002 Section 5:
/// Drop any promoted finding where loc_reduction_pct < 50 && state_reduction_pct < 50 && !eliminates_failure_class.
pub fn satisfies_reduction_invariant(est: &ApproachEstimatedReduction) -> bool {
    est.loc_reduction_pct >= 50 || est.state_reduction_pct >= 50 || est.eliminates_failure_class
}

fn promote_stage_b_candidate(
    id: String,
    cand: ApproachCandidate,
    stage_b: StageBResponse,
) -> Result<ApproachFinding, String> {
    if stage_b.decision != StageBDecision::Uphold {
        let reason = if stage_b.drop_reason.trim().is_empty() {
            "stage B decision=DROP".to_string()
        } else {
            stage_b.drop_reason
        };
        return Err(reason);
    }
    let est = stage_b
        .refined_reduction
        .unwrap_or(cand.estimated_reduction);
    if !satisfies_reduction_invariant(&est) {
        return Err(format!(
            "failed reduction invariant (loc={}%, state={}%, eliminates_failure_class={})",
            est.loc_reduction_pct, est.state_reduction_pct, est.eliminates_failure_class
        ));
    }
    if stage_b
        .steelman_defense_considered
        .strongest_defense
        .trim()
        .is_empty()
        || stage_b
            .steelman_defense_considered
            .why_alternative_still_wins
            .trim()
            .is_empty()
    {
        return Err("missing steelman_defense_considered".to_string());
    }
    if cand.proposed_alternative.grounded_primitives.is_empty() {
        return Err("missing grounded_primitives in proposed_alternative".to_string());
    }
    Ok(ApproachFinding {
        id,
        blocking: false,
        problem_statement: cand.problem_statement,
        current_approach_cost: cand.current_approach_cost,
        failure_class_risk: cand.failure_class_risk,
        proposed_alternative: cand.proposed_alternative,
        tradeoffs: cand.tradeoffs,
        estimated_reduction: est,
        steelman_defense_considered: stage_b.steelman_defense_considered,
    })
}

pub(crate) fn bounded_pr_context(text: &str) -> String {
    truncate_utf8(text.trim(), MAX_PR_CONTEXT_BYTES)
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut cut = max_bytes;
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}...[truncated]", &s[..cut])
}

fn build_new_surface_inventory<'a>(
    paths: impl Iterator<Item = &'a str>,
    diffs: &git::PinnedDiff,
    structure: &HashMap<String, FileStructure>,
) -> NewSurfaceInventory {
    let mut public_types = Vec::new();
    let mut unsafe_and_syscalls = Vec::new();
    let mut routes = Vec::new();
    let mut manifest_deltas = Vec::new();

    let mut files: Vec<_> = paths.collect();
    files.sort();

    for path in files {
        let lines = diffs.added_lines(path).map(str::trim);
        if approach_gate::is_manifest(path) {
            let remaining = 30 - manifest_deltas.len();
            manifest_deltas.extend(
                lines
                    .filter(|s| !s.is_empty() && !s.starts_with('#') && !s.starts_with("//"))
                    .take(remaining)
                    .map(|s| format!("{path}: {}", truncate_utf8(s, 120))),
            );
            continue;
        }
        let Some(facts) = structure.get(path) else {
            continue;
        };
        for (i, line) in lines.enumerate() {
            let excerpt = || format!("{path}: {}", truncate_utf8(line, 120));
            if public_types.len() < FileStructure::MAX_PUBLIC && facts.public_types.contains(&i) {
                public_types.push(excerpt());
            }
            if unsafe_and_syscalls.len() < FileStructure::MAX_LOW_LEVEL
                && facts.low_level.contains(&i)
            {
                unsafe_and_syscalls.push(excerpt());
            }
            if routes.len() < FileStructure::MAX_ROUTES && facts.routes.contains(&i) {
                routes.push(excerpt());
            }
        }
    }

    NewSurfaceInventory {
        public_types,
        unsafe_and_syscalls,
        routes,
        manifest_deltas,
    }
}

fn collect_repo_primitives(
    ctx: &RepoReadContext,
    gate: &GateEvaluation,
    exclude_globs: &[String],
) -> RepoPrimitives {
    // Reuse the pinned tree listing, even for manifests Kagami doesn't
    // parse. A failed graph must not make us read the working directory.
    let fallback;
    let paths = match ctx.kagami.head_paths() {
        Some(paths) => paths,
        None => {
            let raw = git::git_bytes(
                &ctx.repo,
                &[
                    "ls-tree",
                    "-rz",
                    "--full-tree",
                    "--name-only",
                    &ctx.head_sha,
                ],
            )
            .unwrap_or_default();
            fallback = raw
                .split(|&b| b == 0)
                .filter_map(|p| std::str::from_utf8(p).ok())
                .filter(|path| approach_gate::is_manifest(path))
                .map(str::to_owned)
                .collect();
            &fallback
        }
    };
    let touched_dirs: HashSet<_> = gate
        .file_summaries
        .iter()
        .map(|f| &f.path)
        .chain(&gate.manifest_changes)
        .flat_map(|path| path.match_indices('/').map(move |(i, _)| &path[..i]))
        .collect();
    let mut candidates: Vec<_> = paths
        .iter()
        .filter(|p| {
            approach_gate::is_manifest(p)
                && !approach_gate::is_vendored(p)
                && !kagami::lang::is_test_path(p)
                && !git::is_generated_or_artifact(p, exclude_globs)
        })
        .collect();
    // Prefer the workspace and members that own the changed files over
    // unrelated packages. Limit both Git probes and bytes per manifest.
    candidates.sort_unstable_by_key(|path| {
        let (priority, depth) = match path.rsplit_once('/') {
            None => (0, 0),
            Some((dir, _)) if touched_dirs.contains(dir) => {
                (1, usize::MAX - dir.matches('/').count())
            }
            Some((dir, _)) => (2, dir.matches('/').count()),
        };
        (priority, depth, *path)
    });
    let manifests = candidates
        .into_iter()
        .take(8)
        .filter_map(|path| {
            let (_, content) = git::read_blob_prefix(&ctx.repo, &ctx.head_sha, path, 1600)?;
            let compact = truncate_utf8(&git::numbered_lines(&content, 1, 140), 1600);
            Some(format!("=== {path} ===\n{compact}"))
        })
        .collect();
    RepoPrimitives { manifests }
}

fn build_context_packet(
    ctx: &RepoReadContext,
    pr_context_text: &str,
    gate_eval: &GateEvaluation,
    evidence: &KagamiPreflight,
    exclude_globs: &[String],
) -> ApproachContextPacket {
    let pr_intent = ApproachPrIntent {
        pr_context: bounded_pr_context(pr_context_text),
        commit_subjects: git::commit_subjects(&ctx.repo, &ctx.base_sha, &ctx.head_sha, 30),
    };
    let file_concentration = gate_eval.file_summaries.iter().take(25).cloned().collect();
    let changed_symbol_boundaries = evidence.boundaries.clone().map(|mut b| {
        if b.symbols.len() > 20 {
            b.symbols.truncate(20);
            b.truncated = true;
        }
        b
    });
    let kagami_boundary_map = KagamiBoundaryMap {
        changed_symbol_boundaries,
        dead_scaffolding: evidence
            .dead
            .as_ref()
            .and_then(DeadScaffoldingSummary::from_findings),
        similar_implementations: evidence
            .similar
            .as_ref()
            .and_then(SimilarImplementationsSummary::from_findings),
    };
    // Only a triggered stage needs this inventory. Reuse the eligible paths
    // from the gate rather than carrying a second copy of every addition.
    let new_surface_inventory = build_new_surface_inventory(
        gate_eval
            .file_summaries
            .iter()
            .map(|file| file.path.as_str())
            .chain(gate_eval.manifest_changes.iter().map(String::as_str)),
        &ctx.diffs,
        &evidence.structure,
    );
    let repo_primitives = collect_repo_primitives(ctx, gate_eval, exclude_globs);

    ApproachContextPacket {
        pr_intent,
        file_concentration,
        kagami_boundary_map,
        new_surface_inventory,
        repo_primitives,
    }
}

fn trim_kagami_boundary_map(
    map: &mut KagamiBoundaryMap,
    max_boundary_syms: usize,
    max_ext_files: usize,
    max_bridges: usize,
    max_dead_items: usize,
    max_similar_items: usize,
) {
    if let Some(ref mut b) = map.changed_symbol_boundaries {
        if b.symbols.len() > max_boundary_syms {
            b.symbols.truncate(max_boundary_syms);
            b.truncated = true;
        }
        for sym in &mut b.symbols {
            if sym.external_caller_files.len() > max_ext_files {
                sym.external_caller_files.truncate(max_ext_files);
                b.truncated = true;
            }
            if sym.external_callee_files.len() > max_ext_files {
                sym.external_callee_files.truncate(max_ext_files);
                b.truncated = true;
            }
            if sym.bridges.len() > max_bridges {
                sym.bridges.truncate(max_bridges);
                b.truncated = true;
            }
        }
    }
    if let Some(ref mut d) = map.dead_scaffolding
        && d.items.len() > max_dead_items
    {
        d.items.truncate(max_dead_items);
        d.truncated = true;
    }
    if let Some(ref mut s) = map.similar_implementations
        && s.items.len() > max_similar_items
    {
        s.items.truncate(max_similar_items);
        s.truncated = true;
    }
}

/// Serializes ApproachContextPacket strictly within max_bytes (18 KB) without raw diffs,
/// trimming sections proportionally so high-signal Kagami summaries survive tight budgets.
pub fn serialize_bounded_packet(
    packet: &mut ApproachContextPacket,
    max_bytes: usize,
) -> Result<String> {
    let mut encoded = serde_json::to_string(packet)?;
    if encoded.len() <= max_bytes {
        return Ok(encoded);
    }

    // Pass 1: Gentle proportional trim across bulky non-Kagami and Kagami sections
    for m in &mut packet.repo_primitives.manifests {
        *m = truncate_utf8(m, 800);
    }
    packet.pr_intent.pr_context = truncate_utf8(&packet.pr_intent.pr_context, 2500);
    packet.new_surface_inventory.public_types.truncate(25);
    packet
        .new_surface_inventory
        .unsafe_and_syscalls
        .truncate(20);
    packet.new_surface_inventory.routes.truncate(15);
    packet.new_surface_inventory.manifest_deltas.truncate(15);
    trim_kagami_boundary_map(&mut packet.kagami_boundary_map, 12, 5, 5, 10, 6);
    encoded = serde_json::to_string(packet)?;
    if encoded.len() <= max_bytes {
        return Ok(encoded);
    }

    // Pass 2: Medium proportional trim preserving top entries in every Kagami section
    for m in &mut packet.repo_primitives.manifests {
        *m = truncate_utf8(m, 400);
    }
    packet.repo_primitives.manifests.truncate(2);
    packet.pr_intent.pr_context = truncate_utf8(&packet.pr_intent.pr_context, 1500);
    packet.pr_intent.commit_subjects.truncate(15);
    packet.file_concentration.truncate(15);
    packet.new_surface_inventory.public_types.truncate(12);
    packet
        .new_surface_inventory
        .unsafe_and_syscalls
        .truncate(12);
    packet.new_surface_inventory.routes.truncate(8);
    packet.new_surface_inventory.manifest_deltas.truncate(8);
    trim_kagami_boundary_map(&mut packet.kagami_boundary_map, 6, 3, 3, 5, 3);
    encoded = serde_json::to_string(packet)?;
    if encoded.len() <= max_bytes {
        return Ok(encoded);
    }

    // Pass 3: Tight proportional trim still keeping top Kagami items + total counts
    for m in &mut packet.repo_primitives.manifests {
        *m = truncate_utf8(m, 200);
    }
    packet.repo_primitives.manifests.truncate(1);
    packet.pr_intent.pr_context = truncate_utf8(&packet.pr_intent.pr_context, 800);
    packet.pr_intent.commit_subjects.truncate(8);
    packet.file_concentration.truncate(10);
    packet.new_surface_inventory.public_types.truncate(6);
    packet.new_surface_inventory.unsafe_and_syscalls.truncate(6);
    packet.new_surface_inventory.routes.truncate(4);
    packet.new_surface_inventory.manifest_deltas.truncate(4);
    trim_kagami_boundary_map(&mut packet.kagami_boundary_map, 3, 2, 2, 3, 2);
    encoded = serde_json::to_string(packet)?;
    if encoded.len() <= max_bytes {
        return Ok(encoded);
    }

    // Pass 4: Deterministic round-robin pruning to guarantee <= max_bytes without prematurely
    // nulling entire Kagami sections.
    while encoded.len() > max_bytes {
        let mut shrunk = false;
        if !packet.repo_primitives.manifests.is_empty() {
            packet.repo_primitives.manifests.pop();
            shrunk = true;
        }
        if !packet.pr_intent.commit_subjects.is_empty() {
            packet.pr_intent.commit_subjects.pop();
            shrunk = true;
        }
        if !packet.new_surface_inventory.manifest_deltas.is_empty() {
            packet.new_surface_inventory.manifest_deltas.pop();
            shrunk = true;
        }
        if !packet.new_surface_inventory.routes.is_empty() {
            packet.new_surface_inventory.routes.pop();
            shrunk = true;
        }
        if !packet.new_surface_inventory.unsafe_and_syscalls.is_empty() {
            packet.new_surface_inventory.unsafe_and_syscalls.pop();
            shrunk = true;
        }
        if !packet.new_surface_inventory.public_types.is_empty() {
            packet.new_surface_inventory.public_types.pop();
            shrunk = true;
        }
        if packet.file_concentration.len() > 1 {
            packet.file_concentration.pop();
            shrunk = true;
        }
        if let Some(ref mut s) = packet.kagami_boundary_map.similar_implementations
            && s.items.len() > 1
        {
            s.items.pop();
            s.truncated = true;
            shrunk = true;
        }
        if let Some(ref mut d) = packet.kagami_boundary_map.dead_scaffolding
            && d.items.len() > 1
        {
            d.items.pop();
            d.truncated = true;
            shrunk = true;
        }
        if let Some(ref mut b) = packet.kagami_boundary_map.changed_symbol_boundaries
            && b.symbols.len() > 1
        {
            b.symbols.pop();
            b.truncated = true;
            shrunk = true;
        }

        if !shrunk {
            if !packet.pr_intent.pr_context.is_empty() {
                packet.pr_intent.pr_context.clear();
            } else if let Some(ref mut s) = packet.kagami_boundary_map.similar_implementations
                && !s.items.is_empty()
            {
                s.items.clear();
                s.truncated = true;
            } else if let Some(ref mut d) = packet.kagami_boundary_map.dead_scaffolding
                && !d.items.is_empty()
            {
                d.items.clear();
                d.truncated = true;
            } else if let Some(ref mut b) = packet.kagami_boundary_map.changed_symbol_boundaries
                && !b.symbols.is_empty()
            {
                b.symbols.clear();
                b.truncated = true;
            } else if !packet.file_concentration.is_empty() {
                packet.file_concentration.clear();
            } else if packet.kagami_boundary_map.similar_implementations.is_some() {
                packet.kagami_boundary_map.similar_implementations = None;
            } else if packet.kagami_boundary_map.dead_scaffolding.is_some() {
                packet.kagami_boundary_map.dead_scaffolding = None;
            } else if packet
                .kagami_boundary_map
                .changed_symbol_boundaries
                .is_some()
            {
                packet.kagami_boundary_map.changed_symbol_boundaries = None;
            } else {
                bail!(
                    "ApproachContextPacket still exceeds {} bytes ({} bytes) after pruning",
                    max_bytes,
                    encoded.len()
                );
            }
        }
        encoded = serde_json::to_string(packet)?;
    }
    Ok(encoded)
}

fn stage_a_schema() -> Value {
    json!({
        "type": "object", "additionalProperties": false,
        "required": ["candidates"],
        "properties": {
            "candidates": {
                "type": "array",
                "maxItems": 2,
                "items": {
                    "type": "object", "additionalProperties": false,
                    "required": ["problem_statement", "current_approach_cost", "failure_class_risk", "proposed_alternative", "tradeoffs", "estimated_reduction"],
                    "properties": {
                        "problem_statement": { "type": "string" },
                        "current_approach_cost": {
                            "type": "object", "additionalProperties": false,
                            "required": ["prod_loc", "files", "complexity_summary"],
                            "properties": {
                                "prod_loc": { "type": "integer" },
                                "files": { "type": "array", "items": { "type": "string" } },
                                "complexity_summary": { "type": "string" }
                            }
                        },
                        "failure_class_risk": { "type": "string" },
                        "proposed_alternative": {
                            "type": "object", "additionalProperties": false,
                            "required": ["summary", "abstraction_boundary", "grounded_primitives", "implementation_sketch"],
                            "properties": {
                                "summary": { "type": "string" },
                                "abstraction_boundary": { "type": "string" },
                                "grounded_primitives": { "type": "array", "items": { "type": "string" } },
                                "implementation_sketch": { "type": "string" }
                            }
                        },
                        "tradeoffs": { "type": "array", "items": { "type": "string" } },
                        "estimated_reduction": {
                            "type": "object", "additionalProperties": false,
                            "required": ["loc_reduction_pct", "state_reduction_pct", "eliminates_failure_class", "rationale"],
                            "properties": {
                                "loc_reduction_pct": { "type": "integer" },
                                "state_reduction_pct": { "type": "integer" },
                                "eliminates_failure_class": { "type": "boolean" },
                                "rationale": { "type": "string" }
                            }
                        }
                    }
                }
            }
        }
    })
}

fn stage_b_schema() -> Value {
    json!({
        "type": "object", "additionalProperties": false,
        "required": ["decision", "drop_reason", "steelman_defense_considered", "refined_reduction"],
        "properties": {
            "decision": { "type": "string", "enum": ["UPHOLD", "DROP"] },
            "drop_reason": { "type": "string" },
            "steelman_defense_considered": {
                "type": "object", "additionalProperties": false,
                "required": ["strongest_defense", "why_alternative_still_wins"],
                "properties": {
                    "strongest_defense": { "type": "string" },
                    "why_alternative_still_wins": { "type": "string" }
                }
            },
            "refined_reduction": {
                "type": "object", "additionalProperties": false,
                "required": ["loc_reduction_pct", "state_reduction_pct", "eliminates_failure_class", "rationale"],
                "properties": {
                    "loc_reduction_pct": { "type": "integer" },
                    "state_reduction_pct": { "type": "integer" },
                    "eliminates_failure_class": { "type": "boolean" },
                    "rationale": { "type": "string" }
                }
            }
        }
    })
}

pub struct ApproachPlan {
    pub gate: ApproachGateDecision,
    pub growth_focus: Option<String>,
    packet: Result<String>,
    budget: ApproachBudget,
    pub read_ctx: Arc<RepoReadContext>,
}

impl ApproachPlan {
    // Build the packet once on the preflight worker, not on the executor
    // or for changes that won't use inference.
    pub fn prepare(
        read_ctx: Arc<RepoReadContext>,
        pr_context: &str,
        gate: GateEvaluation,
        evidence: &KagamiPreflight,
        exclude_globs: &[String],
        budget: ApproachBudget,
    ) -> Self {
        let packet = if gate.decision.triggered {
            let mut packet =
                build_context_packet(&read_ctx, pr_context, &gate, evidence, exclude_globs);
            serialize_bounded_packet(&mut packet, MAX_CONTEXT_PACKET_BYTES)
        } else {
            Ok(String::new())
        };
        Self {
            gate: gate.decision,
            growth_focus: gate.growth_focus,
            packet,
            budget,
            read_ctx,
        }
    }

    pub fn failed(&self, error: String) -> ApproachOutcome {
        ApproachOutcome {
            meta: ApproachMeta {
                status: "skipped_error".into(),
                error: Some(error),
                gate: self.gate.clone(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    pub async fn run(
        self: Arc<Self>,
        auth: ResolvedAuth,
        routing: RoutingInfo,
        service_tier: ServiceTier,
        overall_deadline: Instant,
        llm_sem: Arc<tokio::sync::Semaphore>,
        log_round: Option<(usize, usize)>,
    ) -> Result<ApproachOutcome> {
        if !self.gate.triggered {
            return Ok(ApproachOutcome {
                meta: ApproachMeta {
                    status: if self.gate.override_mode == ApproachMode::Off {
                        "disabled"
                    } else {
                        "gated_out"
                    }
                    .into(),
                    gate: self.gate.clone(),
                    ..Default::default()
                },
                ..Default::default()
            });
        }
        let packet_json = self
            .packet
            .as_ref()
            .map_err(|err| anyhow::anyhow!("{err:#}"))?;
        let budget = self.budget;
        let read_ctx = &self.read_ctx;
        let approach_deadline =
            overall_deadline.min(Instant::now() + Duration::from_secs(budget.total_cap_secs));
        let stage_timeout_ms = budget.stage_timeout_secs.saturating_mul(1_000);
        let stage_config = |max_steps, remaining: u64| StageConfig {
            stage: "approach".into(),
            auth: auth.clone(),
            model: routing.critic_model.clone(),
            service_tier,
            thinking_effort: routing.critic_effort.clone(),
            max_steps,
            timeout_ms: remaining.min(stage_timeout_ms),
            prefix_ready: None,
            initial_turn_state: None,
        };
        let minimum = Duration::from_secs(5);
        let schema_a_str = serde_json::to_string(&stage_a_schema())?;
        let focus = self.growth_focus.as_deref().unwrap_or_default();
        let stage_a_input = format!(
            "Gate Reasons: {:?}{focus}\n\nZoom-Out Context Packet (JSON, raw unified diffs intentionally omitted):\n{packet_json}\n\nSchema:\n{schema_a_str}",
            self.gate.reasons
        );
        let stage_a_out = {
            let (_permit, remaining) =
                runner::acquire_stage_slot(&llm_sem, approach_deadline, minimum)
                    .await?
                    .context("Approach Stage A skipped: insufficient time remaining")?;
            let stage_a_cfg = stage_config(budget.stage_a_max_steps, remaining);
            runner::run_stage(
                &stage_a_cfg,
                Arc::clone(read_ctx),
                format!(
                    "{}\n{}",
                    prompts::SHARED_SYSTEM_INSTRUCTIONS,
                    prompts::APPROACH_CHALLENGER
                ),
                stage_a_input,
                ToolProfile::ApproachStageA,
                format!("kantei-approach-a-{}", read_ctx.head_sha),
            )
            .await
            .context("Approach Challenger Stage A failed")?
        };
        let mut errors: Vec<String> = Vec::new();
        if stage_a_out.budget_exhausted {
            errors.push(format!(
                "Stage A exhausted step budget ({} steps)",
                budget.stage_a_max_steps
            ));
        }

        let mut stage_a_parsed: StageAResponse =
            serde_json::from_str(extract_json_object(&stage_a_out.text))
                .context("parse Approach Stage A JSON")?;
        stage_a_parsed.candidates.truncate(2);
        let candidates_proposed = stage_a_parsed.candidates.len();

        // Stage B: Parallel per-candidate Steelman / Falsifier with FULL read-only Code Mode (including git_diff)
        let schema_b_str = serde_json::to_string(&stage_b_schema())?;
        let mut handles = tokio::task::JoinSet::new();
        for (idx, cand) in stage_a_parsed.candidates.into_iter().enumerate() {
            let Some((permit, remaining)) =
                runner::acquire_stage_slot(&llm_sem, approach_deadline, minimum).await?
            else {
                errors.push(format!(
                    "Stage B candidate #{idx} skipped: insufficient time remaining"
                ));
                break;
            };
            let cfg_b = stage_config(budget.stage_b_max_steps, remaining);
            let rctx = Arc::clone(read_ctx);
            let cand_json = serde_json::to_string_pretty(&cand)?;
            let input = format!(
                "Zoom-Out Context Packet:\n{packet_json}\n\nStage A Candidate #{idx} to Steelman / Falsify:\n{cand_json}\n\nSchema:\n{schema_b_str}"
            );
            let key = format!("kantei-approach-b-{}-{idx}", read_ctx.head_sha);
            handles.spawn(async move {
                let _permit = permit;
                let out = runner::run_stage(
                    &cfg_b,
                    rctx,
                    format!(
                        "{}\n{}",
                        prompts::SHARED_SYSTEM_INSTRUCTIONS,
                        prompts::APPROACH_STEELMAN
                    ),
                    input,
                    ToolProfile::FullReadOnly,
                    key,
                )
                .await;
                (idx, cand, out)
            });
        }

        let mut findings = Vec::new();
        let mut dropped_log_entries = Vec::new();
        let mut candidates_dropped = candidates_proposed - handles.len();
        let now_rfc3339 = OffsetDateTime::now_utc()
            .format(&Rfc3339)
            .unwrap_or_default();

        // Dropping the group on deadline also cancels its outstanding sidecars.
        let mut results = Vec::new();
        while let Some(result) = handles.join_next().await {
            match result {
                Ok(triple) => results.push(triple),
                Err(e) => {
                    errors.push(format!("Stage B task panicked/cancelled: {e}"));
                    candidates_dropped += 1;
                }
            }
        }
        results.sort_by_key(|(idx, _, _)| *idx);
        for (idx, cand, res) in results {
            let out = match res {
                Ok(o) => o,
                Err(e) => {
                    errors.push(format!("Stage B candidate #{idx} failed: {e:#}"));
                    candidates_dropped += 1;
                    continue;
                }
            };
            if out.budget_exhausted {
                errors.push(format!(
                    "Stage B candidate #{idx} exhausted step budget ({} steps)",
                    budget.stage_b_max_steps
                ));
            }
            let parsed: StageBResponse = match serde_json::from_str(extract_json_object(&out.text))
            {
                Ok(p) => p,
                Err(e) => {
                    errors.push(format!("Stage B candidate #{idx} JSON parse error: {e}"));
                    candidates_dropped += 1;
                    continue;
                }
            };
            let first_file = cand
                .current_approach_cost
                .files
                .first()
                .cloned()
                .unwrap_or_else(|| "<architecture>".to_string());
            let summary_for_log = cand.problem_statement.clone();
            let finding_id = format!("A-{:03}", findings.len() + 1);
            match promote_stage_b_candidate(finding_id, cand, parsed) {
                Ok(f) => findings.push(f),
                Err(drop_reason) => {
                    candidates_dropped += 1;
                    let Some((round_number, prod_lines_added)) = log_round else {
                        continue;
                    };
                    dropped_log_entries.push(DecisionEntry {
                        round: round_number,
                        finding_id: None,
                        external_repro: None,
                        file: first_file,
                        summary: format!(
                            "Approach candidate dropped: {summary_for_log} ({drop_reason})"
                        ),
                        outcome: "approach_dropped".to_string(),
                        had_repro: false,
                        prod_loc_added: prod_lines_added,
                        recorded_at: now_rfc3339.clone(),
                    });
                }
            }
        }

        Ok(ApproachOutcome {
            meta: ApproachMeta {
                status: if errors.is_empty() {
                    "ran"
                } else {
                    "skipped_error"
                }
                .into(),
                gate: self.gate.clone(),
                candidates_proposed,
                candidates_upheld: findings.len(),
                candidates_dropped,
                error: (!errors.is_empty()).then(|| errors.join("; ")),
            },
            findings,
            dropped_log_entries,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_candidate(loc: u32, state: u32, eliminates: bool) -> ApproachCandidate {
        ApproachCandidate {
            problem_statement: "Provisional live diff preview for shell commands".to_string(),
            current_approach_cost: ApproachCurrentCost {
                prod_loc: 2830,
                files: vec!["src/shell_edit_stream.rs".to_string()],
                complexity_summary: "Hand-rolled 3-language incremental lexer".to_string(),
            },
            failure_class_risk: "Unbounded lexical edge-case spiral across JS/Shell/Python"
                .to_string(),
            proposed_alternative: ApproachProposedAlternative {
                summary: "Use post-completion OS diff capture or structured patch tool".to_string(),
                abstraction_boundary: "OS write observer / structured tool boundary".to_string(),
                grounded_primitives: vec!["codex-exec-track".to_string()],
                implementation_sketch: "Emit preview from apply_patch or settle on turn/completed"
                    .to_string(),
            },
            tradeoffs: vec![
                "No token-by-token provisional preview for raw bash redirections".to_string(),
            ],
            estimated_reduction: ApproachEstimatedReduction {
                loc_reduction_pct: loc,
                state_reduction_pct: state,
                eliminates_failure_class: eliminates,
                rationale: "Removes 3-language streaming lexer".to_string(),
            },
        }
    }

    #[test]
    fn test_reduction_invariant_enforced() {
        let fail = ApproachEstimatedReduction {
            loc_reduction_pct: 49,
            state_reduction_pct: 49,
            eliminates_failure_class: false,
            rationale: "modest cleanup".to_string(),
        };
        assert!(!satisfies_reduction_invariant(&fail));

        let pass_loc = ApproachEstimatedReduction {
            loc_reduction_pct: 50,
            state_reduction_pct: 0,
            eliminates_failure_class: false,
            rationale: "cuts half LoC".to_string(),
        };
        assert!(satisfies_reduction_invariant(&pass_loc));

        let pass_state = ApproachEstimatedReduction {
            loc_reduction_pct: 10,
            state_reduction_pct: 50,
            eliminates_failure_class: false,
            rationale: "cuts half state".to_string(),
        };
        assert!(satisfies_reduction_invariant(&pass_state));

        let pass_class = ApproachEstimatedReduction {
            loc_reduction_pct: 20,
            state_reduction_pct: 10,
            eliminates_failure_class: true,
            rationale: "eliminates TOCTOU symlink traversal class".to_string(),
        };
        assert!(satisfies_reduction_invariant(&pass_class));
    }

    #[test]
    fn test_promote_stage_b_enforces_invariant_and_steelman() {
        let weak_cand = sample_candidate(30, 20, false);
        let uphold = StageBResponse {
            decision: StageBDecision::Uphold,
            drop_reason: String::new(),
            steelman_defense_considered: ApproachSteelmanDefense {
                strongest_defense: "Users like live previews".to_string(),
                why_alternative_still_wins: "2.8k LOC lexer is disproportionate".to_string(),
            },
            refined_reduction: None,
        };
        assert!(promote_stage_b_candidate("A-001".to_string(), weak_cand, uphold).is_err());

        let strong_cand = sample_candidate(80, 90, true);
        let uphold2 = StageBResponse {
            decision: StageBDecision::Uphold,
            drop_reason: String::new(),
            steelman_defense_considered: ApproachSteelmanDefense {
                strongest_defense: "Users like live previews".to_string(),
                why_alternative_still_wins: "2.8k LOC lexer is disproportionate".to_string(),
            },
            refined_reduction: None,
        };
        let promoted =
            promote_stage_b_candidate("A-001".to_string(), strong_cand, uphold2).unwrap();
        assert!(!promoted.blocking);
        assert_eq!(promoted.id, "A-001");

        // Unknown decisions are errors, not an UPHOLD or a DROP.
        let bad_json = r#"{"decision":"uphold","drop_reason":"","steelman_defense_considered":{"strongest_defense":"a","why_alternative_still_wins":"b"},"refined_reduction":null}"#;
        assert!(serde_json::from_str::<StageBResponse>(bad_json).is_err());
    }

    #[test]
    fn test_packet_respects_18kb_cap() {
        use crate::kagami::{ChangedSymbolBoundary, CrossBoundaryEdge};

        let boundary_syms: Vec<ChangedSymbolBoundary> = (0..25)
            .map(|i| ChangedSymbolBoundary {
                file: format!("src/module_{i}/handler.rs"),
                symbol: format!("Handler::handle_{i}"),
                kind: "method".to_string(),
                lang: "rust".to_string(),
                lines: [10 + i, 40 + i],
                direct_callers: 5 + i,
                direct_callees: 3,
                caller_examples: Vec::new(),
                external_caller_files: (0..6).map(|j| format!("src/caller_{i}_{j}.rs")).collect(),
                external_callee_files: vec![format!("src/db_{i}.rs")],
                bridges: vec![CrossBoundaryEdge {
                    direction: "caller".to_string(),
                    symbol: format!("fetchEndpoint{i}"),
                    file: format!("web/src/client_{i}.ts"),
                    lang: "ts".to_string(),
                    edge_kind: "wire_rpc".to_string(),
                    via_bridge: Some(format!("WireContract:/api/v1/item/{i}")),
                    cross_lang: true,
                }],
            })
            .collect();
        let dead_items: Vec<DeadScaffoldingItem> = (0..20)
            .map(|i| DeadScaffoldingItem {
                file: format!("src/dead_{i}.rs"),
                symbol: format!("unused_helper_{i}"),
                kind: SymbolKind::Function,
                reason: "unreferenced".to_string(),
                lines: [1 + i, 12 + i],
                confidence: Confidence::Resolved,
            })
            .collect();
        let similar_items: Vec<SimilarImplementationItem> = (0..15)
            .map(|i| SimilarImplementationItem {
                file_a: format!("src/dup_a_{i}.rs"),
                symbol_a: format!("compute_a_{i}"),
                lines_a: [10, 40],
                file_b: format!("src/dup_b_{i}.rs"),
                symbol_b: format!("compute_b_{i}"),
                lines_b: [20, 50],
                score: 0.94,
            })
            .collect();

        let mut packet = ApproachContextPacket {
            pr_intent: ApproachPrIntent {
                pr_context: "x".repeat(4000),
                commit_subjects: vec!["feat: big change".to_string(); 30],
            },
            file_concentration: Vec::new(),
            kagami_boundary_map: KagamiBoundaryMap {
                changed_symbol_boundaries: Some(ChangedBoundarySummary {
                    total_changed_symbols: 25,
                    symbols_with_external_callers: 25,
                    symbols_with_bridges: 25,
                    symbols: boundary_syms,
                    truncated: false,
                }),
                dead_scaffolding: Some(DeadScaffoldingSummary {
                    total_dead: 20,
                    unreferenced: 20,
                    unreachable_clusters: 0,
                    items: dead_items,
                    truncated: false,
                }),
                similar_implementations: Some(SimilarImplementationsSummary {
                    total_pairs: 15,
                    items: similar_items,
                    truncated: false,
                }),
            },
            new_surface_inventory: NewSurfaceInventory {
                public_types: vec![
                    "a/very/long/path/to/some/module/file.rs: pub struct Foo"
                        .repeat(3);
                    40
                ],
                unsafe_and_syscalls: vec![
                        "b/very/long/path/to/some/module/file.rs: unsafe { libc::openat() }"
                            .repeat(3);
                        30
                    ],
                routes: Vec::new(),
                manifest_deltas: Vec::new(),
            },
            repo_primitives: RepoPrimitives {
                manifests: vec!["m".repeat(5000); 3],
            },
        };
        let serialized = serialize_bounded_packet(&mut packet, MAX_CONTEXT_PACKET_BYTES).unwrap();
        assert!(serialized.len() <= MAX_CONTEXT_PACKET_BYTES);

        // Proportional trimming must preserve all three Kagami sections (not null them out prematurely)
        let b = packet
            .kagami_boundary_map
            .changed_symbol_boundaries
            .as_ref()
            .expect("changed_symbol_boundaries must survive proportional trimming");
        assert!(!b.symbols.is_empty());
        assert_eq!(b.total_changed_symbols, 25);
        assert!(b.truncated);

        let d = packet
            .kagami_boundary_map
            .dead_scaffolding
            .as_ref()
            .expect("dead_scaffolding must survive proportional trimming");
        assert!(!d.items.is_empty());
        assert_eq!(d.total_dead, 20);
        assert!(d.truncated);

        let s = packet
            .kagami_boundary_map
            .similar_implementations
            .as_ref()
            .expect("similar_implementations must survive proportional trimming");
        assert!(!s.items.is_empty());
        assert_eq!(s.total_pairs, 15);
        assert!(s.truncated);
    }

    #[test]
    fn test_resolve_approach_budget_scales_with_cli_and_honors_config_overrides() {
        let default_b = resolve_approach_budget(&BudgetsConfig::default(), 24, 14, 420);
        assert_eq!(default_b.stage_a_max_steps, 12);
        assert_eq!(default_b.stage_b_max_steps, 14);
        assert_eq!(default_b.stage_timeout_secs, 140);
        assert_eq!(default_b.total_cap_secs, 280);

        // Large CLI budgets scale up approach caps instead of staying stuck at 6/8 steps and 60/120s
        let scaled = resolve_approach_budget(&BudgetsConfig::default(), 64, 24, 1500);
        assert_eq!(scaled.stage_a_max_steps, 24);
        assert_eq!(scaled.stage_b_max_steps, 24);
        assert_eq!(scaled.stage_timeout_secs, 500);
        assert_eq!(scaled.total_cap_secs, 1000);

        // Explicit config overrides take precedence
        let cfg = BudgetsConfig {
            approach_stage_a_steps: Some(9),
            approach_stage_b_steps: Some(11),
            approach_stage_timeout_secs: Some(95),
            approach_total_timeout_secs: Some(190),
            ..Default::default()
        };
        let overridden = resolve_approach_budget(&cfg, 64, 24, 1500);
        assert_eq!(overridden.stage_a_max_steps, 9);
        assert_eq!(overridden.stage_b_max_steps, 11);
        assert_eq!(overridden.stage_timeout_secs, 95);
        assert_eq!(overridden.total_cap_secs, 190);
    }
}
