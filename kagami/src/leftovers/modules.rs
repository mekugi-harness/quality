//! Compare public script bindings, not just declarations with matching names.
use super::changes::Diff;
use super::index::{Snapshot, module_export, script};
use super::report::Findings;
use kagami::model::{Symbol, SymbolKind};
use rustc_hash::{FxHashMap, FxHashSet};

struct Exports<'a> {
    snapshot: &'a Snapshot,
    direct: FxHashMap<(&'a str, &'a str), Option<usize>>,
}

#[derive(Clone, Copy)]
enum Export {
    Found(usize),
    Missing,
    Unknown,
}

impl<'a> Exports<'a> {
    fn new(snapshot: &'a Snapshot) -> Self {
        let mut direct = FxHashMap::default();
        for (i, s) in snapshot.symbols().iter().enumerate() {
            if script(s.lang) && s.name == s.qualified_name {
                direct
                    .entry((s.file.as_str(), s.name.as_str()))
                    .and_modify(|v| *v = None)
                    .or_insert(Some(i));
            }
        }
        Self { snapshot, direct }
    }

    // Follow named and locally aliased re-exports to their endpoint.
    // Keep the public ID at the start of the chain for change identity.
    fn resolve(&self, file: &'a str, name: &str, runtime: bool) -> Export {
        let first = self.declaration(file, name, runtime);
        let mut current = first;
        let mut visited = FxHashSet::default();
        while let Export::Found(i) = current {
            let s = &self.snapshot.symbols()[i];
            let Some(binding) = self.snapshot.forward(s) else {
                return first;
            };
            if !visited.insert(i) {
                return Export::Unknown;
            }
            if let Some(module) = &binding.module {
                let Some(path) = self.snapshot.graph.script_module(&s.file, module) else {
                    return Export::Unknown;
                };
                current = self.declaration(path, &binding.original, runtime);
            } else if let Some(&Some(j)) = self
                .direct
                .get(&(s.file.as_str(), binding.original.as_str()))
            {
                current = if runtime && self.snapshot.type_only(&self.snapshot.symbols()[j]) {
                    Export::Missing
                } else {
                    Export::Found(j)
                };
            } else {
                // The extractor may not model every local binding.
                return Export::Unknown;
            }
        }
        current
    }

    // A local binding wins over export *. Do not claim a missing name
    // when a package outside the checkout could still provide it.
    fn declaration(&self, file: &'a str, name: &str, runtime: bool) -> Export {
        let mut pending = vec![file];
        let mut visited = FxHashSet::default();
        let mut dest = None;
        while let Some(path) = pending.pop() {
            if !visited.insert(path) {
                continue;
            }
            let Some(f) = self.snapshot.files.get(path) else {
                return Export::Unknown;
            };
            if f.syntax.recovery_line.is_some() {
                return Export::Unknown;
            }
            if let Some(&idx) = self.direct.get(&(path, name)) {
                let Some(i) = idx else { return Export::Unknown };
                let symbol = &self.snapshot.symbols()[i];
                if module_export(symbol) && !(runtime && self.snapshot.type_only(symbol)) {
                    if dest.is_some() && dest != idx {
                        return Export::Unknown;
                    }
                    dest = idx;
                    continue;
                }
            }
            if f.syntax.dynamic_exports {
                return Export::Unknown;
            }
            // export * excludes the default binding.
            if name == "<default>" {
                continue;
            }
            for star in &f.stars {
                let Some(module) = self.snapshot.graph.script_module(path, star) else {
                    return Export::Unknown;
                };
                pending.push(module);
            }
        }
        dest.map_or(Export::Missing, Export::Found)
    }
}

pub(super) struct Modules<'a> {
    old: Exports<'a>,
    new: Exports<'a>,
}

impl<'a> Modules<'a> {
    pub fn new(diff: &mut Diff<'a>, out: &mut Findings) -> Self {
        let modules = Self {
            old: Exports::new(diff.old),
            new: Exports::new(diff.new),
        };
        diff.removed
            .retain(|&i, _| modules.retired(&diff.old.symbols()[i], out));
        if diff
            .removed
            .keys()
            .any(|&i| module_export(&diff.old.symbols()[i]))
        {
            modules.follow_aliases(diff, out);
        }
        modules
    }

    fn retired(&self, s: &'a Symbol, out: &mut Findings) -> bool {
        if !module_export(s) || !self.new.snapshot.files.contains_key(&s.file) {
            return true;
        }
        match self
            .new
            .resolve(&s.file, &s.name, !self.old.snapshot.type_only(s))
        {
            Export::Found(_) => false,
            Export::Unknown => {
                out.gaps.insert(format!(
                    "{}: cannot rule out a dynamic or forwarded export of {}",
                    s.file, s.name
                ));
                false
            }
            Export::Missing => true,
        }
    }

    // Preserve the cause across unchanged forwarding files. An edited
    // forwarder can introduce an unrelated problem outside the path filter.
    fn follow_aliases(&self, diff: &mut Diff<'a>, out: &mut Findings) {
        let mut aliases = FxHashMap::<_, Vec<_>>::default();
        for (i, s) in diff.old.symbols().iter().enumerate() {
            if !module_export(s) || diff.changed(&s.file) || !diff.new.files.contains_key(&s.file) {
                continue;
            }
            let Some(binding) = self.old.snapshot.forward(s) else {
                continue;
            };
            if let Some(module) = &binding.module
                && let Some(target) = self.original(&s.file, module, &binding.original)
            {
                aliases.entry(target).or_default().push(i);
            }
        }
        let mut queue: Vec<_> = diff.removed.keys().copied().collect();
        while let Some(i) = queue.pop() {
            for alias in aliases.remove(&i).into_iter().flatten() {
                if self.retired(&diff.old.symbols()[alias], out) {
                    diff.removed.insert(alias, diff.removed[&i].clone());
                    queue.push(alias);
                }
            }
        }
    }

    pub fn alternative(&self, s: &'a Symbol) -> bool {
        s.kind != SymbolKind::Script
            || !module_export(s)
            || !matches!(self.new.resolve(&s.file, &s.name, false), Export::Missing)
    }

    pub fn original(&self, from: &str, module: &str, name: &str) -> Option<usize> {
        // A new binding may not have existed in the old graph. Use its
        // resolved file (never just a matching short name) to check what
        // that same module exported before this change.
        let path = self
            .old
            .snapshot
            .graph
            .script_module(from, module)
            .or_else(|| self.new.snapshot.graph.script_module(from, module))?;
        match self.old.resolve(path, name, false) {
            Export::Found(i) => Some(i),
            _ => None,
        }
    }

    pub fn missing(
        &self,
        from: &str,
        module: &str,
        name: &str,
        runtime: bool,
        out: &mut Findings,
    ) -> Option<&'static str> {
        let head = self.new.snapshot;
        if let Some(path) = head.graph.script_module(from, module) {
            match self.new.resolve(path, name, runtime) {
                Export::Found(_) => return None,
                Export::Missing => {
                    if runtime && matches!(self.new.resolve(path, name, false), Export::Found(_)) {
                        return Some("only a type remains; missing runtime export");
                    }
                    return Some("missing export");
                }
                Export::Unknown => {}
            }
        } else if !module.starts_with("mod:")
            && let Some(path) = self.old.snapshot.graph.script_module(from, module)
            && !head.known.contains(path)
        {
            return Some("missing module");
        }
        out.gaps
            .insert(format!("{from}: uncertain export {name} from {module}"));
        None
    }
}
