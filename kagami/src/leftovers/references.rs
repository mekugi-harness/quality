//! Check former consumers against current bindings. An unresolved name
//! alone does not prove that the removed definition was its target.
use super::changes::Diff;
use super::index::{File, Reference, script};
use super::input::Input;
use super::modules::Modules;
use super::report::{Cause, Change, Evidence, Findings, Kind, Site};
use kagami::lang::evidence::Role;
use kagami::model::{Confidence, EdgeKind, Language, Symbol, SymbolKind, Visibility};
use rustc_hash::FxHashSet;

fn same_name(r: &Reference<'_>, s: &Symbol) -> bool {
    r.name == s.name || r.name == s.qualified_name
}

fn on_owner(owner: &Symbol, line: usize) -> bool {
    owner.span.start_line == 0 || (owner.span.start_line..=owner.span.end_line).contains(&line)
}

fn spelling(name: &str) -> &str {
    if name == "<default>" { "default" } else { name }
}

fn lookup<'a>(file: &'a File, text: &str, r: &Reference<'_>) -> Option<&'a str> {
    file.syntax.literals.iter().find_map(|lit| {
        if lit.line != r.line {
            return None;
        }
        let label = match &lit.role {
            Role::Lookup(name)
                if file.syntax.bindings.iter().any(|b| {
                    b.original == "*" && b.local == *name && b.module.as_deref() == r.qualifier
                }) =>
            {
                name.as_str()
            }
            Role::ImportedLookup(module) if Some(module.as_str()) == r.qualifier => {
                "(await import(…))"
            }
            _ => return None,
        };
        (kagami::lang::ts_js::static_literal(text.get(lit.start..lit.end)?)? == spelling(r.name))
            .then_some(label)
    })
}

fn relationship(s: &Symbol, kind: EdgeKind) -> &'static str {
    match kind {
        EdgeKind::VariantConstruct => "construction",
        EdgeKind::TypeRef if s.kind == SymbolKind::Variant => "pattern",
        EdgeKind::FieldRead => "field read",
        EdgeKind::TypeRef => "type reference",
        EdgeKind::RecipeDep => "recipe dependency",
        EdgeKind::Imports => "import",
        _ => "reference",
    }
}

