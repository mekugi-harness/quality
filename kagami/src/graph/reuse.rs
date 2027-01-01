//! Reuse is a separate decision from structural similarity. Require
//! compatible inputs and operations before considering a structural score.
mod access;

pub use super::rust_index::UnlinkedModule;

use super::{CodeGraph, SourceIndex, impact::Location};
use crate::ir::similar::{SimilarOptions, build_ir_sig_cache, find_similar_from_sig_cache};
use crate::lang::reuse::{Helper, helpers};
use crate::model::{Confidence, EdgeKind, FileExtract, Language, Symbol, SymbolKind, Visibility};
use anyhow::{Result, ensure};
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::Serialize;
use std::collections::{BTreeSet, HashSet};
use std::path::Path;

/// Script modules can share implementations. Keep the raw IR search's
/// language partitions unchanged.
fn language_family(lang: Language) -> Language {
    match lang {
        Language::JavaScript | Language::Svelte => Language::TypeScript,
        other => other,
    }
}

/// Languages worth indexing for a reuse search. A CLI can filter before
/// parsing; an existing graph can apply the same rule without rebuilding.
pub fn candidate_languages<'a>(
    opts: &SimilarOptions,
    files: impl IntoIterator<Item = (&'a str, Language)>,
) -> Result<HashSet<Language>> {
    let mut available = HashSet::new();
    let mut families = HashSet::new();
    for (path, lang) in files {
        available.insert(lang);
        if opts.matches_path(path) {
            families.insert(language_family(lang));
        }
    }
    // Include literal destinations that do not exist yet. A directory
    // with no files does not establish a particular language.
    for path in opts.focus_paths.iter().flatten() {
        if path.ends_with('/') {
            continue;
        }
        if let Some(lang) = crate::walker::detect_language(Path::new(path)) {
            families.insert(language_family(lang));
        } else {
            ensure!(
                Path::new(path).extension().is_none(),
                "unsupported --reuse destination: {path}; select a source file or directory"
            );
        }
    }
    if opts.has_path_focus()
        && families.is_empty()
        && opts.focus_paths.as_ref().is_none_or(HashSet::is_empty)
    {
        // A glob with no matches grants no access.
        return Ok(HashSet::new());
    }
    let source = |l: &Language| !matches!(l, Language::Markdown | Language::JsonSchema);
    let compatible = |l: &Language| {
        source(l) && (families.is_empty() || families.contains(&language_family(*l)))
    };
    ensure!(
        families.is_empty() || families.iter().any(source),
        "--reuse needs a code destination; use similar without --reuse for documents"
    );
    ensure!(
        opts.langs
            .as_ref()
            .is_none_or(|set| set.iter().any(compatible)),
        "--lang excludes all compatible --reuse candidates"
    );
    available.retain(|l| compatible(l) && opts.langs.as_ref().is_none_or(|set| set.contains(l)));
    Ok(available)
}

#[derive(Debug, Serialize)]
pub struct Reuse {
    pub groups: Vec<Group>,
    pub unlinked_module: Option<UnlinkedModule>,
    pub inaccessible: usize,
    pub skipped: BTreeSet<String>,
    pub incomplete: BTreeSet<String>,
    pub total: usize,
}

#[derive(Debug, Serialize)]
pub struct Group {
    pub candidate: Implementation,
    pub also: Vec<Implementation>,
    pub basis: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct Implementation {
    #[serde(flatten)]
    pub location: Location,
    pub signature: String,
    pub access: &'static str,
    pub typed: bool,
    pub local: bool,
    pub test_only: bool,
    pub method: Option<String>,
    pub operations: Vec<String>,
    pub use_line: usize,
    pub snippet: String,
    pub test: Option<Location>,
    pub caller: Option<Location>,
    /// Only larger, non-identical implementations use a structural score.
    pub similarity: Option<f64>,
    pub difference: Option<[Excerpt; 2]>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Excerpt {
    pub line: usize,
    pub text: String,
}

struct Entry<'a> {
    ext: &'a FileExtract,
    helper: Helper<'a>,
    test_only: bool,
    access: Access,
    method: Option<&'a str>,
    focused: bool,
    test: Option<Location>,
    caller: Option<Location>,
}

// Visibility is a constraint, not an IR feature. In particular, two Go
// directories with the same package clause need not be the same package.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Access {
    File,
    Selected,
    Package,
    Ancestor,
    Crate,
    Module,
    Import,
    DefaultImport,
    Source,
    Recipe,
    Local,
    Unavailable,
}

