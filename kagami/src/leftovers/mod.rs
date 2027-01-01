//! Revision selection and comparison belong to the CLI. Both the explicit
//! command and the agent adapter consume the same facts and findings.
mod allowlist;
mod changes;
mod index;
mod input;
mod mentions;
mod modules;
mod reachability;
mod references;
mod report;

use anyhow::{Context, Result};
use changes::Diff;
use index::Snapshot;
use input::Input;
pub(super) use input::eligible;
use kagami::cache::CacheStore;
use kagami::config::{ResolvedPathFilter, load_allowlist};
use kagami::graph::dead::{DeadOptions, DeadReport};
use kagami::graph::{QueryGraph, collect_repo_manifest_paths};
use kagami::walker::{detect_language, discover_files};
use modules::Modules;
use report::Findings;
pub(super) use report::{Change, Coverage, Evidence, Kind, Report};
use std::collections::BTreeSet;
use std::path::Path;

fn compare(
    old: &Snapshot,
    new: &Snapshot,
    input: &Input,
    scope: &ResolvedPathFilter,
    paths: Vec<String>,
) -> Report {
    let mut out = Findings::default();
    let mut diff = Diff::new(old, new, scope, &mut out);
    let modules = Modules::new(&mut diff, &mut out);
    references::compare(&diff, input, &modules, &mut out);
    mentions::compare(&diff, input, &modules, &mut out);
    reachability::compare(&diff, &mut out);
    let excluded = old.nonregular.union(&new.nonregular);
    if !scope.is_empty() {
        for path in excluded.clone().filter(|p| scope.matches(p)) {
            out.gaps
                .insert(format!("{path}: not a regular source file"));
        }
    }
    let mut report = out.finish(old.label.clone(), new.label.clone(), paths);
    report.excluded_nonregular = excluded.count();
    report
}

/// Serialized facts, not a second copy of the checkout. The owner of the
/// before/after comparison decides when to replace its copy.
pub(super) struct Archive {
    pub key: [u8; 32],
    pub bytes: Vec<u8>,
}

pub(super) struct Worktree {
    input: Input,
    index: Snapshot,
    archive: Option<Archive>,
}

impl Worktree {
    pub fn capture(root: &Path) -> Result<Self> {
        let mut input = Input::worktree(root)?;
        input.select(&ResolvedPathFilter::default())?;
        let (index, archive) = Snapshot::build(&input, Some(&CacheStore::new(root)))?;
        Ok(Self {
            input,
            index,
            archive,
        })
    }

    pub fn compare(
        &self,
        base: &Archive,
        paths: &BTreeSet<String>,
    ) -> Option<(Report, BTreeSet<String>)> {
        let old = CacheStore::decode_source_index(&base.key, &base.bytes)?;
        let scope = ResolvedPathFilter {
            exact: Some(paths.iter().cloned().collect()),
            glob: None,
        };
        let report = compare(
            &old,
            &self.index,
            &self.input,
            &scope,
            paths.iter().cloned().collect(),
        );
        let changed_consumers = report
            .groups
            .iter()
            .flat_map(|g| &g.sites)
            .filter(|s| {
                old.files.get(&s.file).map(|f| &f.hash)
                    != self.index.files.get(&s.file).map(|f| &f.hash)
            })
            .map(|s| s.file.clone())
            .collect();
        Some((report, changed_consumers))
    }

    pub fn take_archive(&mut self) -> Result<Archive> {
        if let Some(gap) = self.index.gaps.first() {
            anyhow::bail!("partial source capture: {gap}");
        }
        self.archive
            .take()
            .context("could not encode source capture")
    }

    /// Share the graph with the regular production audit only if it would
    /// select the same sources. Git can include files hidden by .ignore or
    /// omit local configuration used by the standalone command.
    pub fn into_dead(self, root: &Path) -> Option<DeadReport> {
        let cfg = &self.input.config;
        if root.join(".kagami.toml").is_file() != self.input.text.contains_key(".kagami.toml") {
            return None;
        }
        let files = discover_files(root, &cfg.build_ignore_globset().ok()?, None).ok()?;
        let indexed = self
            .input
            .text
            .keys()
            .filter_map(|p| detect_language(Path::new(p)).map(|lang| (p, lang)));
        if !indexed.eq(files.iter().map(|f| (&f.rel_path, f.lang))) {
            return None;
        }
        for path in collect_repo_manifest_paths(root, &files) {
            if !self.input.text.contains_key(&path)
                || !matches!(path.rsplit('/').next()?, "Cargo.toml" | "go.mod")
                    && !path.ends_with(".json")
                    && !path.ends_with(".jsonc")
            {
                return None;
            }
        }
        let options = DeadOptions {
            allowlist: load_allowlist(root, cfg.dead.allowlist.as_deref().map(Path::new)),
            ..Default::default()
        };
        Some(QueryGraph::Snapshot(self.index.graph).dead(&options))
    }
}

fn revisions(root: &Path, base: &str, head: Option<&str>) -> Result<(Input, Input)> {
    input::check_root(root)?;
    let from = input::pin(root, base).context("base unavailable")?;
    let to = match head {
        Some(name) if name == base => Some(from.clone()),
        Some(name) => Some(input::pin(root, name).context("head unavailable")?),
        None => None,
    };
    let old = Input::revision(root, from).context("reading base")?;
    let new = if let Some(rev) = to {
        Input::revision(root, rev).context("reading head")?
    } else {
        Input::worktree(root).context("reading worktree")?
    };
    Ok((old, new))
}

pub(super) fn run(
    root: &Path,
    base: &str,
    head: Option<&str>,
    paths: Vec<String>,
    use_cache: bool,
) -> Report {
    let analyze = || -> Result<Report> {
        let (mut a, mut b) = revisions(root, base, head)?;
        let scope = input::scope(&paths, &a, &b)?;
        a.select(&scope)?;
        b.select(&scope)?;
        let cache = use_cache.then(|| CacheStore::new(root));
        let (old, _) = Snapshot::build(&a, cache.as_ref()).context("analyzing base")?;
        drop(a);
        let (new, _) = Snapshot::build(&b, cache.as_ref()).context("analyzing head")?;
        Ok(compare(&old, &new, &b, &scope, paths.clone()))
    };
    analyze().unwrap_or_else(|err| Report {
        base: base.into(),
        head: head.unwrap_or("worktree").into(),
        coverage: Coverage::Unavailable,
        paths,
        gaps: [format!("{err:#}")].into(),
        groups: vec![],
        excluded_nonregular: 0,
    })
}

pub(super) fn unavailable(report: &Report) -> bool {
    report.coverage == Coverage::Unavailable
}
