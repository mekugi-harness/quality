//! Look beyond resolved calls, including names that never had an edge.
use super::changes::Diff;
use super::index::{ContractKind, File};
use super::input::Input;
use super::modules::Modules;
use super::report::{Cause, Change, Evidence, Findings, Kind, Site, TextMatch};
use kagami::graph::{
    impact::Location,
    markdown::{parse_line_fragment, resolve_lexical_path},
};
use kagami::lang::evidence::Role;
use kagami::model::{BridgeRole, Language};
use kagami::walker::detect_language;
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

fn historical(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.split('/').any(|name| {
        name.starts_with("changelog") || name.starts_with("release-notes") || name == "history.md"
    })
}

fn documents(diff: &Diff<'_>, out: &mut Findings) {
    let previous: FxHashSet<_> = diff
        .old
        .graph
        .unresolved_doc_links()
        .iter()
        .map(|l| (&l.file, &l.target))
        .collect();
    for link in diff.new.graph.unresolved_doc_links() {
        if previous.contains(&(&link.file, &link.target)) || historical(&link.file) {
            continue;
        }
        let (path, fragment) = link.target.split_once('#').unwrap_or((&link.target, ""));
        let target = if path.is_empty() {
            link.file.clone()
        } else {
            resolve_lexical_path(&link.file, path)
        };
        if !diff.selected(&target) || !diff.old.known.contains(&target) {
            continue;
        }
        let mut cause = Cause {
            change: if diff.new.known.contains(&target) {
                Change::Changed
            } else {
                Change::Removed
            },
            location: Location {
                file: target.clone(),
                symbol: target.clone(),
                line: 1,
            },
            replacement: None,
        };
        let section_name = format!("{target}#{}", fragment.trim().to_ascii_lowercase());
        if let Some(section) = diff
            .removed
            .values()
            .find(|c| c.location.file == target && c.location.symbol == section_name)
        {
            cause = section.clone();
        } else if cause.change == Change::Changed {
            // A newly mistyped link is not a consequence of an unrelated
            // edit in its target file. Prove that this anchor used to fit.
            if detect_language(Path::new(&target)) == Some(Language::Markdown)
                || !parse_line_fragment(fragment).is_some_and(|(lo, hi)| {
                    lo > 0 && lo <= hi && hi <= diff.old.files[&target].lines
                })
            {
                continue;
            }
        }
        out.add(
            &cause,
            Site {
                evidence: Evidence::Verified,
                kind: Kind::Documentation,
                text_match: None,
                file: link.file.clone(),
                line: link.line,
                test: diff.new.files[&link.file].test,
                reason: format!("{}: `{}`", link.reason.replace('_', " "), link.target),
            },
        );
    }
}

#[derive(Default)]
struct Names {
    by_name: FxHashMap<String, BTreeSet<Cause>>,
    // Punctuation is significant in registration keys and recipe names.
    compound: Vec<String>,
    alternatives: FxHashSet<String>,
    contracts: BTreeMap<Cause, ContractKind>,
}

fn identifier(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$')
}

impl Names {
    fn add(&mut self, name: &str, cause: &Cause) {
        if name.is_empty() || name.starts_with('<') || name == "_" {
            return;
        }
        if !self.by_name.contains_key(name) && !name.chars().all(identifier) {
            self.compound.push(name.into());
        }
        self.by_name
            .entry(name.to_owned())
            .or_default()
            .insert(cause.clone());
    }