impl Access {
    fn label(self) -> &'static str {
        match self {
            Self::File => "same file",
            Self::Selected => "in selected files; check access from other files",
            Self::Package => "same package",
            Self::Ancestor => "visible from child module",
            Self::Crate => "visible within the module boundary",
            Self::Module => "same SwiftPM target",
            Self::Import => "exported; requires import and dependency check",
            Self::DefaultImport => "via default export; check import and dependency",
            Self::Source => "different shell file; check sourcing and top-level effects",
            Self::Recipe => "different justfile; check invocation and working directory",
            Self::Local => "local closure or nested function; not callable outside its owner",
            Self::Unavailable => "inaccessible",
        }
    }
}

fn dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

impl Entry<'_> {
    fn implementation(&self, similarity: Option<f64>) -> Implementation {
        let h = &self.helper;
        Implementation {
            location: Location {
                file: self.ext.file.clone(),
                line: h.span.start_line,
                symbol: h.name.clone(),
            },
            signature: h.signature.clone(),
            access: self.access.label(),
            typed: h.typed,
            local: h.local,
            test_only: self.test_only,
            method: self.method.map(str::to_string),
            operations: h.calls.clone(),
            use_line: h.line,
            snippet: h.snippet.clone(),
            test: self.test.clone(),
            caller: self.caller.clone(),
            similarity,
            difference: None,
        }
    }

    fn body<'s>(&self, source: &'s str) -> impl Iterator<Item = (usize, &'s str)> {
        let start = self.helper.body_line;
        source[self.helper.body_bytes.clone()]
            .lines()
            .enumerate()
            .filter_map(move |(i, line)| {
                let text = line.trim();
                (!text.is_empty()).then_some((start + i, text))
            })
    }

    fn order(&self) -> impl Ord + '_ {
        // No ranking signal depends on the absence of competing candidates.
        (
            self.access >= Access::Local,
            self.access >= Access::Import,
            self.test_only,
            !self.helper.typed,
            self.helper.calls.len() > 8,
            self.test.is_none(),
            self.caller.is_none(),
            self.focused,
            self.helper.calls.len(),
            &self.ext.file,
            self.helper.span.start_line,
            &self.helper.name,
        )
    }
}

struct Destination<'a> {
    opts: &'a SimilarOptions,
    dirs: FxHashSet<&'a str>,
    files: FxHashSet<&'a str>,
    tests: bool,
    rust: access::RustScopes,
    swift_targets: FxHashSet<&'a str>,
    go_dependents: FxHashSet<&'a str>,
    go_packages: FxHashMap<&'a str, FxHashSet<&'a str>>,
}

impl<'a> Destination<'a> {
    fn new(
        opts: &'a SimilarOptions,
        languages: &HashSet<Language>,
        extracts: &'a [FileExtract],
        module_roots: &[(String, String)],
    ) -> Self {
        let mut tests = false;
        let mut dirs = FxHashSet::default();
        let mut files = FxHashSet::default();
        let mut go_packages = FxHashMap::<_, FxHashSet<_>>::default();
        for ext in extracts
            .iter()
            .filter(|e| languages.contains(&e.lang) && opts.matches_path(&e.file))
        {
            if ext.lang == Language::Go {
                go_packages
                    .entry(dir(&ext.file))
                    .or_default()
                    .insert(ext.package_or_module.as_str());
            }
            tests |= ext.is_test_file;
            dirs.insert(dir(&ext.file));
            files.insert(ext.file.as_str());
        }
        for path in opts.focus_paths.iter().flatten() {
            if !path.ends_with('/') && crate::walker::detect_language(Path::new(path)).is_some() {
                tests |= crate::lang::is_test_path(path);
                files.insert(path.as_str());
                dirs.insert(dir(path));
            } else {
                dirs.insert(path.trim_end_matches('/'));
            }
        }
        let swift_targets = files
            .iter()
            .filter_map(|p| crate::lang::swift_target(p))
            .collect();
        // An external Go test package can import the package being
        // tested, or its dependents, without creating a production cycle.
        let go_roots = dirs
            .iter()
            .copied()
            .filter(|d| {
                !go_packages
                    .get(d)
                    .is_some_and(|pkgs| pkgs.iter().all(|p| p.ends_with("_test")))
            })
            .collect();
        let go_dependents = access::go_dependents(extracts, &go_roots, module_roots);
        Self {
            opts,
            dirs,
            files,
            tests: opts.include_tests && tests,
            rust: access::RustScopes::default(),
            swift_targets,
            go_dependents,
            go_packages,
        }
    }

