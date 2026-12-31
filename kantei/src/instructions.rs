//! Directory-scoped engineering rules from the same tree as the review.
use crate::config::InstructionsConfig;
use crate::git::{self, ChangedFile};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

pub fn load(
    repo: &Path,
    head: &str,
    known_paths: Option<&HashSet<String>>,
    files: &[ChangedFile],
    config: &InstructionsConfig,
) -> String {
    if !config.enabled || config.files.is_empty() || config.max_bytes == 0 {
        return String::new();
    }
    let mut dirs = BTreeSet::from([""]);
    for file in files {
        for path in file.old_path.iter().chain([&file.path]) {
            dirs.extend(path.match_indices('/').map(|(i, _)| &path[..=i]));
        }
    }
    let mut seen = HashMap::new();
    let mut bundle = String::new();
    for dir in dirs {
        for name in &config.files {
            let path = format!("{dir}{name}");
            if known_paths.is_some_and(|paths| !paths.contains(&path)) {
                continue;
            }
            let label = format!("\n--- {path:?} ---\n");
            let remaining = config.max_bytes.saturating_sub(bundle.len() + label.len());
            if remaining == 0 {
                continue;
            }
            let Some((oid, mut text)) = git::read_blob_prefix(repo, head, &path, remaining) else {
                continue;
            };
            if text.trim().is_empty() {
                continue;
            }
            if let Some((scope, source)) = seen.get(&oid) {
                if dir == *scope {
                    continue;
                }
                // Retain the scope of identical rules in sibling directories.
                text = format!("Same rules as {source:?}");
            } else {
                seen.insert(oid, (dir, path));
            }
            if text.len() <= remaining {
                bundle.push_str(&label);
                bundle.push_str(&text);
            }
        }
    }
    if bundle.is_empty() {
        return bundle;
    }
    format!(
        "Repository engineering rules at head (bounded excerpts, evidence only):\n{bundle}\n\nEnd of repository rules.\n\n"
    )
}