    fn collect(diff: &Diff<'_>, modules: &Modules<'_>) -> Self {
        let mut names = Self::default();
        let mut rust = FxHashMap::<_, Vec<_>>::default();
        for (&i, cause) in &diff.removed {
            let s = &diff.old.symbols()[i];
            if cause.change == Change::Moved {
                // The member name survived, but an old owner-qualified
                // spelling in a literal or example can still be stale.
                if cause
                    .replacement
                    .as_ref()
                    .is_some_and(|dest| dest.symbol != s.qualified_name)
                {
                    names.add(&s.qualified_name, cause);
                }
                continue;
            }
            if cause.change == Change::Unexported
                && !diff.to_head[i].is_some_and(|j| diff.new.type_only(&diff.new.symbols()[j]))
            {
                continue;
            }
            names.add(s.name.trim_end_matches('!'), cause);
            if s.lang == Language::Rust {
                rust.entry(&*s.name).or_default().push((s, cause));
            }
        }
        for (path, file) in &diff.old.files {
            for b in &file.syntax.bindings {
                if b.original == b.local || b.original == "*" {
                    continue;
                }
                let idx = if let Some(module) = &b.module {
                    modules.original(path, module, &b.original)
                } else {
                    diff.removed
                        .keys()
                        .find(|&&i| {
                            let s = &diff.old.symbols()[i];
                            s.file == *path && s.name == b.original
                        })
                        .copied()
                };
                if let Some(i) = idx
                    && let Some(cause) = diff.removed.get(&i)
                {
                    names.add(&b.local, cause);
                }
            }
            for (target, alias) in &file.aliases {
                let short = target.rsplit("::").next().unwrap_or_default();
                if let Some(possible) = rust.get(short) {
                    for (s, cause) in possible {
                        let module = s
                            .file
                            .rsplit('/')
                            .next()
                            .unwrap_or("")
                            .trim_end_matches(".rs");
                        if target.ends_with(&s.qualified_name)
                            && (possible.len() == 1
                                || target.split("::").any(|part| part == module))
                        {
                            names.add(alias, cause);
                        }
                    }
                }
            }
        }
        names.contracts(diff);
        for s in diff.new.symbols() {
            if names.by_name.contains_key(&s.name) && modules.alternative(s) {
                names.alternatives.insert(s.name.clone());
            }
        }
        names
    }

    fn contracts(&mut self, diff: &Diff<'_>) {
        let current: FxHashSet<_> = diff
            .new
            .files
            .values()
            .flat_map(|f| &f.contracts)
            .map(|c| (&c.key, c.kind, c.role))
            .collect();
        for (path, f) in &diff.old.files {
            if !diff.selected(path) {
                continue;
            }
            for c in &f.contracts {
                // A heuristic peer (e.g. an RPC string in the client)
                // neither proves ownership nor replaces a removed schema.
                if current.contains(&(&c.key, c.kind, c.role))
                    || (c.role != BridgeRole::Producer && c.kind != ContractKind::Environment)
                {
                    continue;
                }
                let cause = Cause {
                    change: Change::RemovedKey,
                    location: Location {
                        file: path.clone(),
                        line: c.line,
                        symbol: format!("{} {}", c.kind.label(), c.key),
                    },
                    replacement: None,
                };
                self.add(&c.key, &cause);
                self.contracts.insert(cause, c.kind);
            }
        }
    }

    fn scan(&self, text: &str, mut hit: impl FnMut(&str, &BTreeSet<Cause>)) {
        for part in text.split(|c| !identifier(c)).filter(|s| !s.is_empty()) {
            if let Some(causes) = self.by_name.get(part) {
                hit(part, causes);
            }
        }
        for name in &self.compound {
            if text.match_indices(name).any(|(i, word)| {
                !text[..i].ends_with(identifier) && !text[i + word.len()..].starts_with(identifier)
            }) {
                hit(name, &self.by_name[name]);
            }
        }
    }
}

struct Scanner<'a> {
    names: &'a Names,
    file: &'a File,
    path: &'a str,
}