pub(super) fn compare(diff: &Diff<'_>, input: &Input, modules: &Modules<'_>, out: &mut Findings) {
    if diff.removed.is_empty() {
        return;
    }
    let before = diff.old.symbols();
    let after = diff.new.symbols();
    let names: FxHashSet<_> = diff
        .removed
        .keys()
        .map(|&i| before[i].name.as_str())
        .collect();
    let alias_files: FxHashSet<_> = diff
        .new
        .files
        .iter()
        .filter(|(_, file)| !file.aliases.is_empty())
        .map(|(path, _)| path.as_str())
        .collect();
    let mut bound = FxHashSet::default();
    let mut retained = FxHashSet::default();
    for edge in diff.new.graph.reference_sites() {
        let owner = &after[edge.from as usize];
        if edge.kind == EdgeKind::Calls
            && edge.confidence != Confidence::Heuristic
            && alias_files.contains(edge.file)
        {
            // A surviving local spelling may now resolve to a replacement
            // with an entirely different declared name.
            bound.extend(edge.aliases().map(|name| (edge.file, edge.line, name)));
        }
        for &idx in edge.targets {
            let dest = &after[idx as usize];
            if !names.contains(dest.name.as_str()) {
                continue;
            }
            if script(dest.lang) && dest.file != owner.file && dest.visibility != Visibility::Public
            {
                continue;
            }
            if edge.confidence != Confidence::Heuristic {
                bound.insert((edge.file, edge.line, dest.name.as_str()));
            } else if let Some(i) = diff.to_base[idx as usize]
                && diff.removed.get(&i).is_some_and(|c| {
                    c.change == Change::Unexported
                        || c.change == Change::Moved
                            && dest.qualified_name == before[i].qualified_name
                })
            {
                // A visibility change or a file move can leave the same
                // receiver candidate in scope. A formerly resolved caller
                // that now only guesses the target is still worth checking.
                retained.insert((i, edge.file, edge.line, edge.kind));
            }
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut missing = |cause: &Cause,
                       file: &str,
                       line,
                       test,
                       kind,
                       evidence,
                       reason: String,
                       out: &mut Findings| {
        if seen.insert((cause.location.clone(), file.to_owned(), line)) {
            out.add(
                cause,
                Site {
                    evidence,
                    kind,
                    text_match: None,
                    file: file.into(),
                    line,
                    test,
                    reason,
                },
            );
        }
    };
    // Check current bindings even when a function was rewritten, or an
    // unused static import has no call edge. Raw namespace references are
    // extracted only for unshadowed receivers. A line can use *both* the
    // removed export and an unrelated one with the same name.
    for (path, file) in &diff.new.files {
        if !kagami::walker::detect_language(std::path::Path::new(path)).is_some_and(script)
            || file.syntax.recovery_line.is_some()
        {
            continue;
        }
        for r in file.references_from(0) {
            let Some(module) = r.qualifier else {
                continue;
            };
            if !names.contains(r.name) {
                continue;
            }
            let Some(i) = modules.original(path, module, r.name) else {
                continue;
            };
            let Some(cause) = diff.removed.get(&i) else {
                continue;
            };
            let mut bindings = file.syntax.bindings.iter().filter(|b| {
                b.module.as_deref() == Some(module) && (b.original == "*" || b.original == r.name)
            });
            let runtime = !diff.old.type_only(&before[i])
                && if r.kind == EdgeKind::TypeRef {
                    // A type query like `typeof C` needs the value declaration
                    // even if C was brought in with an erased import.
                    bindings.any(|b| {
                        file.syntax.type_queries.iter().any(|(line, operand)| {
                            *line == r.line
                                && (*operand == b.local
                                    || b.original == "*"
                                        && *operand == format!("{}.{}", b.local, r.name))
                        })
                    })
                } else {
                    !bindings.any(|b| b.line == r.line && b.exported && b.type_only)
                };
            if r.kind == EdgeKind::Calls
                && file.syntax.optional_reads.iter().any(|(line, source, member)| {
                    *line == r.line && source == module && member == r.name
                })
                // Optional access cannot rescue a missing module.
                && diff.new.graph.script_module(path, module).is_some()
            {
                continue;
            }
            let Some(problem) = modules.missing(path, module, r.name, runtime, out) else {
                continue;
            };
            let (kind, evidence, reason) = if r.kind == EdgeKind::Imports {
                (
                    Kind::Reference,
                    Evidence::Unresolved,
                    format!(
                        "dynamic import of `{module}`; check whether the loader needs `{}`",
                        spelling(r.name)
                    ),
                )
            } else if let Some(object) = lookup(file, &input.text[path], &r) {
                (
                    Kind::StringReference,
                    Evidence::Verified,
                    format!("`{object}[\"{}\"]` · {problem}", spelling(r.name)),
                )
            } else {
                (
                    Kind::Reference,
                    Evidence::Verified,
                    format!("{problem} `{}` from `{module}`", spelling(r.name)),
                )
            };
            missing(cause, path, r.line, file.test, kind, evidence, reason, out);
        }
        for binding in &file.syntax.bindings {
            let Some(module) = binding.module.as_deref() else {
                continue;
            };
            if !names.contains(binding.original.as_str()) {
                continue;
            }
            let Some(cause) = modules
                .original(path, module, &binding.original)
                .and_then(|i| diff.removed.get(&i))
            else {
                continue;
            };
            let Some(problem) = modules.missing(path, module, &binding.original, false, out) else {
                continue;
            };
            let kind = if binding.exported {
                "re-export"
            } else {
                "import"
            };
            missing(
                cause,
                path,
                binding.line,
                file.test,
                Kind::Reference,
                Evidence::Verified,
                if binding.original == "<default>" {
                    format!("default {kind} from `{module}` · {problem}")
                } else {
                    format!(
                        "named {kind} of `{}` from `{module}` · {problem}",
                        binding.original
                    )
                },
                out,
            );
        }
    }
    for edge in diff.old.graph.reference_sites() {
        let &[target] = edge.targets else { continue };
        let i = target as usize;
        let Some(cause) = diff.removed.get(&i) else {
            continue;
        };
        let s = &before[i];
        let prior = &before[edge.from as usize];
        if prior.lang == Language::Markdown
            || s.lang == Language::Markdown
            || edge.bridge.is_some()
            || edge.kind == EdgeKind::AssertionLink
            || edge.file != prior.file
        {
            continue;
        }
        let Some(owner) = diff.to_head[edge.from as usize].map(|j| &after[j]) else {
            continue;
        };
        let Some(file) = diff.new.files.get(&owner.file) else {
            continue;
        };
        let base = &diff.old.files[&prior.file];
        let same = base.hash == file.hash;
        let refs: Vec<_> = base
            .references_from(edge.line)
            .take_while(|r| r.line == edge.line)
            .filter(|r| {
                r.kind == edge.kind
                    && (same_name(r, s) || edge.aliases().any(|name| name == r.name))
            })
            .collect();
        if refs.is_empty() {
            continue;
        }
        let start = if same {
            edge.line
        } else {
            owner.span.start_line
        };
        for r in file.references_from(start) {
            if same && r.line != edge.line || !same && !on_owner(owner, r.line) {
                break;
            }
            if !refs
                .iter()
                .any(|was| was.name == r.name && was.kind == r.kind && was.qualifier == r.qualifier)
                || bound.contains(&(
                    &*owner.file,
                    r.line,
                    if same_name(&r, s) { &s.name } else { r.name },
                ))
                || edge.confidence == Confidence::Heuristic
                    && retained.contains(&(i, &*owner.file, r.line, edge.kind))
            {
                continue;
            }
            if script(s.lang)
                && r.qualifier
                    .is_some_and(|q| modules.original(&owner.file, q, &s.name) == Some(i))
            {
                continue;
            }
            let mut evidence = Evidence::Inferred;
            let mut reason = format!(
                "{} in `{}` lost its former target",
                relationship(s, edge.kind),
                owner.qualified_name
            );
            if edge.confidence == Confidence::Heuristic {
                evidence = Evidence::Unresolved;
                reason = format!(
                    "possible former target in `{}`; check receiver",
                    owner.qualified_name
                );
            }
            missing(
                cause,
                &owner.file,
                r.line,
                owner.is_test,
                Kind::Reference,
                evidence,
                reason,
                out,
            );
        }
    }
}
