use anyhow::Result;
use kagami::graph::impact::Location;
use kagami::model::Symbol;
use kagami::output::Format;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Evidence {
    Verified,
    Inferred,
    Unresolved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    Removed,
    Renamed,
    Moved,
    Unexported,
    RemovedKey,
    Disconnected,
    Added,
    Changed,
}

impl Change {
    fn label(self) -> &'static str {
        match self {
            Self::Removed => "Removed",
            Self::Renamed => "Renamed",
            Self::Moved => "Moved",
            Self::Unexported => "Stopped exporting",
            Self::RemovedKey => "Retired key",
            Self::Disconnected => "Lost production path from",
            Self::Added => "Added",
            Self::Changed => "Changed",
        }
    }

    pub fn side(self) -> &'static str {
        if matches!(self, Self::Added | Self::Changed) {
            "head"
        } else {
            "base"
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Cause {
    pub change: Change,
    #[serde(flatten)]
    pub location: Location,
    pub replacement: Option<Location>,
}

impl Cause {
    pub(super) fn new(change: Change, subject: &Symbol) -> Self {
        Self {
            change,
            location: subject.into(),
            replacement: None,
        }
    }

    pub fn label(&self) -> String {
        let Self {
            change,
            location: loc,
            replacement,
        } = self;
        let mut label = format!(
            "{} `{}` · `{}:{}` ({})",
            change.label(),
            loc.symbol,
            loc.file,
            loc.line,
            change.side()
        );
        if let Some(dest) = replacement {
            write!(
                label,
                " → `{}` at `{}:{}`",
                dest.symbol, dest.file, dest.line
            )
            .unwrap();
        }
        label
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Reference,
    StringReference,
    Documentation,
    Configuration,
    Registration,
    Unreachable,
    Cycle,
    Branch,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TextMatch {
    Exact,
    Mention,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Site {
    pub evidence: Evidence,
    pub kind: Kind,
    pub test: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_match: Option<TextMatch>,
    pub file: String,
    pub line: usize,
    pub reason: String,
}

#[derive(Default)]
pub(super) struct Findings {
    pub gaps: BTreeSet<String>,
    items: BTreeMap<Cause, BTreeSet<Site>>,
}

impl Findings {
    pub fn add(&mut self, cause: &Cause, site: Site) {
        let sites = self.items.entry(cause.clone()).or_default();
        // Link resolution runs first. Its own URL is not a second,
        // independent prose mention of the same removed heading.
        if site.kind == Kind::Documentation
            && site.evidence != Evidence::Verified
            && sites
                .iter()
                .take_while(|s| s.evidence == Evidence::Verified)
                .any(|s| s.file == site.file && s.line == site.line && s.kind == site.kind)
        {
            return;
        }
        sites.insert(site);
    }

    pub fn finish(self, base: String, head: String, paths: Vec<String>) -> Report {
        let mut groups: Vec<_> = self
            .items
            .into_iter()
            .map(|(cause, sites)| Group {
                cause,
                sites: sites.into_iter().collect(),
            })
            .collect();
        groups.sort_by_key(|g| (g.sites[0].evidence, g.sites[0].kind));
        Report {
            base,
            head,
            paths,
            coverage: if self.gaps.is_empty() {
                Coverage::Complete
            } else {
                Coverage::Partial
            },
            gaps: self.gaps,
            groups,
            excluded_nonregular: 0,
        }
    }
}

#[derive(Serialize)]
pub struct Group {
    pub cause: Cause,
    pub sites: Vec<Site>,
}

impl Group {
    // Keep every location, but don't repeat the same advice for each
    // mention of a common word. Limits still count sites, not bullets.
    pub fn rows(&self, budget: usize) -> impl Iterator<Item = String> {
        self.sites[..budget]
            .chunk_by(|a, b| {
                a.text_match.is_some()
                    && a.evidence == b.evidence
                    && a.kind == b.kind
                    && a.test == b.test
                    && a.reason == b.reason
            })
            .flat_map(|run| run.chunks(6))
            .map(|sites| {
                let first = &sites[0];
                let mut places = format!("`{}:{}`", first.file, first.line);
                for site in &sites[1..] {
                    write!(places, ", `{}:{}`", site.file, site.line).unwrap();
                }
                format!(
                    "- {:?}{} · {places} · {}",
                    first.evidence,
                    if first.test { " test" } else { "" },
                    first.reason
                )
            })
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Coverage {
    Complete,
    Partial,
    Unavailable,
}

#[derive(Serialize)]
pub struct Report {
    pub base: String,
    pub head: String,
    pub paths: Vec<String>,
    pub coverage: Coverage,
    pub gaps: BTreeSet<String>,
    pub groups: Vec<Group>,
    pub excluded_nonregular: usize,
}

impl Report {
    // Reserve space for distinct causes before spending the whole budget
    // on e.g. 150 occurrences of one retired key. More reliable evidence
    // goes first, including when an earlier group has ambiguous sites.
    pub(crate) fn budgets(&self, limit: usize) -> Vec<usize> {
        if limit == 0 {
            return self.groups.iter().map(|g| g.sites.len()).collect();
        }
        let mut rows = vec![0; self.groups.len()];
        let mut left = limit;
        for evidence in [Evidence::Verified, Evidence::Inferred, Evidence::Unresolved] {
            let mut active: Vec<_> = self
                .groups
                .iter()
                .enumerate()
                .filter(|(i, g)| evidence != Evidence::Unresolved || g.sites.len() - rows[*i] <= 2)
                .collect();
            while left != 0 && !active.is_empty() {
                active.retain(|&(i, group)| {
                    if left != 0
                        && group
                            .sites
                            .get(rows[i])
                            .is_some_and(|s| s.evidence == evidence)
                    {
                        rows[i] += 1;
                        left -= 1;
                        true
                    } else {
                        false
                    }
                });
            }
        }
        rows
    }

    pub fn render(&self, fmt: Format, limit: usize, args: &[std::ffi::OsString]) -> Result<String> {
        if fmt == Format::Json {
            return Ok(serde_json::to_string_pretty(self)?);
        }
        let total: usize = self.groups.iter().map(|g| g.sites.len()).sum();
        let ambiguous = self
            .groups
            .iter()
            .flat_map(|g| &g.sites)
            .filter(|s| s.evidence == Evidence::Unresolved)
            .count();
        let count = total - ambiguous;
        let mut out = format!(
            "## Leftovers · {:?} · `{}` → `{}`\n",
            self.coverage,
            self.base.get(..12).unwrap_or(&self.base),
            self.head.get(..12).unwrap_or(&self.head)
        );
        if self.coverage != Coverage::Unavailable {
            write!(
                out,
                "**{count}** site{} to inspect",
                if count == 1 { "" } else { "s" }
            )?;
            if ambiguous != 0 {
                write!(
                    out,
                    " · {ambiguous} unresolved match{}",
                    if ambiguous == 1 { "" } else { "es" }
                )?;
            }
            writeln!(out)?;
        }
        if self.excluded_nonregular != 0 {
            writeln!(
                out,
                "Excluded from regular source files: {} symlinks or Git links.",
                self.excluded_nonregular
            )?;
        }
        if !self.paths.is_empty() {
            writeln!(
                out,
                "Causes in `{}`; consequences checked across the checkout.",
                self.paths.join("`, `")
            )?;
        }
        let gap_limit = if limit == 0 { usize::MAX } else { 3 };
        for gap in self.gaps.iter().take(gap_limit) {
            writeln!(out, "- {gap}")?;
        }
        if self.gaps.len() > gap_limit {
            writeln!(out, "- {} more coverage gaps", self.gaps.len() - gap_limit)?;
        }
        if !self.gaps.is_empty() {
            writeln!(out, "Missing evidence can change the result.")?;
        }
        let mut shown = 0;
        let mut folded = vec![];
        for (group, budget) in self.groups.iter().zip(self.budgets(limit)) {
            let split = group
                .sites
                .partition_point(|s| s.evidence != Evidence::Unresolved);
            let uncertain = group.sites.len() - split;
            if limit != 0 && uncertain > 2 {
                // Never let several thousand collisions on a name like
                // "id" displace former callers or distinct string evidence.
                folded.push((uncertain, group.cause.location.symbol.as_str()));
            }
            if budget == 0 {
                continue;
            }
            writeln!(out, "\n### {}", group.cause.label())?;
            let supported = &group.sites[..split];
            let strings = supported
                .iter()
                .filter(|s| s.kind == Kind::StringReference)
                .count();
            if strings > 0 {
                writeln!(
                    out,
                    "{strings} leftover string reference{}",
                    if strings == 1 { "" } else { "s" }
                )?;
            }
            let tests = supported.iter().filter(|s| s.test).count();
            if tests > 1 {
                let files = supported
                    .iter()
                    .filter(|s| s.test)
                    .map(|s| &s.file)
                    .collect::<BTreeSet<_>>()
                    .len();
                writeln!(
                    out,
                    "{tests} surviving test sites in {files} file{}",
                    if files == 1 { "" } else { "s" }
                )?;
            }
            writeln!(out)?;
            for row in group.rows(budget) {
                writeln!(out, "{row}")?;
            }
            shown += budget;
        }
        if !folded.is_empty() {
            folded.sort_unstable_by_key(|(count, _)| std::cmp::Reverse(*count));
            let sample = folded
                .iter()
                .take(3)
                .map(|(count, name)| format!("`{name}` ({count})"))
                .collect::<Vec<_>>()
                .join(", ");
            writeln!(out, "\nUnresolved, grouped by ambiguous name: {sample}.")?;
        }
        if shown < count && ambiguous != 0 {
            // All actionable sites get budget before unresolved matches.
            // Don't expand a handful of callers into thousands of homonyms.
            let expand = crate::expand_command(args, count);
            writeln!(
                out,
                "\nShowing {shown} of {count} sites to inspect. Expand: `{expand}`"
            )?;
            writeln!(out, "Use `--limit 0` to include all unresolved matches.")?;
        } else if shown < total || self.gaps.len() > gap_limit {
            let expand = crate::expand_command(args, 0);
            let include = if ambiguous == 0 {
                ""
            } else {
                " including unresolved matches"
            };
            writeln!(
                out,
                "\nShowing {shown} of {total} sites{include}. Expand: `{expand}`"
            )?;
        }
        Ok(out)
    }
}