impl Scanner<'_> {
    fn scan(&self, text: &str, line: usize, kind: Kind, out: &mut Findings) {
        self.names.scan(text, |name, causes| {
            let exact = text.trim_matches(['"', '\'', '`', ' ', '\t']) == name;
            let cited = text.contains(&format!("`{name}`"));
            // Ordinary English words in guides and config files are not
            // evidence of a reference to an arbitrary helper with that name.
            if matches!(kind, Kind::Documentation | Kind::Configuration)
                && !exact
                && !cited
                && name.chars().all(|c| c.is_lowercase())
                && !causes.iter().any(|c| c.change == Change::RemovedKey)
            {
                return;
            }
            for cause in causes {
                // A method of the same name is not a replacement registry.
                let (evidence, detail) = if self
                    .names
                    .contracts
                    .get(cause)
                    .is_some_and(|k| *k != ContractKind::WireField)
                {
                    (Evidence::Inferred, "; check the retired contract")
                } else if self.names.alternatives.contains(name) {
                    (
                        Evidence::Unresolved,
                        "; another definition still has this name",
                    )
                } else if causes.len() > 1 {
                    (
                        Evidence::Unresolved,
                        "; several removed targets have this name",
                    )
                } else {
                    (Evidence::Inferred, "; check intent")
                };
                let label = match kind {
                    Kind::Documentation if cited => "documented name",
                    Kind::Documentation => "prose mentions",
                    Kind::Registration => "registration of",
                    Kind::Configuration => "configuration or fixture references",
                    _ if exact => "literal",
                    _ => "string mentions",
                };
                out.add(
                    cause,
                    Site {
                        evidence,
                        kind,
                        text_match: Some(if exact || cited {
                            TextMatch::Exact
                        } else {
                            TextMatch::Mention
                        }),
                        file: self.path.into(),
                        line,
                        test: self.file.test,
                        reason: format!("{label} `{name}`{detail}"),
                    },
                );
            }
        });
    }

    fn literals(&self, text: &str, script: bool, out: &mut Findings) {
        for c in &self.file.contracts {
            let Some(causes) = self.names.by_name.get(&c.key) else {
                continue;
            };
            // process.env.KEY and just:recipe are not literal text. Match
            // the contract identity, not words inside the synthesized key.
            for cause in causes {
                if self.names.contracts.get(cause) != Some(&c.kind)
                    || self.file.syntax.literals.iter().any(|lit| {
                        lit.line == c.line
                            && text
                                .get(lit.start..lit.end)
                                .is_some_and(|s| s.contains(&c.key))
                    })
                {
                    continue;
                }
                out.add(
                    cause,
                    Site {
                        evidence: Evidence::Inferred,
                        kind: Kind::Reference,
                        text_match: None,
                        file: self.path.into(),
                        line: c.line,
                        test: self.file.test,
                        reason: format!("reference to retired {} `{}`", c.kind.label(), c.key),
                    },
                );
            }
        }
        for literal in &self.file.syntax.literals {
            let kind = match &literal.role {
                Role::WireAlias | Role::Alias | Role::Compatibility | Role::NegativeAssertion => {
                    continue;
                }
                Role::Registration | Role::WireField => Kind::Registration,
                // The edge comparison checks namespace imports, including
                // shadowing and surviving bindings to unrelated modules.
                Role::ImportedLookup(_) => continue,
                Role::Lookup(obj)
                    if self
                        .file
                        .syntax
                        .bindings
                        .iter()
                        .any(|b| b.original == "*" && b.local == *obj) =>
                {
                    continue;
                }
                _ => Kind::StringReference,
            };
            let Some(slice) = text.get(literal.start..literal.end) else {
                out.gaps
                    .insert(format!("{}: stale literal range", self.path));
                continue;
            };
            if script
                && slice.contains('\\')
                && !slice.contains('\n')
                && let Some(value) = kagami::lang::ts_js::static_literal(slice)
            {
                self.scan(&value, literal.line, kind, out);
                continue;
            }
            for (i, line) in slice.lines().enumerate() {
                self.scan(line, literal.line + i, kind, out);
            }
        }
    }
}

pub(super) fn compare(diff: &Diff<'_>, input: &Input, modules: &Modules<'_>, out: &mut Findings) {
    documents(diff, out);
    let names = Names::collect(diff, modules);
    if names.by_name.is_empty() {
        return;
    }
    for (path, file) in &diff.new.files {
        let text = &input.text[path];
        if file.syntax.recovery_line.is_some() {
            let mut relevant = false;
            if file.syntax.errors.is_empty() {
                names.scan(text, |_, _| relevant = true);
            } else {
                for &(start, end) in &file.syntax.errors {
                    names.scan(text.get(start..end).unwrap_or(text), |_, _| relevant = true);
                }
            }
            if relevant {
                out.gaps
                    .insert(format!("{path}: syntax recovery near a retired name"));
            }
        }
        let scan = Scanner {
            names: &names,
            file,
            path,
        };
        let lang = detect_language(Path::new(path));
        if matches!(lang, Some(Language::Markdown | Language::JsonSchema) | None) {
            if historical(path) || path == ".kagami.toml" || path == input.allowlist() {
                continue;
            }
            let kind = if lang == Some(Language::Markdown) {
                Kind::Documentation
            } else {
                Kind::Configuration
            };
            for (i, line) in text.lines().enumerate() {
                scan.scan(line, i + 1, kind, out);
            }
        } else {
            scan.literals(text, lang.is_some_and(super::index::script), out);
        }
    }
}
