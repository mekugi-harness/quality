use crate::git;
use crate::types::{
    DecisionEntry, DecisionLog, DiffMetrics, LastReview, ReviewReport, RoundChange, TargetInfo,
    Verdict,
};
use anyhow::{Context, Result, ensure};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub fn load(path: &Path, repo: &Path, target: &TargetInfo) -> Result<DecisionLog> {
    // Diff hunks and lookup tools can both read pinned trees, even for
    // snapshots of untracked files. Redacting the log prompt is not enough.
    let root = git::toplevel(repo)?;
    let absolute = if path.try_exists()? {
        path.canonicalize()?
    } else {
        std::path::absolute(path)?
    };
    if let Ok(relative) = absolute.strip_prefix(&root) {
        let name = relative
            .to_str()
            .context("expected UTF-8 review input path")?;
        for sha in [&target.base_sha, &target.head_sha] {
            ensure!(
                git::tree_entry(repo, sha, name)?.is_empty(),
                "--decision-log is in the review; keep logs outside the repository"
            );
        }
    }
    if !path.exists() {
        return Ok(DecisionLog::default());
    }
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("read decision log {}", path.display()))?;
    let log: DecisionLog = serde_json::from_str(&raw)
        .with_context(|| format!("parse decision log {}", path.display()))?;
    Ok(log)
}

fn save(path: &Path, log: &DecisionLog) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let data = serde_json::to_string_pretty(log)?;
    std::fs::write(path, data).with_context(|| format!("write decision log {}", path.display()))?;
    Ok(())
}

/// A report on the same file in each of the last three completed rounds
/// stops the next review. Multiple reports in one round count only once.
pub fn check_circuit_breaker(log: &DecisionLog) -> Vec<String> {
    if log.rounds < 3 {
        return Vec::new();
    }
    let mut reports: BTreeMap<&str, HashSet<usize>> = BTreeMap::new();
    for entry in &log.entries {
        if entry.outcome == "reported" && (log.rounds - 2..=log.rounds).contains(&entry.round) {
            reports.entry(&entry.file).or_default().insert(entry.round);
        }
    }
    reports
        .into_iter()
        .filter(|(_, rounds)| rounds.len() == 3)
        .map(|(file, _)| file.to_owned())
        .collect()
}

pub fn compare_rounds(
    snapshots: &mut git::Snapshots<'_>,
    target: &TargetInfo,
    log: &DecisionLog,
    metrics: &DiffMetrics,
) -> Result<Option<RoundChange>> {
    if log.rounds == 0 {
        return Ok(None);
    }
    let prior = log.last_review.as_ref();
    let baseline = prior
        .map(|r| r.prod_lines_added)
        .or_else(|| {
            log.entries
                .iter()
                .find(|e| e.round == log.rounds)
                .map(|e| e.prod_loc_added)
        })
        .or(log.baseline_prod_loc_added);
    let Some(baseline) = baseline else {
        return Ok(None);
    };
    let comparable = prior.filter(|r| r.base_sha == target.base_sha);
    let net = comparable.map(|r| {
        metrics
            .prod_net_loc_delta
            .saturating_sub(r.prod_net_loc_delta)
    });
    let mut rewritten_files = Vec::new();
    let mut repeated_rewrites = Vec::new();
    let mut replacement_lines = None;
    // A saved net still works if an ephemeral head was garbage-collected.
    if let Some(r) = comparable
        && git::rev_parse(snapshots.repo, &r.head_sha)?.as_ref() == Some(&r.head_sha)
    {
        let previous: HashSet<_> = r.rewritten_files.iter().collect();
        let mut replaced = 0;
        for f in snapshots.changed_files(&r.head_sha, &target.head_sha)? {
            let overlap = f.added.min(f.deleted);
            if f.is_test || overlap == 0 {
                continue;
            }
            replaced += overlap;
            if previous.contains(f.old_path.as_ref().unwrap_or(&f.path)) {
                repeated_rewrites.push(f.path.clone());
            }
            rewritten_files.push(f.path);
        }
        replacement_lines = Some(replaced);
    }
    let prior_blockers = log.last_blocking_count.unwrap_or_else(|| {
        // Early logs recorded the verdict but not necessarily every blocker.
        let reports = log
            .entries
            .iter()
            .filter(|entry| {
                entry.round == log.rounds && matches!(entry.outcome.as_str(), "reported" | "fixed")
            })
            .count();
        match log.last_verdict.as_deref() {
            Some(v) if v.eq_ignore_ascii_case("blocking") => reports.max(1),
            Some(v) if v.eq_ignore_ascii_case("clean") => 0,
            _ => reports,
        }
    });
    // Unpinned v1 logs have no net count. Retain their conservative
    // additions warning for one transition, never label it net growth.
    let growth = net.map_or_else(
        || metrics.prod_lines_added.saturating_sub(baseline),
        |delta| delta.max(0) as usize,
    );
    let redesign_required =
        baseline >= 20 && prior_blockers > 0 && growth as f64 / baseline as f64 > 0.15;
    Ok(Some(RoundChange {
        prior_prod_lines_added: baseline,
        prod_net_loc_delta: net,
        replacement_lines,
        rewritten_files,
        repeated_rewrites,
        prior_blockers,
        redesign_required,
    }))
}