    fn access(
        &self,
        graph: &CodeGraph,
        ext: &FileExtract,
        sym: Option<&Symbol>,
        helper: &Helper<'_>,
        test: bool,
    ) -> Access {
        if helper.local {
            return Access::Local;
        }
        if ext.lang == Language::Go
            && self.dirs.contains(dir(&ext.file))
            && self.go_packages.get(dir(&ext.file)).map_or_else(
                || !ext.package_or_module.ends_with("_test"),
                |packages| packages.contains(ext.package_or_module.as_str()),
            )
        {
            return Access::Package;
        }
        let script = language_family(ext.lang) == Language::TypeScript;
        if let Some(s) = sym
            && s.kind == SymbolKind::Method
            && ((script || ext.lang == Language::Php) && s.visibility != Visibility::Public
                || ext.lang == Language::Swift && s.visibility == Visibility::Private)
        {
            return Access::Unavailable;
        }
        if self.files.contains(ext.file.as_str()) {
            return if self.files.len() == 1 {
                Access::File
            } else {
                Access::Selected
            };
        }
        let Some(s) = sym else {
            return Access::Unavailable;
        };
        if ext.lang == Language::Rust {
            return self.rust.access(graph, s, test);
        }
        if ext.lang == Language::Swift {
            let same = crate::lang::swift_target(&ext.file)
                .is_some_and(|path| self.swift_targets.contains(path));
            let visible = |s: &Symbol| {
                s.visibility == Visibility::Public || (same && s.visibility == Visibility::Internal)
            };
            if !visible(s)
                || (s.kind == SymbolKind::Method
                    && s.qualified_name.rsplit_once('.').is_some_and(|(class, _)| {
                        !ext.symbols
                            .iter()
                            .any(|owner| owner.qualified_name == class && visible(owner))
                    }))
            {
                return Access::Unavailable;
            }
            return if same { Access::Module } else { Access::Import };
        }
        if helper.instance {
            // A Svelte instance export is a component member, not a named import.
            return Access::Unavailable;
        }
        if helper.default_export {
            return Access::DefaultImport;
        }
        if s.visibility != Visibility::Public {
            return Access::Unavailable;
        }
        if script
            && s.kind == SymbolKind::Method
            && let Some((class, _)) = s.qualified_name.rsplit_once('.')
            && !ext.symbols.iter().any(|owner| {
                owner.qualified_name == class && owner.visibility == Visibility::Public
            })
        {
            return Access::Unavailable;
        }
        if ext.lang == Language::Bash {
            return Access::Source;
        }
        if ext.lang == Language::Just {
            return Access::Recipe;
        }
        if ext.lang == Language::Go {
            if test
                || ext.package_or_module.rsplit("::").next() == Some("main")
                || self.go_dependents.contains(dir(&ext.file))
            {
                return Access::Unavailable;
            }
            if let Some((prefix, _)) = ext.file.rsplit_once("/internal/")
                && !self.dirs.iter().any(|d| Path::new(d).starts_with(prefix))
            {
                return Access::Unavailable;
            }
        }
        Access::Import
    }

