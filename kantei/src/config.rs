use crate::auth::ServiceTier;
use crate::backend::Backend;
use crate::git;
use crate::types::ApproachMode;
use anyhow::{Context, Result, bail};
use kagami::model::Confidence;
use serde::Deserialize;
use std::path::Path;

pub const DEFAULT_KAGAMI_MIN_SIMILARITY: f64 = 0.85;
pub const DEFAULT_MAX_CRITIC_STEPS: usize = 24;
pub const DEFAULT_MAX_XBOUND_STEPS: usize = 36;
pub const DEFAULT_MAX_FALSIFIER_STEPS: usize = 14;
pub const DEFAULT_TRUNCATED_WARN_THRESHOLD: usize = 3;
pub const DEFAULT_TIMEOUT_SECS: u64 = 420;
pub const DEFAULT_CRITIC_BUDGET_FRACTION: f64 = 0.65;
pub const DEFAULT_APPROACH_STAGE_A_STEPS: usize = 10;
pub const DEFAULT_APPROACH_STAGE_B_STEPS: usize = 12;
pub const DEFAULT_APPROACH_STAGE_TIMEOUT_SECS: u64 = 120;
pub const DEFAULT_APPROACH_TOTAL_TIMEOUT_SECS: u64 = 240;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct BudgetsConfig {
    pub max_critic_steps: Option<usize>,
    pub max_xbound_steps: Option<usize>,
    pub max_falsifier_steps: Option<usize>,
    pub timeout_secs: Option<u64>,
    pub critic_budget_fraction: Option<f64>,
    pub approach_stage_a_steps: Option<usize>,
    pub approach_stage_b_steps: Option<usize>,
    pub approach_stage_timeout_secs: Option<u64>,
    pub approach_total_timeout_secs: Option<u64>,
}

impl BudgetsConfig {
    pub fn critic_steps(&self, cli: Option<usize>) -> usize {
        cli.or(self.max_critic_steps)
            .unwrap_or(DEFAULT_MAX_CRITIC_STEPS)
            .max(1)
    }

