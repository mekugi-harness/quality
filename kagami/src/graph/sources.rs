//! One virtual path namespace for parsed and pre-extracted inputs.
use super::{CodeGraph, FieldGroups, SourceBuildOptions, SourceIndex};
use crate::cache::{QuerySnapshot, SiteIndex};
use crate::config::normalize_rel_path;
use crate::graph::markdown::PathExistence;
use crate::graph::rust_index::discover_cargo_crates_from_manifests;
use crate::lang::{ParseControl, site::Binding};
use crate::model::{Confidence, EdgeKind, FileExtract, Symbol, UnresolvedDocLink};
use anyhow::Result;
use std::collections::{HashMap, HashSet};

pub(super) struct VirtualTree {
    manifests: HashMap<String, String>,
    text: HashMap<String, String>,
    paths: HashSet<String>,
    files: HashSet<String>,
}

impl VirtualTree {
    pub(super) fn new(opts: &SourceBuildOptions<'_>, sources: usize) -> Self {
        let count = sources + opts.cargo_manifests.len() + opts.known_paths.map_or(0, HashSet::len);
        let mut tree = Self {
            manifests: HashMap::with_capacity(opts.cargo_manifests.len()),
            text: HashMap::new(),
            paths: HashSet::with_capacity(count),
            files: HashSet::with_capacity(count),
        };
        for (rel, content) in &opts.cargo_manifests {
            let rel = normalize_rel_path(rel);
            tree.insert_path(&rel);
            tree.manifests.insert(rel, content.clone());
        }
        if let Some(known) = opts.known_paths {
            for path in known {
                tree.insert_path(&normalize_rel_path(path));
            }
        }
        tree
    }

    fn insert_path(&mut self, rel: &str) {
        let path = rel.trim_end_matches('/');
        if path.is_empty() {
            return;
        }
        if !rel.ends_with('/') {
            self.files.insert(path.to_owned());
        }
        self.paths.insert(path.to_owned());
        let mut parent = path;
        while let Some((dir, _)) = parent.rsplit_once('/') {
            if !self.paths.insert(dir.to_owned()) {
                break;
            }
            parent = dir;
        }
    }

    pub(super) fn insert(&mut self, rel: &str, bytes: &[u8]) {
        self.insert_path(rel);
        let name = rel.rsplit('/').next().unwrap_or_default();
        let table = match name {
            "Cargo.toml" => &mut self.manifests,
            "go.mod" => &mut self.text,
            _ if name.ends_with(".json") || name.ends_with(".jsonc") => &mut self.text,
            _ => return,
        };
        if !table.contains_key(rel)
            && let Ok(text) = std::str::from_utf8(bytes)
        {
            table.insert(rel.to_string(), text.to_string());
        }
    }

    pub(super) fn resolve(
        self,
        extracts: Vec<FileExtract>,
        roots: Option<&globset::GlobSet>,
        control: ParseControl<'_>,
        groups: Option<&mut FieldGroups>,
        sites: Option<&mut SiteIndex>,
    ) -> Result<SourceIndex> {
        let crates = discover_cargo_crates_from_manifests(&self.manifests, &extracts);
        let mut index = CodeGraph::from_extracts_internal(
            extracts,
            crates,
            PathExistence::Virtual {
                paths: &self.paths,
                files: &self.files,
                text_files: &self.text,
            },
            roots,
            control,
            groups,
            sites,
        )?;
        index.cargo = self.manifests;
        Ok(index)
    }
}

/// One source site. Targets are indices into [QuerySnapshot::symbols].
/// A multi-target read is ambiguous, not several independent bindings.
pub struct ReferenceSite<'a> {
    pub from: u32,
    pub targets: &'a [u32],
    pub file: &'a str,
    pub line: usize,
    pub kind: EdgeKind,
    pub confidence: Confidence,
    pub bridge: Option<&'a str>,
    sites: &'a SiteIndex,
    edge: u32,
}

