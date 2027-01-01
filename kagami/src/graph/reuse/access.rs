//! Check module visibility and local dependency cycles before ranking a
//! helper. A public name alone does not make a module importable.
use super::{Access, dir};
use crate::graph::{CodeGraph, SourceIndex, join_rel_path, rust_index};
use crate::lang::rust::{Exposure, RustPaths};
use crate::model::{Confidence, EdgeKind, FileExtract, Language, Symbol, SymbolKind, Visibility};
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::{BTreeSet, HashMap};

fn reachable<T: Eq + std::hash::Hash + Clone>(
    roots: impl IntoIterator<Item = T>,
    edges: &FxHashMap<T, Vec<T>>,
) -> FxHashSet<T> {
    let mut seen = FxHashSet::default();
    let mut queue: Vec<_> = roots.into_iter().collect();
    while let Some(root) = queue.pop() {
        let next = edges.get(&root);
        if seen.insert(root)
            && let Some(next) = next
        {
            queue.extend(next.iter().cloned());
        }
    }
    seen
}

#[derive(Default)]
pub(super) struct RustScopes {
    pub unlinked: Option<rust_index::UnlinkedModule>,
    parents: FxHashMap<String, Vec<String>>,
    visible: FxHashSet<String>,
    same_crate: FxHashSet<String>,
    unavailable: FxHashSet<String>,
    // Qualified module names map to physical files or inline scopes.
    children: FxHashMap<String, Vec<String>>,
    importable: FxHashSet<String>,
    exports: FxHashSet<String>,
    item_limits: FxHashMap<String, String>,
    scopes: FxHashMap<String, String>,
}

fn nested(module: &str, path: &str) -> String {
    if path.is_empty() {
        module.to_owned()
    } else {
        format!("{module}::{path}")
    }
}

impl RustScopes {
    pub fn new(
        index: &SourceIndex,
        dest: &super::Destination<'_>,
        incomplete: &mut BTreeSet<String>,
        declarations: Vec<(&FileExtract, RustPaths)>,
    ) -> Self {
        let extracts = &index.graph.extracts;
        let sources = extracts
            .iter()
            .filter(|ext| ext.lang == Language::Rust)
            .map(|ext| ext.file.as_str());
        let crates = rust_index::discover_cargo_crates_from_manifests(&index.cargo, extracts);
        let files = &dest.files;
        let proposed = files.iter().copied().next().filter(|file| {
            files.len() == 1
                && file.ends_with(".rs")
                && (index.proposed.as_deref() == Some(*file)
                    || !sources.clone().any(|f| f == *file))
        });
        // The search directory for a child (possibly #[path]) is not
        // necessarily the module in which the child was declared.
        let key = |file: &str, decl: &crate::model::RustModPath| {
            (
                nested(&nested(file, &decl.mod_scope), &decl.mod_name),
                decl.path.clone(),
            )
        };
        let mut external = FxHashMap::default();
        let (modules, _) =
            rust_index::cargo_modules(extracts, &crates, proposed, |file, decl, child| {
                external
                    .entry(key(file, decl))
                    .or_insert_with(Vec::new)
                    .push(child.to_owned());
            });
        let library = reachable(
            crates.values().map(|c| c.lib_file.clone()),
            &modules.prod_children,
        );
        let mut result = Self {
            unlinked: modules.unlinked,
            unavailable: cargo_exclusions(&index.cargo, sources, &dest.dirs, &library, incomplete),
            ..Self::default()
        };
        if let Some(rust_index::UnlinkedModule {
            file,
            parent: Some(parent),
        }) = &result.unlinked
        {
            result.parents.insert(file.clone(), vec![parent.clone()]);
        }
        // Establish *all* lexical parents first. Resolving pub(super) and
        // pub(in crate::...) must not depend on declaration or file order.
        let mut roots = FxHashSet::default();
        let mut descendants = FxHashMap::default();
        let mut restricted = Vec::new();
        let mut exports = Vec::new();
        for (ext, paths) in declarations {
            if !modules.incoming.contains(&ext.file) && !result.unavailable.contains(&ext.file) {
                roots.insert(ext.file.clone());
            }
            result.item_limits.extend(paths.item_limits);
            result.scopes.extend(
                ext.symbol_mod_scopes
                    .iter()
                    .map(|(id, scope)| (id.clone(), nested(&ext.file, scope))),
            );
            for (decl, physical) in paths.modules {
                let scope = nested(&ext.file, &decl.scope);
                let name = nested(&scope, &decl.target);
                let children = match physical {
                    Some(path) => external
                        .get(&key(&ext.file, &path))
                        .cloned()
                        .unwrap_or_default(),
                    None => vec![name.clone()],
                };
                for child in &children {
                    result
                        .parents
                        .entry(child.clone())
                        .or_default()
                        .push(scope.clone());
                    descendants
                        .entry(scope.clone())
                        .or_insert_with(Vec::new)
                        .push(child.clone());
                }
                result
                    .children
                    .entry(name)
                    .or_default()
                    .extend(children.iter().cloned());
                restricted.push((scope, decl, children));
            }
            for export in paths.exports {
                exports.push((nested(&ext.file, &export.scope), export));
            }
        }
        result.visible = reachable(
            files
                .iter()
                .copied()
                .filter(|f| f.ends_with(".rs"))
                .map(str::to_owned),
            &result.parents,
        );
        result.same_crate = reachable(result.visible.iter().cloned(), &descendants);
        roots.extend(result.visible.iter().cloned());
        let mut edges = FxHashMap::default();
        // Dependencies of a test binary are production builds: cfg(test)
        // on an alias or module is useful only inside the same crate.
        let allowed = |scope: &str, binding: &crate::lang::rust::Binding| {
            (!binding.test_only || dest.tests && result.same_crate.contains(scope))
                && match &binding.exposure {
                    Exposure::Public => true,
                    Exposure::Private => result.visible.contains(scope),
                    Exposure::Restricted(path) => result.allowed(scope, path),
                }
        };
        for (scope, binding, children) in restricted {
            if allowed(&scope, &binding) {
                edges.entry(scope).or_insert_with(Vec::new).extend(children);
            }
        }
        let importable = reachable(roots, &edges);
        let mut accessible = FxHashSet::default();
        for (from, export) in exports {
            if importable.contains(&from)
                && allowed(&from, &export)
                && let Some((path, name)) = export.target.rsplit_once("::")
            {
                for origin in result.modules(&from, path) {
                    accessible.insert(nested(&origin, name));
                }
            }
        }
        result.importable = importable;
        result.exports = accessible;
        result
    }

