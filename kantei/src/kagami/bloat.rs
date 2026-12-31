//! Review candidates need an origin. Offline evidence deliberately also
//! includes pairs that existed before a comment-only edit.
use super::{
    DeadSymbol, IrFunc, KagamiDiffScope, KagamiIndex, KagamiPreflight, MAX_PARSE_TIMEOUT_MICROS,
    SimilarPair, Span, UnchangedDeadOutcome, read_git_blobs_batch, run_with_cancel_timeout,
};
use crate::types::BloatCandidate;
use kagami::ir::IrNode;
use kagami::ir::normalize::normalize_func;
use kagami::ir::similar::PreparedBody;
use kagami::lang::{ParseControl, extract_file_with_options};
use kagami::walker::detect_language;
use std::collections::{HashMap, HashSet};
use std::path::Path;

fn candidate(
    source: &str,
    kind: &str,
    file: &str,
    span: Span,
    rationale: String,
) -> BloatCandidate {
    BloatCandidate {
        id: String::new(),
        source: source.to_owned(),
        kind: kind.to_owned(),
        file: file.to_owned(),
        lines: [span.start_line, span.end_line],
        estimated_loc_saved: span.end_line.saturating_sub(span.start_line) + 1,
        rationale,
    }
}

fn dead(symbol: &DeadSymbol) -> BloatCandidate {
    candidate(
        "kagami_dead",
        "dead_branch",
        &symbol.file,
        symbol.span,
        format!(
            "{} is newly dead in the pinned graph ({}).",
            symbol.symbol, symbol.reason
        ),
    )
}

// The full review needs bodies only for the bounded evidence pairs.
// Names of the other functions distinguish renames from additional copies.
#[derive(Clone, Debug, Default)]
pub(super) struct MatchedFile {
    names: HashSet<String>,
    selected: HashMap<String, (Span, IrNode)>,
}

pub(super) fn matched_functions(
    scope: &KagamiDiffScope,
    pairs: &[SimilarPair],
    functions: Vec<IrFunc>,
) -> HashMap<String, MatchedFile> {
    let spans: HashSet<_> = pairs
        .iter()
        .filter(|p| scope.base_path(&p.file_a).is_some() && scope.base_path(&p.file_b).is_some())
        .flat_map(|p| {
            [
                (&p.file_a, &p.symbol_a, p.span_a),
                (&p.file_b, &p.symbol_b, p.span_b),
            ]
        })
        .collect();
    if spans.is_empty() {
        return HashMap::new();
    }
    let mut files: HashMap<_, MatchedFile> = spans
        .iter()
        .map(|(file, _, _)| ((*file).clone(), MatchedFile::default()))
        .collect();
    for f in functions {
        if let Some(file) = files.get_mut(&f.file) {
            if file.names.contains(&f.name) {
                // Repeated names cannot identify a unique declaration.
                file.selected.remove(&f.name);
            } else if spans.contains(&(&f.file, &f.name, f.span)) {
                let body = normalize_func(&f, Default::default());
                file.selected.insert(f.name.clone(), (f.span, body));
            }
            file.names.insert(f.name);
        }
    }
    files
}

enum History {
    Added,
    Existing { body: PreparedBody, rewritten: bool },
}

type PriorFile = HashMap<String, History>;

impl MatchedFile {
    fn predecessors(self, functions: Vec<IrFunc>) -> PriorFile {
        let mut named = HashMap::new();
        let mut removed = HashMap::new();
        for f in functions {
            if self.selected.contains_key(&f.name) {
                let body = normalize_func(&f, Default::default());
                named
                    .entry(f.name)
                    .and_modify(|entry| *entry = None)
                    .or_insert(Some(body));
            } else if !self.names.contains(&f.name) {
                *removed
                    .entry(normalize_func(&f, Default::default()))
                    .or_insert(0usize) += 1;
            }
        }

        // A surviving name reserves its predecessor. Each remaining body
        // explains one rename, in source order, regardless of pair order.
        let mut selected: Vec<_> = self.selected.into_iter().collect();
        selected.sort_by(|(a, (x, _)), (b, (y, _))| {
            (x.start_line, x.end_line, a).cmp(&(y.start_line, y.end_line, b))
        });
        let mut prior = HashMap::new();
        for (name, (_, head)) in selected {
            let history = match named.remove(&name) {
                Some(None) => continue, // ambiguous at base
                Some(Some(body)) => History::Existing {
                    rewritten: body != head,
                    body: PreparedBody::from_normalized(body),
                },
                None => match removed.get_mut(&head) {
                    Some(count) if *count > 0 => {
                        *count -= 1;
                        History::Existing {
                            body: PreparedBody::from_normalized(head),
                            rewritten: false,
                        }
                    }
                    _ => History::Added,
                },
            };
            prior.insert(name, history);
        }
        prior
    }
}