    pub fn falsifier_steps(&self, cli: Option<usize>) -> usize {
        cli.or(self.max_falsifier_steps)
            .unwrap_or(DEFAULT_MAX_FALSIFIER_STEPS)
            .max(1)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct KagamiConfig {
    pub min_confidence: Confidence,
    pub cross_lang_similar: bool,
    pub min_similarity: f64,
    pub timeout_secs: Option<u64>,
    pub exclude_globs: Vec<String>,
}

impl Default for KagamiConfig {
    fn default() -> Self {
        Self {
            min_confidence: Confidence::Resolved,
            cross_lang_similar: false,
            min_similarity: DEFAULT_KAGAMI_MIN_SIMILARITY,
            timeout_secs: None,
            exclude_globs: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffConfig {
    pub exclude_globs: Vec<String>,
    pub max_shard_bytes: Option<usize>,
    pub max_truncated_prod_files: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct InferenceConfig {
    pub backend: Option<Backend>,
    #[serde(default)]
    pub fallback_backend: Option<Backend>,
    #[serde(default)]
    pub profile: Option<String>,
    pub model: Option<String>,
    pub falsifier_model: Option<String>,
    pub thinking_effort: Option<String>,
    pub service_tier: Option<ServiceTier>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct InstructionsConfig {
    pub enabled: bool,
    pub files: Vec<String>,
    pub max_bytes: usize,
}

impl Default for InstructionsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            files: vec!["AGENTS.md".into(), "CLAUDE.md".into()],
            max_bytes: 16 * 1024,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
struct ApproachConfig {
    #[serde(default)]
    mode: ApproachMode,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct KanteiConfig {
    pub approach_mode: ApproachMode,
    pub inference: InferenceConfig,
    pub instructions: InstructionsConfig,
    pub diff: DiffConfig,
    pub kagami: KagamiConfig,
    pub budgets: BudgetsConfig,
}

#[derive(Debug, Clone, Deserialize)]
struct RawKanteiToml {
    #[serde(default)]
    approach: ApproachConfig,
    #[serde(default)]
    inference: InferenceConfig,
    #[serde(default)]
    instructions: InstructionsConfig,
    #[serde(default)]
    diff: Option<RawDiffConfig>,
    #[serde(default)]
    kagami: Option<RawKagamiConfig>,
    #[serde(default)]
    budgets: Option<RawBudgetsConfig>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RawBudgetsConfig {
    #[serde(default)]
    max_critic_steps: Option<usize>,
    #[serde(default)]
    max_xbound_steps: Option<usize>,
    #[serde(default)]
    max_falsifier_steps: Option<usize>,
    #[serde(default)]
    timeout_secs: Option<u64>,
    #[serde(default)]
    critic_budget_fraction: Option<f64>,
    #[serde(default)]
    approach_stage_a_steps: Option<usize>,
    #[serde(default)]
    approach_stage_b_steps: Option<usize>,
    #[serde(default)]
    approach_stage_timeout_secs: Option<u64>,
    #[serde(default)]
    approach_total_timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RawKagamiConfig {
    #[serde(default)]
    min_confidence: Option<String>,
    #[serde(default)]
    cross_lang_similar: bool,
    #[serde(default)]
    min_similarity: Option<f64>,
    #[serde(default)]
    timeout_secs: Option<u64>,
    #[serde(default)]
    exclude_globs: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RawDiffConfig {
    #[serde(default)]
    exclude_globs: Vec<String>,
    #[serde(default)]
    max_shard_bytes: Option<usize>,
    #[serde(default)]
    max_truncated_prod_files: Option<usize>,
}

pub fn parse_kantei_config(raw: &str) -> Result<KanteiConfig> {
    let parsed: RawKanteiToml = toml::from_str(raw).context("parse .kantei.toml")?;
    for name in &parsed.instructions.files {
        if name.contains(['\0', '\r', '\n', '\\'])
            || name.split('/').any(|part| matches!(part, "" | "." | ".."))
            || Path::new(name).is_absolute()
        {
            bail!("[instructions].files must be relative paths without '.' or '..' components");
        }
    }

    let diff = match parsed.diff {
        Some(raw_diff) => {
            if raw_diff.max_shard_bytes == Some(0) {
                bail!("[diff].max_shard_bytes in .kantei.toml must be > 0");
            }
            DiffConfig {
                exclude_globs: raw_diff
                    .exclude_globs
                    .into_iter()
                    .map(|g| g.trim().to_string())
                    .filter(|g| !g.is_empty())
                    .collect(),
                max_shard_bytes: raw_diff.max_shard_bytes,
                max_truncated_prod_files: raw_diff.max_truncated_prod_files,
            }
        }
        None => DiffConfig::default(),
    };

    let kagami = match parsed.kagami {
        Some(raw_kagami) => {
            let min_confidence = match raw_kagami.min_confidence {
                Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
                    "heuristic" => Confidence::Heuristic,
                    "resolved" => Confidence::Resolved,
                    "exact" => Confidence::Exact,
                    other => bail!(
                        "[kagami].min_confidence in .kantei.toml must be 'heuristic', 'resolved', or 'exact' (got '{other}')"
                    ),
                },
                None => Confidence::Resolved,
            };
            let min_similarity = match raw_kagami.min_similarity {
                Some(v) if v.is_finite() && (0.0..=1.0).contains(&v) => v,
                Some(v) => bail!(
                    "[kagami].min_similarity in .kantei.toml must be between 0.0 and 1.0 (got {v})"
                ),
                None => DEFAULT_KAGAMI_MIN_SIMILARITY,
            };
            if raw_kagami.timeout_secs == Some(0) {
                bail!("[kagami].timeout_secs in .kantei.toml must be > 0");
            }
            let exclude_globs = raw_kagami
                .exclude_globs
                .into_iter()
                .map(|g| g.trim().to_string())
                .filter(|g| !g.is_empty())
                .collect();
            KagamiConfig {
                min_confidence,
                cross_lang_similar: raw_kagami.cross_lang_similar,
                min_similarity,
                timeout_secs: raw_kagami.timeout_secs,
                exclude_globs,
            }
        }
        None => KagamiConfig::default(),
    };

    Ok(KanteiConfig {
        approach_mode: parsed.approach.mode,
        inference: parsed.inference,
        instructions: parsed.instructions,
        diff,
        kagami,
        budgets: parse_budgets_config(parsed.budgets)?,
    })
}

fn parse_budgets_config(raw: Option<RawBudgetsConfig>) -> Result<BudgetsConfig> {
    let Some(b) = raw else {
        return Ok(BudgetsConfig::default());
    };
    if b.max_critic_steps == Some(0) {
        bail!("[budgets].max_critic_steps in .kantei.toml must be > 0");
    }
    if b.max_xbound_steps == Some(0) {
        bail!("[budgets].max_xbound_steps in .kantei.toml must be > 0");
    }
    if b.max_falsifier_steps == Some(0) {
        bail!("[budgets].max_falsifier_steps in .kantei.toml must be > 0");
    }
    if let Some(t) = b.timeout_secs
        && t < 30
    {
        bail!("[budgets].timeout_secs in .kantei.toml must be >= 30 (got {t})");
    }
    if let Some(frac) = b.critic_budget_fraction
        && (!frac.is_finite() || !(0.2..=0.9).contains(&frac))
    {
        bail!(
            "[budgets].critic_budget_fraction in .kantei.toml must be between 0.2 and 0.9 (got {frac})"
        );
    }
    if b.approach_stage_a_steps == Some(0) {
        bail!("[budgets].approach_stage_a_steps in .kantei.toml must be > 0");
    }
    if b.approach_stage_b_steps == Some(0) {
        bail!("[budgets].approach_stage_b_steps in .kantei.toml must be > 0");
    }
    if b.approach_stage_timeout_secs == Some(0) {
        bail!("[budgets].approach_stage_timeout_secs in .kantei.toml must be > 0");
    }
    if b.approach_total_timeout_secs == Some(0) {
        bail!("[budgets].approach_total_timeout_secs in .kantei.toml must be > 0");
    }
    Ok(BudgetsConfig {
        max_critic_steps: b.max_critic_steps,
        max_xbound_steps: b.max_xbound_steps,
        max_falsifier_steps: b.max_falsifier_steps,
        timeout_secs: b.timeout_secs,
        critic_budget_fraction: b.critic_budget_fraction,
        approach_stage_a_steps: b.approach_stage_a_steps,
        approach_stage_b_steps: b.approach_stage_b_steps,
        approach_stage_timeout_secs: b.approach_stage_timeout_secs,
        approach_total_timeout_secs: b.approach_total_timeout_secs,
    })
}

pub fn load_kantei_config(repo: &Path, head_sha: &str) -> Result<KanteiConfig> {
    let raw = if !git::tree_entry(repo, head_sha, ".kantei.toml")?.is_empty() {
        git::git_bytes(
            repo,
            &["cat-file", "blob", &format!("{head_sha}:.kantei.toml")],
        )
        .context("read committed .kantei.toml")?
    } else if git::rev_parse(repo, "HEAD")?.as_deref() == Some(head_sha) {
        let path = repo.join(".kantei.toml");
        match std::fs::read(&path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(KanteiConfig::default());
            }
            Err(err) => return Err(err).with_context(|| format!("read {}", path.display())),
        }
    } else {
        return Ok(KanteiConfig::default());
    };
    std::str::from_utf8(&raw)
        .context(".kantei.toml must be UTF-8")
        .and_then(parse_kantei_config)
        .map_err(|err| {
            crate::pipeline::PreflightError(format!("kantei config error: {err:#}")).into()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_unified_kantei_config() {
        let raw = r#"
[inference]
backend = "claude"
fallback_backend = "openai"
model = "opus"
falsifier_model = "sonnet"
thinking_effort = "high"
service_tier = "default"

[diff]
exclude_globs = ["docs/generated/**", "*.snap.json"]
max_shard_bytes = 65536
max_truncated_prod_files = 4

[kagami]
min_confidence = "exact"
cross_lang_similar = true
min_similarity = 0.9
timeout_secs = 60
exclude_globs = ["vendor/**", "*.generated.rs"]
"#;
        let cfg = parse_kantei_config(raw).unwrap();
        assert_eq!(
            cfg.inference,
            InferenceConfig {
                backend: Some(Backend::Claude),
                fallback_backend: Some(Backend::Openai),
                profile: None,
                model: Some("opus".to_string()),
                falsifier_model: Some("sonnet".to_string()),
                thinking_effort: Some("high".to_string()),
                service_tier: Some(ServiceTier::Default),
            }
        );
        assert_eq!(
            cfg.diff.exclude_globs,
            vec!["docs/generated/**", "*.snap.json"]
        );
        assert_eq!(cfg.diff.max_shard_bytes, Some(65536));
        assert_eq!(cfg.diff.max_truncated_prod_files, Some(4));
        assert_eq!(cfg.kagami.min_confidence, Confidence::Exact);
        assert!(cfg.kagami.cross_lang_similar);
        assert_eq!(cfg.kagami.min_similarity, 0.9);
        assert_eq!(cfg.kagami.timeout_secs, Some(60));
        assert_eq!(
            cfg.kagami.exclude_globs,
            vec!["vendor/**", "*.generated.rs"]
        );

        let default_cfg = parse_kantei_config("").unwrap();
        assert_eq!(default_cfg.kagami.min_confidence, Confidence::Resolved);
        assert!(!default_cfg.kagami.cross_lang_similar);
        assert_eq!(
            default_cfg.kagami.min_similarity,
            DEFAULT_KAGAMI_MIN_SIMILARITY
        );
        assert_eq!(default_cfg.kagami.timeout_secs, None);
        assert!(default_cfg.kagami.exclude_globs.is_empty());
    }

    #[test]
    fn test_invalid_configs_rejected() {
        assert!(parse_kantei_config("[diff]\nmax_shard_bytes = 0\n").is_err());
        assert!(parse_kantei_config("[budgets]\nmax_xbound_steps = 0\n").is_err());
        let zero_trunc = parse_kantei_config("[diff]\nmax_truncated_prod_files = 0\n").unwrap();
        assert_eq!(zero_trunc.diff.max_truncated_prod_files, Some(0));
        let custom_xbound = parse_kantei_config("[budgets]\nmax_xbound_steps = 48\n").unwrap();
        assert_eq!(custom_xbound.budgets.max_xbound_steps, Some(48));
        assert!(parse_kantei_config("[kagami]\nmin_confidence = \"bogus\"\n").is_err());
        assert!(parse_kantei_config("[kagami]\nmin_similarity = -0.1\n").is_err());
        assert!(parse_kantei_config("[kagami]\nmin_similarity = 1.1\n").is_err());
        assert!(parse_kantei_config("[kagami]\ntimeout_secs = 0\n").is_err());
        assert!(parse_kantei_config("[budgets]\nmax_critic_steps = 0\n").is_err());
        assert!(parse_kantei_config("[budgets]\nmax_falsifier_steps = 0\n").is_err());
        assert!(parse_kantei_config("[budgets]\ntimeout_secs = 10\n").is_err());
        assert!(parse_kantei_config("[budgets]\ncritic_budget_fraction = 0.95\n").is_err());
        assert!(parse_kantei_config("[budgets]\ncritic_budget_fraction = 0.1\n").is_err());
        assert!(parse_kantei_config("[budgets]\napproach_stage_a_steps = 0\n").is_err());
    }

    #[test]
    fn test_parse_budgets_config() {
        let raw = r#"
[budgets]
max_critic_steps = 36
max_falsifier_steps = 18
timeout_secs = 600
critic_budget_fraction = 0.7
approach_stage_a_steps = 12
approach_stage_b_steps = 16
approach_stage_timeout_secs = 150
approach_total_timeout_secs = 300
"#;
        let cfg = parse_kantei_config(raw).unwrap();
        assert_eq!(cfg.budgets.max_critic_steps, Some(36));
        assert_eq!(cfg.budgets.max_falsifier_steps, Some(18));
        assert_eq!(cfg.budgets.timeout_secs, Some(600));
        assert_eq!(cfg.budgets.critic_budget_fraction, Some(0.7));
        assert_eq!(cfg.budgets.approach_stage_a_steps, Some(12));
        assert_eq!(cfg.budgets.approach_stage_b_steps, Some(16));
        assert_eq!(cfg.budgets.approach_stage_timeout_secs, Some(150));
        assert_eq!(cfg.budgets.approach_total_timeout_secs, Some(300));
    }
}