impl RoundChange {
    pub fn summary(&self) -> String {
        let baseline = self.prior_prod_lines_added;
        let net = match self.prod_net_loc_delta {
            Some(delta) if baseline > 0 => format!(
                "net {delta:+} ({:.1}% of prior +{baseline})",
                100.0 * delta as f64 / baseline as f64
            ),
            Some(delta) => format!("net {delta:+}"),
            None => format!("net unavailable; comparing additions only against +{baseline}"),
        };
        let replacement = self.replacement_lines.map_or_else(
            || "replacement count unavailable".to_owned(),
            |lines| {
                format!(
                    "{lines} lines replaced, {} files rewritten again",
                    self.repeated_rewrites.len()
                )
            },
        );
        format!(
            "Production since prior round: {net}; {replacement}; {} prior blockers.",
            self.prior_blockers
        )
    }
}

/// Only completed reviews advance the baseline. An empty diff can be
/// a complete rollback and should clear the previous blocking round.
pub fn record(
    path: Option<&Path>,
    log: &mut DecisionLog,
    report: &ReviewReport,
    approach_entries: Vec<DecisionEntry>,
) -> Result<()> {
    let Some(path) = path else { return Ok(()) };
    let verdict = match report.verdict {
        Verdict::Clean => "clean",
        Verdict::Blocking => "blocking",
        Verdict::RedesignRequired => "redesign_required",
        Verdict::CircuitBreaker | Verdict::Incomplete => return Ok(()),
    };
    let target = &report.target;
    let metrics = &report.diff_metrics;
    let now = OffsetDateTime::now_utc().format(&Rfc3339)?;
    log.baseline_prod_loc_added
        .get_or_insert(metrics.prod_lines_added);
    log.rounds += 1;
    log.entries
        .extend(report.blocking_findings.iter().map(|f| DecisionEntry {
            round: log.rounds,
            finding_id: Some(f.id.clone()),
            file: f.file.clone(),
            summary: f.summary.clone(),
            outcome: "reported".to_string(),
            local_metadata: Default::default(),
            prod_loc_added: metrics.prod_lines_added,
            recorded_at: now.clone(),
        }));
    log.entries.extend(approach_entries);
    log.last_verdict = Some(verdict.to_owned());
    log.last_blocking_count = Some(report.blocking_findings.len());
    log.last_review = Some(LastReview {
        base_sha: target.base_sha.clone(),
        head_sha: target.head_sha.clone(),
        prod_lines_added: metrics.prod_lines_added,
        prod_net_loc_delta: metrics.prod_net_loc_delta,
        rewritten_files: metrics
            .round_change
            .as_ref()
            .map(|change| change.rewritten_files.clone())
            .unwrap_or_default(),
    });
    save(path, log)
}
