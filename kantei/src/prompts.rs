use serde_json::{Value, json};

// Static reviewer instructions are compiled into the executable, never
// resolved relative to the checkout under review.
pub const INTENT_INSTRUCTIONS: &str = include_str!("../prompts/intent.md");
pub const SHARED_SYSTEM_INSTRUCTIONS: &str = include_str!("../prompts/shared.md");
pub const BLOCKING_CRITIC_INSTRUCTIONS: &str = include_str!("../prompts/blocking.md");
pub const CROSS_BOUNDARY_CRITIC_INSTRUCTIONS: &str = include_str!("../prompts/cross-boundary.md");
pub const ADVISORY_CRITIC_INSTRUCTIONS: &str = include_str!("../prompts/advisory.md");
pub const FALSIFIER_INSTRUCTIONS: &str = include_str!("../prompts/falsifier.md");
pub const APPROACH_CHALLENGER: &str = include_str!("../prompts/approach-challenger.md");
pub const APPROACH_STEELMAN: &str = include_str!("../prompts/approach-steelman.md");
pub const GROWTH_REVIEW: &str = include_str!("../prompts/growth.md");
pub const EXEC_DESCRIPTION: &str = include_str!("../prompts/exec.md");
pub const FINAL_PROMPT: &str = include_str!("../prompts/final.md");

/// Stable snapshot evidence comes first; stage-specific evidence and the
/// trusted reviewer role are separate messages. The schema is provider data.
#[derive(serde::Serialize)]
pub struct StagePrompt {
    pub user_input: String,
    pub stage_input: String,
    pub role_instructions: String,
    pub response_schema: Value,
}

pub const INTENT_KINDS: &[&str] = &[
    "invented_guardrail",
    "scope_drift",
    "contradiction",
    "omission",
];

pub fn intent_schema() -> Value {
    let citations = json!({
        "type": "array",
        "items": {
            "type": "object", "additionalProperties": false,
            "required": ["source", "quote"],
            "properties": {
                "source": {"type": "integer", "minimum": 1},
                "quote": {"type": "string"}
            }
        }
    });
    json!({
        "type": "object", "additionalProperties": false,
        "required": ["findings"],
        "properties": {
            "findings": {
                "type": "array",
                "items": {
                    "type": "object", "additionalProperties": false,
                    "required": ["kind", "messages", "documents", "impact", "correction"],
                    "properties": {
                        "kind": {"type": "string", "enum": INTENT_KINDS},
                        "messages": citations,
                        "documents": citations,
                        "impact": {"type": "string"},
                        "correction": {"type": "string"}
                    }
                }
            }
        }
    })
}

pub const CHANNELS: &[&str] = &[
    "cross_file_contract",
    "concurrency_lifecycle",
    "security",
    "local_control_flow",
    "ci_build_or_config",
];
pub const CATEGORIES: &[&str] = &[
    "correctness",
    "concurrency",
    "data_loss",
    "security",
    "contract_regression",
    "performance_cliff",
];
pub const SEVERITIES: &[&str] = &["P0", "P1"];

fn critic_lines() -> Value {
    json!({
        "description": "Inclusive [start, end] copied from the cited file. Repeat start for one line. No columns or other digits.",
        "type": "array", "minItems": 2, "maxItems": 2,
        "items": { "type": "integer", "minimum": 1 }
    })
}

pub fn blocking_critic_schema() -> Value {
    json!({
        "type": "object", "additionalProperties": false,
        "required": ["candidates"],
        "properties": {
            "candidates": {
                "type": "array",
                "items": {
                    "type": "object", "additionalProperties": false,
                    "required": ["channel", "category", "severity", "file", "lines", "summary", "initial_evidence"],
                    "properties": {
                        "channel": { "type": "string", "enum": CHANNELS },
                        "category": {
                            "type": "string",
                            "enum": CATEGORIES
                        },
                        "severity": { "type": "string", "enum": SEVERITIES },
                        "file": { "type": "string" },
                        "lines": critic_lines(),
                        "summary": { "type": "string" },
                        "initial_evidence": { "type": "string" }
                    }
                }
            }
        }
    })
}

