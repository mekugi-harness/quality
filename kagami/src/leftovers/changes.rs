//! Establish identity before looking for consequences. Do not align
//! unrelated same-name methods or treat line drift as a delete/add.
use super::index::{Snapshot, module_export};
use super::report::{Cause, Change, Findings};
use kagami::config::ResolvedPathFilter;
use kagami::graph::bridges::is_virtual_kind;
use kagami::model::{Confidence, EdgeKind, Language, Symbol, SymbolKind, Visibility};
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::BTreeMap;
use std::hash::Hash;

pub(super) struct Diff<'a> {
    pub old: &'a Snapshot,
    pub new: &'a Snapshot,
    pub to_head: Vec<Option<usize>>,
    pub to_base: Vec<Option<usize>>,
    pub removed: BTreeMap<usize, Cause>,
    changed: FxHashSet<&'a str>,
    scope: &'a ResolvedPathFilter,
}

impl<'a> Diff<'a> {
    pub fn new(
        old: &'a Snapshot,
        new: &'a Snapshot,
        scope: &'a ResolvedPathFilter,
        out: &mut Findings,
    ) -> Self {
        let mut changed = FxHashSet::default();
        for (this, other, side) in [(old, new, "base"), (new, old, "head")] {
            out.gaps
                .extend(this.gaps.iter().map(|s| format!("{side}: {s}")));
            for (path, file) in &this.files {
                if let Some(peer) = other.files.get(path) {
                    if peer.hash == file.hash {
                        continue;
                    }
                    if file.syntax.recovery_line.is_some() || peer.syntax.recovery_line.is_some() {
                        out.gaps
                            .insert(format!("{path}: syntax recovery in changed file"));
                        continue;
                    }
                    if file.generated != peer.generated {
                        out.gaps
                            .insert(format!("{path}: generated-source selection changed"));
                        continue;
                    }
                } else if other.known.contains(path) {
                    // A custom root list can be the only reason a non-source
                    // file was read. Switching lists did not skip code.
                    if *path == this.allowlist.path && !super::input::eligible(path) {
                        continue;
                    }
                    out.gaps.insert(format!(
                        "{path}: indexed on only one side; ignored or skipped"
                    ));
                    continue;
                } else if file.syntax.recovery_line.is_some() {
                    out.gaps
                        .insert(format!("{side}: {path}: incomplete syntax"));
                    continue;
                }
                changed.insert(path.as_str());
            }
        }
        let mut diff = Self {
            old,
            new,
            scope,
            changed,
            to_head: vec![None; old.symbols().len()],
            to_base: vec![None; new.symbols().len()],
            removed: BTreeMap::new(),
        };
        diff.pair(|snap, _, s| {
            Some((
                s.file.as_str(),
                snap.scope(s),
                s.kind,
                s.qualified_name.as_str(),
            ))
        });
        // A module's public slot can outlive a change in the kind of
        // declaration. Check the current endpoint and value space below.
        diff.pair(|_, _, s| module_export(s).then_some((s.file.as_str(), s.name.as_str())));
        // Overloads and moves: require matching source on both sides.
        diff.pair(|snap, i, s| Some((s.lang, s.kind, s.qualified_name.as_str(), snap.shapes[i]?)));
        diff.pair_rebound_calls();
        // Same-owner rename. A coincidentally identical short method on
        // another receiver is not a rename.
        diff.pair(|snap, i, s| {
            let owner = s.qualified_name.strip_suffix(&s.name)?;
            Some((s.lang, s.kind, owner, snap.shapes[i]?))
        });
        diff.removals();
        diff
    }

    fn pair<K: Eq + Hash>(&mut self, key: impl Fn(&'a Snapshot, usize, &'a Symbol) -> Option<K>) {
        for (i, j) in self.unique_pairs(key) {
            self.to_head[i] = Some(j);
            self.to_base[j] = Some(i);
        }
    }