    fn modules(&self, from: &str, path: &str) -> FxHashSet<String> {
        let mut files = FxHashSet::from_iter([from.to_owned()]);
        for part in path.split("::") {
            files = match part {
                "self" => continue,
                "crate" => reachable(files, &self.parents)
                    .into_iter()
                    .filter(|p| !self.parents.contains_key(p))
                    .collect(),
                "super" => files
                    .iter()
                    .filter_map(|p| self.parents.get(p))
                    .flatten()
                    .cloned()
                    .collect(),
                name => files
                    .iter()
                    .filter_map(|p| self.children.get(&nested(p, name)))
                    .flatten()
                    .cloned()
                    .collect(),
            };
        }
        files
    }

    fn allowed(&self, scope: &str, path: &str) -> bool {
        self.visible.contains(scope)
            || self.same_crate.contains(scope)
                && (path == "crate" || !self.modules(scope, path).is_disjoint(&self.visible))
    }

    pub(super) fn scope<'a>(&'a self, symbol: &'a Symbol) -> &'a str {
        self.scopes.get(&symbol.id).unwrap_or(&symbol.file)
    }

    fn visible_item(&self, s: &Symbol) -> bool {
        let scope = self.scope(s);
        match s.visibility {
            Visibility::Public => true,
            Visibility::Private => self.visible.contains(scope),
            Visibility::Internal => self
                .item_limits
                .get(&s.id)
                .is_some_and(|path| self.allowed(scope, path)),
        }
    }

    pub fn access(&self, graph: &CodeGraph, s: &Symbol, test: bool) -> Access {
        if !self.visible_item(s)
            || !self.same_crate.contains(&s.file) && (test || self.unavailable.contains(&s.file))
        {
            return Access::Unavailable;
        }
        // An inherent method is accessed through its receiver type, not
        // by importing the file that contains the impl. Follow the type
        // edge emitted at the declaration, not a same-named structure.
        let item = if s.kind == SymbolKind::Method {
            let name = s.qualified_name.rsplit_once("::").map(|(ty, _)| ty);
            let mut owners = graph
                .outgoing
                .get(&s.id)
                .into_iter()
                .flatten()
                .map(|e| &graph.edges[*e])
                .filter(|e| {
                    e.kind == EdgeKind::TypeRef
                        && e.line == s.span.start_line
                        && e.confidence != Confidence::Heuristic
                })
                .map(|e| &graph.symbols[&e.to])
                .filter(|ty| Some(ty.name.as_str()) == name);
            let Some(owner) = owners.next() else {
                return Access::Unavailable;
            };
            if owners.next().is_some() || !self.visible_item(owner) {
                return Access::Unavailable;
            }
            owner
        } else {
            s
        };
        let scope = self.scope(item);
        if self.visible.contains(scope) {
            return Access::Ancestor;
        }
        if !self.importable.contains(scope)
            && !self.exports.contains(&nested(scope, &item.name))
            && !self.exports.contains(&nested(scope, "*"))
        {
            return Access::Unavailable;
        }
        if self.same_crate.contains(&item.file) {
            Access::Crate
        } else {
            Access::Import
        }
    }
}