    fn entry(
        &self,
        graph: &CodeGraph,
        ext: &'a FileExtract,
        mut helper: Helper<'a>,
    ) -> Option<Entry<'a>> {
        let owner = helper.owner;
        let symbol = owner.filter(|s| s.name == helper.name);
        let test_only = ext.is_test_file || owner.is_some_and(|s| s.is_test);
        if (test_only && !self.tests)
            || symbol.is_some_and(|s| {
                s.is_entrypoint && !matches!(s.kind, SymbolKind::Method | SymbolKind::Recipe)
            })
        {
            return None;
        }
        let access = self.access(graph, ext, symbol, &helper, test_only);
        // Names alone cannot make unrelated types, fields or callees
        // interchangeable. Include resolved identities in the contract.
        let mut key = blake3::Hasher::new();
        key.update(&helper.contract);
        if let Some(s) = owner
            && let Some(edges) = graph.outgoing.get(&s.id)
        {
            let mut dependencies = Vec::new();
            for edge in edges.iter().map(|&e| &graph.edges[e]) {
                if edge.confidence == Confidence::Heuristic
                    || !(helper.span.start_line..=helper.span.end_line).contains(&edge.line)
                    || !matches!(
                        edge.kind,
                        EdgeKind::Calls
                            | EdgeKind::TypeRef
                            | EdgeKind::FieldRead
                            | EdgeKind::VariantConstruct
                    )
                {
                    continue;
                }
                if edge.kind == EdgeKind::TypeRef && !helper.nominal.is_empty() {
                    let name = &graph.symbols[&edge.to].name;
                    helper.nominal.retain(|t| t != name);
                }
                dependencies.push(edge.to.as_str());
            }
            dependencies.sort_unstable();
            for id in dependencies {
                crate::ir::similar::hash_len_str(&mut key, id);
            }
        }
        if !helper.nominal.is_empty() {
            // At best this is a syntax match within one lexical owner.
            helper.typed = false;
            let scope = match ext.lang {
                Language::Go => &ext.package_or_module,
                Language::Rust => owner.map_or(ext.file.as_str(), |s| self.rust.scope(s)),
                _ => &ext.file,
            };
            crate::ir::similar::hash_len_str(&mut key, scope);
        }
        helper.contract = *key.finalize().as_bytes();
        let mut test = None;
        let mut caller = None;
        if let Some(s) = symbol
            && let Some(incoming) = graph.incoming.get(&s.id)
        {
            for edge in incoming.iter().map(|&e| &graph.edges[e]) {
                if !matches!(edge.kind, EdgeKind::Calls | EdgeKind::RecipeDep)
                    || edge.confidence == Confidence::Heuristic
                {
                    continue;
                }
                let from = &graph.symbols[&edge.from];
                let site = Location {
                    file: edge.file.clone(),
                    line: edge.line,
                    symbol: from.qualified_name.clone(),
                };
                let slot = if from.is_test { &mut test } else { &mut caller };
                if slot.as_ref().is_none_or(|prev| &site < prev) {
                    *slot = Some(site);
                }
            }
        }
        Some(Entry {
            ext,
            helper,
            test_only,
            access,
            method: symbol
                .filter(|s| s.kind == SymbolKind::Method)
                .map(|s| s.qualified_name.as_str()),
            focused: self.opts.matches_path(&ext.file),
            test,
            caller,
        })
    }
}

type PairScores = FxHashMap<(usize, usize), f64>;

struct Matches {
    anchor: usize,
    peers: Vec<(usize, Option<f64>)>,
    basis: &'static str,
}

