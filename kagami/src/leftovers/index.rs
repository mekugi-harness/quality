//! Build independent, offline facts. Do not retain source text in a hook
//! baseline. In particular, offsets only refer to this snapshot's input.
use super::allowlist::Allowlist;
use super::reachability::{self, Unreachable};
use super::{Archive, input::Input};
use anyhow::Result;
use kagami::cache::{CacheStore, QuerySnapshot};
use kagami::config::KagamiConfig;
use kagami::graph::{SourceBuildOptions, source_hash};
use kagami::lang::evidence::{self, Binding, Facts, Role};
use kagami::model::{BridgeKind, BridgeRole, EdgeKind, FileExtract, Language, Symbol, SymbolKind};
use kagami::walker::detect_language;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

pub(super) fn script(lang: Language) -> bool {
    matches!(
        lang,
        Language::TypeScript | Language::JavaScript | Language::Svelte
    )
}

pub(super) fn module_export(s: &Symbol) -> bool {
    script(s.lang)
        && s.visibility == kagami::model::Visibility::Public
        && s.name == s.qualified_name
}

#[derive(Serialize, Deserialize)]
pub(super) struct Snapshot {
    pub label: String,
    pub graph: QuerySnapshot,
    pub files: BTreeMap<String, File>,
    pub known: HashSet<String>,
    pub nonregular: BTreeSet<String>,
    pub gaps: BTreeSet<String>,
    pub live: Vec<bool>,
    pub shapes: Vec<Option<[u8; 16]>>,
    pub guards: Vec<Guard>,
    pub unreachable: Vec<Unreachable>,
    pub allowlist: Allowlist,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Guard {
    pub file: String,
    pub owner: String,
    pub line: usize,
    pub condition: String,
    pub returned_at: Option<usize>,
}

#[derive(Serialize, Deserialize, Default)]
pub(super) struct File {
    pub hash: String,
    pub lines: usize,
    pub syntax: Facts,
    refs: Vec<StoredRef>,
    words: Vec<Box<str>>,
    pub stars: Vec<String>,
    pub aliases: Vec<(String, String)>,
    pub contracts: Vec<Contract>,
    pub scopes: HashMap<String, String>,
    pub generated: bool,
    pub test: bool,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct StoredRef {
    name: u32,
    qualifier: Option<u32>,
    line: u32,
    kind: EdgeKind,
}

pub(super) struct Reference<'a> {
    pub name: &'a str,
    pub qualifier: Option<&'a str>,
    pub line: usize,
    pub kind: EdgeKind,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Contract {
    pub key: String,
    pub kind: ContractKind,
    pub line: usize,
    pub role: BridgeRole,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(super) enum ContractKind {
    Environment,
    Command,
    WireMethod,
    WireType,
    WireField,
    Registration,
}

impl ContractKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Environment => "environment key",
            Self::Command => "command",
            Self::WireMethod => "wire method",
            Self::WireType => "wire type",
            Self::WireField => "wire field",
            Self::Registration => "registration",
        }
    }
}

