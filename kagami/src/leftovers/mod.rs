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
use kagami::cache::CacheStore;
use kagami::config::ResolvedPathFilter;
use modules::Modules;
use report::{Coverage, Findings, Report};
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
        let old = Snapshot::build(&a, cache.as_ref()).context("analyzing base")?;
        drop(a);
        let new = Snapshot::build(&b, cache.as_ref()).context("analyzing head")?;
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