impl KagamiIndex {
    pub fn bloat_candidates(
        &self,
        scope: &KagamiDiffScope,
        evidence: &mut KagamiPreflight,
    ) -> Vec<BloatCandidate> {
        let mut rows = Vec::new();
        if let Some(found) = &evidence.dead {
            rows.extend(found.report.symbols.iter().map(dead));
        }
        if let UnchangedDeadOutcome::Report(report) = &evidence.unchanged_dead {
            for item in &report.symbols {
                let mut row = dead(&item.dead);
                if let Some(caller) = item.former_callers_in_diff.first() {
                    row.rationale.push_str(&format!(
                        " Former caller: {} at base {}:{}.",
                        caller.symbol, caller.file, caller.base_line
                    ));
                }
                rows.push(row);
            }
        }
        let Some(found) = &mut evidence.similar else {
            return rows;
        };
        let matched = std::mem::take(&mut found.matched);
        let base = self.prior_functions(scope, matched).unwrap_or_else(|err| {
            evidence.diagnostic.message.push_str(&format!("; {err}"));
            evidence.diagnostic.status = "error".to_owned();
            HashMap::new()
        });
        let previous = |file: &str, name: &str| match scope.base_path(file) {
            Some(path) => base.get(path)?.get(name),
            None => Some(&History::Added),
        };
        let mut reported = HashSet::new();
        for pair in &found.pairs {
            let a = (&pair.file_a, &pair.symbol_a, pair.span_a);
            let b = (&pair.file_b, &pair.symbol_b, pair.span_b);
            let touched = |file: &str, span: Span| {
                scope
                    .changed_lines_by_file
                    .get(file)
                    .is_some_and(|lines| lines.overlaps_span(span.start_line, span.end_line))
            };
            let mut origin = if touched(a.0, a.2) { a } else { b };
            match (previous(a.0, a.1), previous(b.0, b.1)) {
                (Some(History::Added), Some(History::Added)) => {}
                (Some(History::Added), _) => origin = a,
                (_, Some(History::Added)) => origin = b,
                (
                    Some(History::Existing {
                        body: x,
                        rewritten: changed_a,
                    }),
                    Some(History::Existing {
                        body: y,
                        rewritten: changed_b,
                    }),
                ) => {
                    if (!changed_a && !changed_b)
                        || x.similarity(y) >= self.inner.options.min_similarity
                    {
                        continue;
                    }
                    // A comment-only change does not introduce the duplicate.
                    if changed_a != changed_b {
                        origin = if *changed_a { a } else { b };
                    }
                }
                _ => continue, // missing or ambiguous evidence
            }
            if !touched(origin.0, origin.2) || !reported.insert((origin.0, origin.2)) {
                continue;
            }
            let other = if origin == a { b } else { a };
            rows.push(candidate(
                "kagami_similar",
                "duplicate_helper",
                origin.0,
                origin.2,
                format!(
                    "{} matches {} at {}:{} ({:.0}% structural similarity).",
                    origin.1,
                    other.1,
                    other.0,
                    other.2.start_line,
                    pair.score * 100.0
                ),
            ));
        }
        rows
    }

    // The compact graph intentionally drops parser IR. Compare only the
    // bounded set of surviving head pairs, never a second repo-wide scan.
    fn prior_functions(
        &self,
        scope: &KagamiDiffScope,
        matched: HashMap<String, MatchedFile>,
    ) -> Result<HashMap<String, PriorFile>, String> {
        let mut files: HashMap<_, _> = matched
            .into_iter()
            .filter_map(|(file, head)| Some((scope.base_path(&file)?.to_owned(), head)))
            .collect();
        if files.is_empty() {
            return Ok(HashMap::new());
        }
        run_with_cancel_timeout(self.inner.timeout, |cancel| {
            let mut prior = HashMap::new();
            let specs: Vec<_> = files
                .keys()
                .map(String::as_str)
                .filter(|path| !path.contains('\n'))
                .map(|path| format!("{}:{path}", self.inner.base_sha))
                .collect();
            let blobs = read_git_blobs_batch(&self.inner.repo, &specs, cancel)?;
            for (spec, data) in blobs {
                let file = &spec[self.inner.base_sha.len() + 1..];
                let (Some(lang), Ok(src)) =
                    (detect_language(Path::new(file)), std::str::from_utf8(&data))
                else {
                    continue;
                };
                let control = ParseControl {
                    cancel: Some(cancel.flag()),
                    parse_timeout_micros: Some(MAX_PARSE_TIMEOUT_MICROS),
                };
                if let Ok(ext) = extract_file_with_options(
                    file,
                    lang,
                    src,
                    String::new(),
                    &Default::default(),
                    control,
                ) && let Some(head) = files.remove(file)
                {
                    prior.insert(file.to_owned(), head.predecessors(ext.ir_funcs));
                }
            }
            Ok(prior)
        })
        .map_err(|err| err.into_message("compare base functions"))
    }
}