impl Matches {
    // Compute contrasts only for visible groups. Each distinct source
    // is read and verified at most once per group, even for many peers.
    fn render(
        self,
        entries: &[Entry<'_>],
        read: &impl Fn(&str) -> Option<String>,
        skipped: &mut BTreeSet<String>,
    ) -> Group {
        let anchor = &entries[self.anchor];
        let mut sources = FxHashMap::default();
        for &(i, score) in &self.peers {
            if score.is_some() {
                for ext in [anchor.ext, entries[i].ext] {
                    sources.entry(&ext.file).or_insert_with(|| {
                        let src = super::read_code(read, &ext.file, &ext.blake3);
                        if src.is_none() {
                            skipped.insert(ext.file.clone());
                        }
                        src
                    });
                }
            }
        }
        let mut also = Vec::with_capacity(self.peers.len());
        for (i, score) in self.peers {
            let peer = &entries[i];
            let mut member = peer.implementation(score);
            if score.is_some()
                && let Some(a) = &sources[&anchor.ext.file]
                && let Some(b) = &sources[&peer.ext.file]
                && let Some((left, right)) =
                    anchor.body(a).zip(peer.body(b)).find(|(a, b)| a.1 != b.1)
            {
                member.difference = Some([left, right].map(|(line, text)| Excerpt {
                    line,
                    text: text.chars().take(160).collect(),
                }));
            }
            also.push(member);
        }
        Group {
            candidate: anchor.implementation(None),
            also,
            basis: self.basis,
        }
    }
}

// Canonical IR remains the candidate generator for larger near matches.
// Never transitively close its pairs: each member must match the anchor.
fn scores(graph: &CodeGraph, opts: &SimilarOptions, entries: &[Entry<'_>]) -> PairScores {
    let keys: FxHashMap<_, _> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| !e.helper.local && e.access < Access::Local)
        .map(|(i, e)| {
            (
                (
                    e.ext.file.as_str(),
                    e.helper.span.start_line,
                    e.method.unwrap_or(&e.helper.name),
                ),
                i,
            )
        })
        .collect();
    let mut scores = PairScores::default();
    if keys.is_empty() {
        return scores;
    }
    let cache = build_ir_sig_cache(&graph.extracts, [0; 32], true);
    let opts = SimilarOptions {
        include_docs: false,
        strict_literals: true,
        limit: 0,
        ..opts.clone()
    };
    for p in find_similar_from_sig_cache(&cache, &opts, None) {
        let Some(&a) = keys.get(&(p.file_a.as_str(), p.span_a.start_line, p.symbol_a.as_str()))
        else {
            continue;
        };
        let Some(&b) = keys.get(&(p.file_b.as_str(), p.span_b.start_line, p.symbol_b.as_str()))
        else {
            continue;
        };
        scores.insert((a.min(b), a.max(b)), p.score);
    }
    scores
}

impl SourceIndex {
    /// Supply the code for this snapshot. Module metadata is already
    /// pinned to the graph, and stale bytes are not paired with old facts.
    /// Select destinations with the same path filters as structural search.
    /// `focus_paths` may include prospective files or directories ending in /.
    pub fn reuse(
        &self,
        opts: &SimilarOptions,
        uses: &[String],
        read: impl Fn(&str) -> Option<String> + Sync,
    ) -> Result<Reuse> {
        let graph = &self.graph;
        let languages = candidate_languages(
            opts,
            graph.extracts.iter().map(|e| (e.file.as_str(), e.lang)),
        )?;
        let mut incomplete: BTreeSet<_> = self
            .incomplete
            .iter()
            .filter(|p| {
                languages.contains(&if p.ends_with("go.mod") {
                    Language::Go
                } else {
                    Language::Rust
                })
            })
            .cloned()
            .collect();
        let mut dest = Destination::new(opts, &languages, &graph.extracts, &self.go_modules);
        let mut skipped: BTreeSet<_> = self.skipped.iter().cloned().collect();
        let files: Vec<_> = graph
            .extracts
            .par_iter()
            .filter(|ext| {
                !ext.is_generated
                    && (!ext.is_test_file || dest.tests)
                    && languages.contains(&ext.lang)
            })
            .map(|ext| {
                let parsed = super::read_code(&read, &ext.file, &ext.blake3)
                    .and_then(|src| helpers(ext, &src, uses));
                (ext, parsed)
            })
            .collect();
        let mut parsed = vec![];
        let mut declarations = vec![];
        for (ext, result) in files {
            let Some((helpers, partial, paths)) = result else {
                skipped.insert(ext.file.clone());
                continue;
            };
            if partial {
                incomplete.insert(ext.file.clone());
            }
            if ext.lang == Language::Rust {
                declarations.push((ext, paths));
            }
            parsed.push((ext, helpers));
        }
        if languages.contains(&Language::Rust) {
            dest.rust = access::RustScopes::new(self, &dest, &mut incomplete, declarations);
        }
        // Missing dependency evidence cannot turn a potential import
        // cycle into a recommendation. Same-package helpers still work.
        let missing_go = incomplete.iter().any(|p| p.ends_with("go.mod"));
        let missing_cargo = incomplete.iter().any(|p| p.ends_with("Cargo.toml"));
        let mut entries = vec![];
        for (ext, helpers) in parsed {
            let uncertain = ext.lang == Language::Go && missing_go
                || ext.lang == Language::Rust && missing_cargo;
            for mut entry in helpers
                .into_iter()
                .filter_map(|h| dest.entry(graph, ext, h))
            {
                if uncertain && entry.access == Access::Import {
                    entry.access = Access::Unavailable;
                }
                entries.push(entry);
            }
        }
        entries.sort_unstable_by(|a, b| a.order().cmp(&b.order()));
        let mut buckets = FxHashMap::default();
        for (i, e) in entries.iter().enumerate() {
            buckets
                .entry((language_family(e.ext.lang), e.helper.contract))
                .or_insert_with(Vec::new)
                .push(i);
        }
        let lookup = !uses.is_empty();
        if !lookup {
            buckets.retain(|_, ids| ids.len() > 1 && ids.iter().any(|&i| entries[i].focused));
        }
        let scores = if lookup
            || !buckets.values().any(|ids| {
                ids.iter()
                    .skip(1)
                    .any(|&i| entries[i].helper.body != entries[ids[0]].helper.body)
            }) {
            PairScores::default()
        } else {
            scores(graph, opts, &entries)
        };
        let mut groups = vec![];
        let mut seen = vec![false; entries.len()];
        let mut inaccessible = 0;
        for (i, anchor) in entries.iter().enumerate() {
            if seen[i] {
                continue;
            }
            if anchor.access == Access::Unavailable {
                inaccessible += usize::from(lookup);
                continue;
            }
            if anchor.helper.local && (lookup || !anchor.focused) {
                continue;
            }
            let mut also = vec![];
            let mut focused = anchor.focused;
            let mut structural = false;
            let Some(ids) =
                buckets.get(&(language_family(anchor.ext.lang), anchor.helper.contract))
            else {
                continue;
            };
            for &j in ids {
                let peer = &entries[j];
                if i >= j || seen[j] {
                    continue;
                }
                let same = peer.helper.body == anchor.helper.body;
                let score = scores.get(&(i, j)).copied();
                if !same && (score.is_none() || !anchor.helper.typed || !peer.helper.typed) {
                    continue;
                }
                if peer.access == Access::Unavailable || peer.helper.local && !peer.focused {
                    if !lookup && anchor.focused {
                        inaccessible += 1;
                    }
                    continue;
                }
                if !same {
                    structural = true;
                }
                also.push((j, if same { None } else { score }));
                focused |= peer.focused;
            }
            if !lookup && (also.is_empty() || !focused) {
                continue;
            }
            let basis = if anchor.helper.local {
                "matching local helpers; compare captured state before sharing"
            } else if also.is_empty() {
                "requested operations"
            } else if structural {
                "matching signature and operations; body differs, compare before reuse"
            } else if matches!(anchor.ext.lang, Language::Just | Language::Bash) {
                "same command syntax; compare execution contexts"
            } else if anchor.helper.typed {
                "same typed signature, operations, literals and control flow"
            } else {
                "matching syntax; type information incomplete"
            };
            // Only an accepted group can claim an implementation. A
            // focused member need not be its highest-ranked definition.
            for &(j, _) in &also {
                seen[j] = true;
            }
            groups.push(Matches {
                anchor: i,
                peers: also,
                basis,
            });
        }
        if !lookup {
            // Prefer a callable, tested definition over a set of local
            // closures. Within that tier, lead with the largest decision.
            groups.sort_by_key(|g| {
                let anchor = &entries[g.anchor];
                (
                    anchor.helper.local,
                    anchor.test_only,
                    !anchor.helper.typed,
                    anchor.test.is_none(),
                    std::cmp::Reverse(g.peers.len()),
                )
            });
        }
        let total = groups.len();
        if opts.limit > 0 {
            groups.truncate(opts.limit);
        }
        Ok(Reuse {
            groups: groups
                .into_iter()
                .map(|g| g.render(&entries, &read, &mut skipped))
                .collect(),
            unlinked_module: dest.rust.unlinked,
            inaccessible,
            skipped,
            incomplete,
            total,
        })
    }
}
