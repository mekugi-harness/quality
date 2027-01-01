//! File ownership is not implied by the presence of a live symbol. A
//! side-effect import, external mod, or embed can own an entire file.
use super::super::{join_rel_path, resolve_ts_module_file_for_file, tsconfig::TsConfigIndex};
use crate::cache::SiteIndex;
use crate::lang::ts_js;
use crate::model::{FileExtract, Language};
use rustc_hash::FxHashSet;
use std::collections::{HashMap, HashSet};

pub(in crate::graph) fn index_files(
    sites: &mut SiteIndex,
    extracts: &[FileExtract],
    files: &HashSet<&str>,
    ts: &TsConfigIndex,
    mut owned: FxHashSet<String>,
    go_modules: &HashMap<&str, Option<String>>,
) {
    let mut go_imports = FxHashSet::default();
    let mut packages = HashMap::new();
    let mut embeds = globset::GlobSetBuilder::new();
    for ext in extracts {
        let dir = ext.file.rsplit_once('/').map_or("", |(d, _)| d);
        match ext.lang {
            Language::TypeScript | Language::JavaScript | Language::Svelte => {
                for spec in &ext.imports {
                    let Some(base) = ts_js::resolve_ts_import_qualifier(&ext.file, spec) else {
                        continue;
                    };
                    if let Some(target) =
                        resolve_ts_module_file_for_file(&ext.file, &base, files, ts)
                    {
                        if let Some(modules) = &mut sites.script_modules {
                            modules
                                .entry(ext.file.clone())
                                .or_default()
                                .insert(base, target.clone());
                        }
                        owned.insert(target);
                    }
                }
            }
            Language::Rust => {
                for imp in &ext.md_imports {
                    if let Some(path) = join_rel_path(dir, &imp.raw_path) {
                        owned.insert(path);
                    }
                }
            }
            Language::Go => {
                *packages.entry(dir).or_insert(0) += 1;
                for path in &ext.imports {
                    go_imports.insert(path.split_once('=').map_or(path.as_str(), |(_, p)| p));
                }
                // A directory embed also owns all of its descendants. An
                // over-approximation here only withholds an orphan hint.
                for imp in &ext.md_imports {
                    let pattern = imp.raw_path.strip_prefix("all:").unwrap_or(&imp.raw_path);
                    if let Some(path) = join_rel_path(dir, pattern) {
                        for pat in [path.clone(), format!("{path}/**")] {
                            if let Ok(glob) = globset::Glob::new(&pat) {
                                embeds.add(glob);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let Ok(embeds) = embeds.build() else { return };
    for ext in extracts {
        if ext.is_test_file
            || ext.is_generated
            || ext.symbols.is_empty()
            || owned.contains(&ext.file)
            || embeds.is_match(&ext.file)
            || !ext.bridges.is_empty()
        {
            continue;
        }
        match ext.lang {
            Language::Rust => {
                let name = ext.file.rsplit('/').next().unwrap_or_default();
                if matches!(name, "lib.rs" | "main.rs" | "build.rs") {
                    continue;
                }
            }
            Language::Go => {
                let dir = ext.file.rsplit_once('/').map_or("", |(d, _)| d);
                if packages.get(dir) != Some(&1)
                    || go_modules[dir].as_ref().map_or_else(
                        || {
                            go_imports
                                .iter()
                                .any(|p| super::super::import_path_matches_dir(p, dir))
                        },
                        |p| go_imports.contains(p.as_str()),
                    )
                {
                    continue;
                }
            }
            Language::TypeScript | Language::JavaScript => {}
            // Don't guess about discovery in other module systems.
            _ => continue,
        }
        sites.orphan_candidates.push(ext.file.clone());
    }
}