impl<'a> ReferenceSite<'a> {
    /// Local Rust spellings recorded when resolving this call site.
    pub fn aliases(&self) -> impl Iterator<Item = &'a str> {
        self.sites
            .bindings(self.edge, self.line as u32)
            .iter()
            .filter_map(|binding| match binding {
                Binding::Local { alias, .. } => alias.as_deref(),
                Binding::Module(_) => None,
            })
    }
}

impl QuerySnapshot {
    /// Resolve already parsed, repo-relative inputs without a checkout.
    /// Supply Cargo.toml, go.mod and JSON configuration as auxiliary text.
    /// Parse timeouts apply during extraction, not resolution.
    pub fn from_indexed_sources<'a>(
        mut extracts: Vec<FileExtract>,
        auxiliary: impl IntoIterator<Item = (&'a str, &'a str)>,
        opts: &SourceBuildOptions<'_>,
    ) -> Result<Self> {
        let mut tree = VirtualTree::new(opts, extracts.len());
        for (path, content) in auxiliary {
            tree.insert(path, content.as_bytes());
        }
        for ext in &extracts {
            tree.insert_path(&ext.file);
        }
        if let Some(ignores) = opts.extra_ignores {
            extracts.retain(|e| !ignores.is_match(&e.file));
        }
        extracts.sort_by(|a, b| a.file.cmp(&b.file));
        let mut groups = FieldGroups::default();
        let mut sites = SiteIndex {
            script_modules: Some(HashMap::new()),
            ..Default::default()
        };
        let mut graph = tree
            .resolve(
                extracts,
                opts.markdown.build_roots_globset()?.as_ref(),
                ParseControl {
                    cancel: opts.cancel,
                    parse_timeout_micros: None,
                },
                Some(&mut groups),
                Some(&mut sites),
            )?
            .graph;
        if let Some(test_paths) = opts.test_paths {
            graph.apply_test_paths(test_paths);
            for call in &mut sites.unresolved {
                call.test |= test_paths.is_match(&call.file);
            }
        }
        let snapshot = graph
            .snapshot([0; 32])
            .ok_or_else(|| anyhow::anyhow!("unindexed graph endpoint"))?;
        Ok(Self::new(snapshot, groups.targets, groups.reads, sites))
    }

    pub fn symbols(&self) -> &[Symbol] {
        &self.graph.symbols
    }

    /// Module selected for a normalized TypeScript or JavaScript import
    /// (including tsconfig paths) in a snapshot from indexed sources.
    pub fn script_module(&self, file: &str, qualifier: &str) -> Option<&str> {
        Some(
            self.sites
                .script_modules
                .as_ref()?
                .get(file)?
                .get(qualifier)?,
        )
    }

    pub fn unresolved_doc_links(&self) -> &[UnresolvedDocLink] {
        &self.graph.unresolved_doc_links
    }

    pub fn reference_sites(&self) -> impl Iterator<Item = ReferenceSite<'_>> {
        let graph = &self.graph;
        // Repeats are sorted by edge. Advance one cursor for a full scan
        // instead of doing a binary search per edge.
        let mut repeats = self.sites.repeats.as_slice();
        graph.edges.iter().enumerate().flat_map(move |(i, edge)| {
            let targets = if (edge.to as usize) < graph.symbols.len() {
                std::slice::from_ref(&edge.to)
            } else {
                &self.field_groups[edge.to as usize - graph.symbols.len()]
            };
            let count = repeats
                .iter()
                .take_while(|(e, _, _)| *e as usize == i)
                .count();
            let (extra, rest) = repeats.split_at(count);
            repeats = rest;
            self.uses_at(i, extra)
                .map(move |(line, confidence, bridge)| ReferenceSite {
                    from: edge.from,
                    targets,
                    sites: &self.sites,
                    edge: i as u32,
                    file: &graph.files[edge.file_idx as usize],
                    line: line as usize,
                    kind: edge.kind,
                    confidence,
                    bridge,
                })
        })
    }
}