    fn unique_pairs<K: Eq + Hash>(
        &self,
        key: impl Fn(&'a Snapshot, usize, &'a Symbol) -> Option<K>,
    ) -> Vec<(usize, usize)> {
        let unique = |snap: &'a Snapshot, found: &[Option<usize>]| {
            let mut index = FxHashMap::default();
            for (i, s) in snap.symbols().iter().enumerate() {
                if found[i].is_none()
                    && let Some(k) = key(snap, i, s)
                {
                    index.entry(k).and_modify(|e| *e = None).or_insert(Some(i));
                }
            }
            index
        };
        let old = unique(self.old, &self.to_head);
        let new = unique(self.new, &self.to_base);
        old.into_iter()
            .filter_map(|(k, i)| Some((i?, (*new.get(&k)?)?)))
            .collect()
    }

    // An edited move needs a unique match plus a caller that still
    // resolves to it. A chain can move as a unit; don't let a cycle
    // without a retained caller vouch for its own identity.
    fn pair_rebound_calls(&mut self) {
        let mut candidates: FxHashMap<_, _> = self
            .unique_pairs(|_, _, s| {
                self.changed(&s.file)
                    .then_some((s.lang, s.kind, s.qualified_name.as_str()))
            })
            .into_iter()
            .filter(|&(i, j)| self.old.symbols()[i].file != self.new.symbols()[j].file)
            .map(|(i, j)| (j, i))
            .collect();
        // A refactor can move methods and fields to another owner inside
        // this file. Never displace a qualified cross-file match. Insist
        // on an actual call or read below, not a shared trait or spelling.
        let reserved: FxHashSet<_> = candidates.values().copied().collect();
        for (i, j) in self.unique_pairs(|snap, _, s| {
            (matches!(s.kind, SymbolKind::Method | SymbolKind::Field) && self.changed(&s.file))
                .then_some((s.file.as_str(), snap.scope(s), s.kind, s.name.as_str()))
        }) {
            if !reserved.contains(&i)
                && self.old.symbols()[i].qualified_name != self.new.symbols()[j].qualified_name
            {
                candidates.entry(j).or_insert(i);
            }
        }
        if candidates.is_empty() {
            return;
        }
        let mut former = FxHashSet::default();
        for edge in self.old.graph.reference_sites() {
            let &[target] = edge.targets else { continue };
            if self.to_head[target as usize].is_none() && edge.confidence != Confidence::Heuristic {
                former.insert((edge.from as usize, target as usize, edge.kind));
            }
        }
        let mut ready = Vec::new();
        let mut waiting = FxHashMap::<_, Vec<_>>::default();
        for edge in self.new.graph.reference_sites() {
            let &[target] = edge.targets else { continue };
            let j = target as usize;
            let Some(&i) = candidates.get(&j) else {
                continue;
            };
            if self.old.symbols()[i].file == self.new.symbols()[j].file
                && !matches!(edge.kind, EdgeKind::Calls | EdgeKind::FieldRead)
            {
                continue;
            }
            let owner = edge.from as usize;
            if edge.confidence != Confidence::Heuristic
                && let Some(prior) = self.to_base[owner].or_else(|| candidates.get(&owner).copied())
                && former.contains(&(prior, i, edge.kind))
            {
                if self.to_base[owner].is_some() {
                    ready.push(j);
                } else {
                    waiting.entry(owner).or_default().push(j);
                }
            }
        }
        while let Some(j) = ready.pop() {
            let i = candidates[&j];
            self.to_head[i] = Some(j);
            self.to_base[j] = Some(i);
            if let Some(children) = waiting.remove(&j) {
                ready.extend(children);
            }
        }
    }

    fn removals(&mut self) {
        let preserved: FxHashSet<_> = self
            .new
            .symbols()
            .iter()
            // Script export resolution also accounts for re-exports
            // and the distinction between types and runtime values.
            .filter(|s| s.visibility == Visibility::Public && !module_export(s))
            .map(|s| (s.file.as_str(), s.qualified_name.as_str()))
            .collect();
        for (i, s) in self.old.symbols().iter().enumerate() {
            if !self.selected(&s.file) || !definition(s) {
                continue;
            }
            let dest = self.to_head[i].map(|j| &self.new.symbols()[j]);
            let change = match dest {
                Some(next) if next.name != s.name => Change::Renamed,
                Some(next) if next.file != s.file || next.qualified_name != s.qualified_name => {
                    Change::Moved
                }
                Some(next)
                    if s.visibility == Visibility::Public
                        && (next.visibility != Visibility::Public
                            || self.new.type_only(next) && !self.old.type_only(s)) =>
                {
                    Change::Unexported
                }
                Some(next)
                    if module_export(s)
                        && self.new.forward(next).is_some_and(|new| {
                            self.old.forward(s).is_none_or(|old| {
                                old.module != new.module || old.original != new.original
                            })
                        }) =>
                {
                    // Provisional: Modules keeps this only if the new
                    // forwarder actually fails to supply the old export.
                    Change::Removed
                }
                Some(_) => continue,
                None => Change::Removed,
            };
            if s.visibility == Visibility::Public
                && preserved.contains(&(s.file.as_str(), s.qualified_name.as_str()))
            {
                // A same-name re-export can replace a local implementation.
                continue;
            }
            let mut cause = Cause::new(change, s);
            if s.span.start_line == 0 {
                let binding = self.old.files[&s.file]
                    .syntax
                    .bindings
                    .iter()
                    .find(|b| b.exported && b.local == s.name);
                let Some(binding) = binding else { continue };
                cause.location.line = binding.line;
            }
            if matches!(change, Change::Renamed | Change::Moved) {
                cause.replacement = dest.map(Into::into);
            }
            self.removed.insert(i, cause);
        }
    }

    pub fn changed(&self, file: &str) -> bool {
        self.changed.contains(file)
    }

    pub fn selected(&self, file: &str) -> bool {
        self.changed(file) && self.scope.matches(file)
    }
}

pub(super) fn definition(s: &Symbol) -> bool {
    !is_virtual_kind(s.kind)
        && !s.name.is_empty()
        && s.name != "_"
        && (!s.name.starts_with('<') || s.kind == SymbolKind::Script && s.name == "<default>")
        && (s.lang != Language::Markdown
            || matches!(s.kind, SymbolKind::Section | SymbolKind::Document))
}