impl File {
    pub fn references_from(&self, line: usize) -> impl Iterator<Item = Reference<'_>> {
        let i = self.refs.partition_point(|r| (r.line as usize) < line);
        self.refs[i..].iter().map(|r| Reference {
            name: &self.words[r.name as usize],
            qualifier: r.qualifier.map(|q| self.words[q as usize].as_ref()),
            kind: r.kind,
            line: r.line as usize,
        })
    }

    fn new<'a>(ext: &'a FileExtract, syntax: Facts, text: &str) -> Self {
        // Large checkouts have millions of references. Intern names once
        // per file rather than cloning two strings for each site on both
        // sides. File size is bounded by the source reader.
        let mut ids = rustc_hash::FxHashMap::default();
        let mut words = Vec::new();
        let mut word = |s: &'a str| {
            *ids.entry(s).or_insert_with(|| {
                let i = words.len() as u32;
                words.push(Box::<str>::from(s));
                i
            })
        };
        let mut refs: Vec<_> = ext
            .refs
            .iter()
            .map(|r| StoredRef {
                name: word(&r.target_name),
                // A receiver's spelling is never a script module path.
                qualifier: r
                    .qualifier
                    .as_deref()
                    .filter(|_| !script(ext.lang) || r.receiver_chain.is_none())
                    .map(&mut word),
                line: r.line as u32,
                kind: r.kind,
            })
            .collect();
        refs.sort_by_key(|r| r.line);
        refs.dedup();
        let aliases = ext
            .rust_uses
            .iter()
            .filter_map(|item| {
                let name = item.target_path.rsplit("::").next()?;
                (name != item.local_name && name != "*" && item.local_name != "_")
                    .then(|| (item.target_path.clone(), item.local_name.clone()))
            })
            .collect();
        let mut contracts: Vec<_> = ext
            .bridges
            .iter()
            .filter_map(|hint| {
                let key = hint.key.trim();
                let (kind, key) = match hint.bridge_kind {
                    BridgeKind::EnvKey => (ContractKind::Environment, key),
                    BridgeKind::ExecTarget => (ContractKind::Command, key.trim_start_matches("./")),
                    BridgeKind::WireContract => {
                        if let Some(method) = key.strip_prefix("rpc:") {
                            (ContractKind::WireMethod, method)
                        } else {
                            (ContractKind::WireType, key.strip_prefix("type:")?)
                        }
                    }
                };
                valid_key(key).then(|| Contract {
                    key: key.to_owned(),
                    kind,
                    line: hint.line,
                    role: hint.role,
                })
            })
            .collect();
        for literal in &syntax.literals {
            let kind = match literal.role {
                Role::Registration | Role::Alias => ContractKind::Registration,
                Role::WireField | Role::WireAlias => ContractKind::WireField,
                _ => continue,
            };
            if let Some(value) = text.get(literal.start..literal.end) {
                let key = kagami::lang::strip_quotes(value);
                if valid_key(&key) {
                    contracts.push(Contract {
                        key,
                        kind,
                        line: literal.line,
                        role: BridgeRole::Producer,
                    });
                }
            }
        }
        Self {
            hash: ext.blake3.clone(),
            lines: ext.total_lines,
            syntax,
            refs,
            words,
            stars: ext.ts_star_reexports.clone(),
            aliases,
            contracts,
            scopes: ext.symbol_mod_scopes.clone(),
            generated: ext.is_generated,
            test: ext.is_test_file,
        }
    }
}

// Keys only, never payloads or interpolated expressions.
fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 160
        && key
            .chars()
            .all(|c| c.is_alphanumeric() || "_-./:".contains(c))
}

fn parse(
    path: &str,
    lang: Language,
    text: &str,
    cfg: &KagamiConfig,
    md_fp: &[u8],
    cache: Option<&CacheStore>,
) -> Result<(FileExtract, File)> {
    let hash = source_hash(lang, text.as_bytes(), md_fp);
    let (ext, facts) = match cache.and_then(|c| c.load_shared_evidence(path, lang, &hash)) {
        Some((ext, Some(facts))) => (ext, facts),
        previous => {
            let (ext, facts) = if let Some((ext, _)) = previous {
                (ext, evidence::inspect(path, lang, text))
            } else {
                evidence::extract(path, lang, text, hash, &cfg.markdown)?
            };
            if let Some(cache) = cache {
                cache.save_shared_evidence(&ext, Some(&facts));
            }
            (ext, facts)
        }
    };
    let file = File::new(&ext, facts, text);
    Ok((ext, file))
}