/// Resolve local path dependencies from manifests, never from a coincidental
/// package name. Dev-only edges do not create production import cycles.
fn cargo_exclusions<'a>(
    manifests: &HashMap<String, String>,
    sources: impl Iterator<Item = &'a str>,
    dirs: &FxHashSet<&str>,
    library: &FxHashSet<String>,
    incomplete: &mut BTreeSet<String>,
) -> FxHashSet<String> {
    let mut packages = FxHashMap::default();
    let mut workspaces = FxHashMap::default();
    for (path, text) in manifests {
        let Ok(value) = toml::from_str::<toml::Value>(text) else {
            incomplete.insert(path.clone());
            continue;
        };
        if let Some(workspace) = value.get("workspace") {
            workspaces.insert(dir(path), workspace.get("dependencies").cloned());
        }
        if value.get("package").is_some() {
            packages.insert(dir(path), value);
        }
    }
    let nearest = |mut path: &str| {
        loop {
            if let Some((&root, _)) = packages.get_key_value(path) {
                return Some(root);
            }
            if path.is_empty() {
                return None;
            }
            path = dir(path);
        }
    };
    let mut reverse = FxHashMap::default();
    for (&root, manifest) in &packages {
        let mut base = root;
        while !base.is_empty() && !workspaces.contains_key(base) {
            base = dir(base);
        }
        let workspace = workspaces.get(base).and_then(Option::as_ref);
        let targets = manifest
            .get("target")
            .and_then(toml::Value::as_table)
            .into_iter()
            .flat_map(|t| t.values());
        for table in std::iter::once(manifest).chain(targets) {
            for key in ["dependencies", "build-dependencies"] {
                let Some(deps) = table.get(key).and_then(toml::Value::as_table) else {
                    continue;
                };
                for (name, spec) in deps {
                    let (owner, dep) =
                        if spec.get("workspace").and_then(toml::Value::as_bool) == Some(true) {
                            let Some(dep) = workspace.and_then(|t| t.get(name)) else {
                                continue;
                            };
                            (base, dep)
                        } else {
                            (root, spec)
                        };
                    if let Some(path) = dep.get("path").and_then(toml::Value::as_str)
                        && !path.starts_with('/')
                        && let Some(path) = join_rel_path(owner, path)
                        && let Some((&dependency, _)) = packages.get_key_value(path.as_str())
                    {
                        reverse
                            .entry(dependency)
                            .or_insert_with(Vec::new)
                            .push(root);
                    }
                }
            }
        }
    }
    let roots: FxHashSet<_> = dirs.iter().copied().filter_map(nearest).collect();
    let dependents = reachable(roots.iter().copied(), &reverse);
    sources
        .filter(|&path| {
            nearest(dir(path)).is_some_and(|package| {
                !library.contains(path)
                    || (dependents.contains(package) && !roots.contains(package))
            })
        })
        .map(str::to_owned)
        .collect()
}

/// Follow production imports backwards. A candidate in a package already
/// depending on the destination would create a cycle, even via another file.
pub(super) fn go_dependents<'a>(
    extracts: &'a [FileExtract],
    dirs: &FxHashSet<&'a str>,
    module_roots: &[(String, String)],
) -> FxHashSet<&'a str> {
    let packages: FxHashSet<_> = extracts
        .iter()
        .filter(|e| e.lang == Language::Go)
        .map(|e| dir(&e.file))
        .collect();
    let modules = packages
        .iter()
        .map(|&dir| (dir, super::super::go_package_path(dir, module_roots)))
        .collect::<std::collections::HashMap<_, _>>();
    let by_import: FxHashMap<_, _> = modules
        .iter()
        .filter_map(|(&dir, path)| path.as_deref().map(|p| (p, dir)))
        .collect();
    let mut reverse = FxHashMap::default();
    for ext in extracts
        .iter()
        .filter(|e| e.lang == Language::Go && !e.is_test_file)
    {
        for spec in &ext.imports {
            let path = spec.split_once('=').map_or(spec.as_str(), |(_, path)| path);
            let mut target = by_import.get(path).copied();
            if target.is_none() {
                // Without go.mod, reuse the resolver's directory fallback.
                let mut suffix = path;
                while let Some((_, tail)) = suffix.split_once('/') {
                    if packages.contains(suffix) {
                        break;
                    }
                    suffix = tail;
                }
                if packages.contains(suffix)
                    && super::super::go_import_matches_dir(path, suffix, &modules)
                {
                    target = Some(suffix);
                }
            }
            if let Some(target) = target {
                reverse
                    .entry(target)
                    .or_insert_with(Vec::new)
                    .push(dir(&ext.file));
            }
        }
    }
    reachable(dirs.iter().copied(), &reverse)
}
