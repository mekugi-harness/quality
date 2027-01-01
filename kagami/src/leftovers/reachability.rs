//! Attribute a newly disconnected component to the old, now missing
//! production edge, not to whichever helper happened to change line.
use super::changes::Diff;
use super::report::{Cause, Change, Evidence, Findings, Kind, Site};
use kagami::graph::dead::Audit;
use kagami::graph::impact::Location;
use kagami::model::{EdgeKind, Language};
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Unreachable {
    target: usize,
    cycle: bool,
    reason: String,
}

// Project the audit once. Keep enough to explain a loss of reachability
// without retaining the source or rescanning every guard in a warm index.
pub(super) fn project(after: &[kagami::model::Symbol], audit: &Audit) -> Vec<Unreachable> {
    let mut out = Vec::new();
    let eligible: FxHashSet<_> = audit
        .report
        .symbols
        .iter()
        .map(|d| (d.file.as_str(), d.symbol.as_str(), d.span.start_line))
        .collect();
    let cycles: BTreeSet<_> = audit.cycles.iter().flat_map(|c| &c.members).collect();
    let details: BTreeMap<_, _> = audit.details.iter().map(|d| (&d.target, d)).collect();
    for (j, target) in after.iter().enumerate() {
        if !eligible.contains(&(
            target.file.as_str(),
            target.qualified_name.as_str(),
            target.span.start_line,
        )) {
            continue;
        }
        let location = Location::from(target);
        let cycle = cycles.contains(&location);
        let label = if cycle {
            "unreachable cycle"
        } else {
            "no production path"
        };
        let mut reason = format!("{label} to `{}`", target.qualified_name);
        if let Some(detail) = details.get(&location) {
            if let Some(test) = detail.test_path.first() {
                reason.push_str(&format!("; test path from `{}:{}`", test.file, test.line));
            }
            if let Some(ext) = &detail.exposure {
                reason.push_str(&format!("; check {} `{}`", ext.reason, ext.source.symbol));
            }
        }
        out.push(Unreachable {
            target: j,
            cycle,
            reason,
        });
    }
    out
}

pub(super) fn compare(diff: &Diff<'_>, out: &mut Findings) {
    let before = diff.old.symbols();
    let after = diff.new.symbols();
    let lost = |i: usize| diff.old.live[i] && diff.to_head[i].is_some_and(|j| !diff.new.live[j]);
    let mut downstream = FxHashMap::default();
    let mut origins = FxHashMap::default();
    let mut queue = VecDeque::new();
    let mut seed = |i, cause: Cause| {
        origins.entry(i).or_insert_with(|| {
            queue.push_back(i);
            cause
        });
    };
    for (i, s) in before.iter().enumerate() {
        if lost(i) && s.is_entrypoint && diff.selected(&s.file) {
            seed(i, Cause::new(Change::Disconnected, s));
        }
    }
    super::allowlist::compare(diff, out, |i, cause| {
        if lost(i) {
            seed(i, cause);
        }
    });
    for edge in diff.old.graph.reference_sites() {
        let i = edge.from as usize;
        let caller = &before[i];
        if !diff.old.live[i]
            || caller.is_test
            || caller.lang == Language::Markdown
            || matches!(edge.kind, EdgeKind::EnvRef | EdgeKind::InterfaceCall)
        {
            continue;
        }
        for &target in edge.targets {
            let j = target as usize;
            if !lost(j) {
                continue;
            }
            if lost(i) {
                downstream.entry(i).or_insert_with(Vec::new).push(j);
            } else if diff.selected(&caller.file) {
                let cause = diff.removed.get(&i).cloned().unwrap_or_else(|| {
                    let mut cause = Cause::new(Change::Disconnected, caller);
                    cause.location.line = edge.line.max(1);
                    cause
                });
                seed(j, cause);
            }
        }
    }
    while let Some(i) = queue.pop_front() {
        for &j in downstream.get(&i).into_iter().flatten() {
            if !origins.contains_key(&j) {
                origins.insert(j, origins[&i].clone());
                queue.push_back(j);
            }
        }
    }
    for item in &diff.new.unreachable {
        let j = item.target;
        let target = &after[j];
        let cause = match diff.to_base[j] {
            Some(i) => {
                let Some(cause) = origins.get(&i) else {
                    continue;
                };
                cause.clone()
            }
            None if diff.selected(&target.file) => Cause::new(Change::Added, target),
            None => continue,
        };
        let kind = if item.cycle {
            Kind::Cycle
        } else {
            Kind::Unreachable
        };
        out.add(
            &cause,
            Site {
                kind,
                text_match: None,
                evidence: Evidence::Inferred,
                file: target.file.clone(),
                line: target.span.start_line,
                test: target.is_test,
                reason: item.reason.clone(),
            },
        );
    }

    let mut seen = FxHashMap::default();
    for guard in &diff.old.guards {
        *seen
            .entry((&guard.file, &guard.owner, &guard.condition))
            .or_insert(0usize) += 1;
    }
    for guard in &diff.new.guards {
        if !diff.selected(&guard.file) {
            continue;
        }
        if let Some(count) = seen.get_mut(&(&guard.file, &guard.owner, &guard.condition))
            && *count > 0
        {
            *count -= 1;
            continue;
        }
        let cause = Cause {
            change: Change::Changed,
            location: Location {
                file: guard.file.clone(),
                symbol: guard.owner.clone(),
                line: guard.line,
            },
            replacement: None,
        };
        let reason = match guard.returned_at {
            Some(line) => format!(
                "prior guard `{}` already exits at line {line}",
                guard.condition
            ),
            None => "condition is always false".to_owned(),
        };
        out.add(
            &cause,
            Site {
                kind: Kind::Branch,
                text_match: None,
                evidence: Evidence::Inferred,
                file: guard.file.clone(),
                line: guard.line,
                test: false,
                reason,
            },
        );
    }
}