impl Snapshot {
    pub fn build(input: &Input, cache: Option<&CacheStore>) -> Result<(Self, Option<Archive>)> {
        let store = cache
            .filter(|_| input.skipped.is_empty())
            .map(|c| (c, input.fingerprint()));
        if let Some((cache, key)) = store
            && let Some((mut snapshot, bytes)) = cache.load_source_index::<Self>(&key)
        {
            snapshot.label = input.label.clone();
            return Ok((snapshot, Some(Archive { key, bytes })));
        }
        let cfg = &input.config;
        let fp = cfg.markdown.fingerprint_bytes();
        let test_paths = cfg.build_test_paths_globset()?;
        let parsed: Vec<_> = input
            .text
            .par_iter()
            .filter_map(|(path, text)| {
                let lang = detect_language(Path::new(path))?;
                Some((path, parse(path, lang, text, cfg, &fp, cache)))
            })
            .collect();
        let mut files = BTreeMap::new();
        let mut gaps = input.skipped.clone();
        let mut extracts = Vec::with_capacity(parsed.len());
        for (path, result) in parsed {
            match result {
                Ok((ext, mut file)) => {
                    file.test |= test_paths.as_ref().is_some_and(|set| set.is_match(path));
                    files.insert(path.clone(), file);
                    extracts.push(ext);
                }
                Err(e) => {
                    gaps.insert(format!("{path}: extraction failed ({e})"));
                }
            }
        }
        for (path, text) in &input.text {
            if detect_language(Path::new(path)).is_none() {
                files.insert(
                    path.clone(),
                    File {
                        hash: blake3::hash(text.as_bytes()).to_hex().to_string(),
                        test: kagami::lang::is_test_path(path)
                            || test_paths.as_ref().is_some_and(|set| set.is_match(path)),
                        ..File::default()
                    },
                );
            }
        }
        let graph = QuerySnapshot::from_indexed_sources(
            extracts,
            input
                .text
                .iter()
                .map(|(path, text)| (path.as_str(), text.as_str())),
            &SourceBuildOptions {
                markdown: cfg.markdown.clone(),
                test_paths: test_paths.as_ref(),
                known_paths: Some(&input.paths),
                ..Default::default()
            },
        )?;
        let (allowlist, options) = Allowlist::index(input, graph.symbols());
        let (mut audit, live) =
            graph.audit_with_liveness(&options, |path| input.text.get(path).cloned());
        gaps.extend(
            audit
                .gaps
                .skipped
                .iter()
                .map(|path| format!("{path}: guard scan unavailable")),
        );
        let guards = audit
            .branches
            .drain(..)
            .map(|branch| Guard {
                file: branch.owner.file,
                owner: branch.owner.symbol,
                line: branch.guard.line,
                condition: branch.guard.condition,
                returned_at: branch.guard.returned_at,
            })
            .collect();
        let shapes = fingerprints(graph.symbols(), &input.text);
        let unreachable = reachability::project(graph.symbols(), &audit);
        let snapshot = Self {
            label: input.label.clone(),
            known: input.paths.clone(),
            nonregular: input.nonregular.clone(),
            files,
            graph,
            live,
            shapes,
            guards,
            unreachable,
            allowlist,
            gaps,
        };
        let archive = store
            .filter(|_| snapshot.gaps.is_empty())
            .and_then(|(cache, key)| {
                let bytes = cache.save_source_index(&key, &snapshot)?;
                Some(Archive { key, bytes })
            });
        Ok((snapshot, archive))
    }

    pub fn symbols(&self) -> &[Symbol] {
        self.graph.symbols()
    }

    pub fn forward(&self, s: &Symbol) -> Option<&Binding> {
        if s.kind != SymbolKind::Script {
            return None;
        }
        let bindings = &self.files.get(&s.file)?.syntax.bindings;
        let export = bindings.iter().find(|b| b.exported && b.local == s.name)?;
        if export.module.is_none()
            && let Some(import) = bindings
                .iter()
                .find(|b| !b.exported && b.local == export.original)
        {
            return Some(import);
        }
        Some(export)
    }

    pub fn type_only(&self, s: &Symbol) -> bool {
        if !matches!(s.lang, Language::TypeScript | Language::Svelte) {
            return false;
        }
        let syntax = &self.files[&s.file].syntax;
        (matches!(
            s.kind,
            SymbolKind::Type | SymbolKind::Interface | SymbolKind::Script
        ) && syntax.type_names.contains(&s.name))
            || syntax
                .bindings
                .iter()
                .any(|b| b.exported && b.type_only && b.local == s.name)
    }

    pub fn scope(&self, s: &Symbol) -> &str {
        self.files
            .get(&s.file)
            .and_then(|f| f.scopes.get(&s.id))
            .map(String::as_str)
            .unwrap_or_default()
    }
}

// Erase only the declared name. Two identical implementations are evidence
// of a relocation only when the match is unique in both directions.
fn fingerprints(symbols: &[Symbol], files: &BTreeMap<String, String>) -> Vec<Option<[u8; 16]>> {
    let mut current = "";
    let mut starts = Vec::new();
    symbols
        .iter()
        .map(|s| {
            let text = files.get(&s.file)?;
            if current != s.file {
                current = &s.file;
                starts.clear();
                starts.push(0);
                starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
            }
            let start = *starts.get(s.span.start_line.checked_sub(1)?)?;
            let end = starts.get(s.span.end_line).copied().unwrap_or(text.len());
            let body = text.get(start..end)?.trim();
            let (before, after) = body.split_once(&s.name)?;
            let mut hasher = blake3::Hasher::new();
            hasher
                .update(before.as_bytes())
                .update(&[0])
                .update(after.as_bytes());
            Some(hasher.finalize().as_bytes()[..16].try_into().unwrap())
        })
        .collect()
}