pub const BLOAT_KINDS: &[&str] = &[
    "redundant_validation",
    "dead_branch",
    "speculative_abstraction",
    "defensive_wrapper",
    "duplicate_helper",
    "project_rule",
];

pub fn advisory_critic_schema() -> Value {
    json!({
        "type": "object", "additionalProperties": false,
        "required": ["doc_and_wording_findings", "perf_findings", "test_quality_findings", "bloat_candidates"],
        "properties": {
            "doc_and_wording_findings": {
                "type": "array",
                "items": {
                    "type": "object", "additionalProperties": false,
                    "required": ["file", "lines", "summary"],
                    "properties": {
                        "file": { "type": "string" },
                        "lines": critic_lines(),
                        "summary": { "type": "string" }
                    }
                }
            },
            "perf_findings": {
                "type": "array",
                "items": {
                    "type": "object", "additionalProperties": false,
                    "required": ["file", "lines", "kind", "hot_path", "summary", "suggested_fix"],
                    "properties": {
                        "file": { "type": "string" },
                        "lines": critic_lines(),
                        "kind": { "type": "string", "enum": ["redundant_allocation", "full_pass_rescan", "repeated_work_in_loop", "unnecessary_clone", "blocking_on_hot_path"] },
                        "hot_path": { "type": "string" },
                        "summary": { "type": "string" },
                        "suggested_fix": { "type": "string" }
                    }
                }
            },
            "test_quality_findings": {
                "type": "array",
                "items": {
                    "type": "object", "additionalProperties": false,
                    "required": ["file", "lines", "kind", "test_name", "summary", "suggested_fix"],
                    "properties": {
                        "file": { "type": "string" },
                        "lines": critic_lines(),
                        "kind": { "type": "string", "enum": ["tautological_test", "change_detector_test", "redundant_test_case", "slow_or_sleep_test"] },
                        "test_name": { "type": "string" },
                        "summary": { "type": "string" },
                        "suggested_fix": { "type": "string" }
                    }
                }
            },
            "bloat_candidates": {
                "type": "array",
                "items": {
                    "type": "object", "additionalProperties": false,
                    "required": ["file", "lines", "kind", "rationale", "estimated_loc_saved"],
                    "properties": {
                        "file": { "type": "string" },
                        "lines": critic_lines(),
                        "kind": { "type": "string", "enum": BLOAT_KINDS },
                        "rationale": { "type": "string" },
                        "estimated_loc_saved": { "type": "integer", "minimum": 0 }
                    }
                }
            }
        }
    })
}

pub fn recheck_instructions() -> String {
    format!(
        "{FALSIFIER_INSTRUCTIONS}\n\n{}",
        include_str!("../prompts/recheck.md")
    )
}

pub fn falsifier_schema() -> Value {
    json!({
        "type": "object", "additionalProperties": false,
        "required": ["decision", "rejection_reason", "notes", "proof_type", "evidence"],
        "properties": {
            "decision": { "type": "string", "enum": ["survived", "rejected"] },
            "rejection_reason": { "type": "string", "enum": ["", "unreachable", "already_enforced_at_boundary", "intentional_pr_scope", "contradicts_prior_round", "unverified_trace", "banned_category", "complexity_not_justified"] },
            "notes": { "type": "string" },
            "proof_type": { "type": "string", "enum": ["", "reachability_trace"] },
            "evidence": {
                "type": "array",
                "items": {
                    "type": "object", "additionalProperties": false,
                    "required": ["file", "lines", "symbol", "step"],
                    "properties": {
                        "file": { "type": "string", "minLength": 1 },
                        "lines": {
                            "type": "array", "minItems": 2, "maxItems": 2,
                            "items": { "type": "integer", "minimum": 1 }
                        },
                        "symbol": { "type": "string" },
                        "step": { "type": "string", "minLength": 1 }
                    }
                }
            }
        }
    })
}
