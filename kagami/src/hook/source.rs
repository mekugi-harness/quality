//! Stop checks the edit's cause, even when all its consequences are in
//! untouched files. A separate cursor lets existing checks advance when
//! a source comparison needs to retry (or vice versa).
use super::{
    Edits, History, Pending, Window, atomic, digest, git, load, receipts, save, save_with_body,
};
use crate::leftovers::{Archive, Change, Coverage, Evidence, Kind, Report, Worktree};
use anyhow::{Context, Result};
use kagami::{config::shell_quote_arg, graph::dead::DeadReport, output::Format};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize)]
struct Cursor {
    head: String,
    offset: u64,
    captured: u64,
    pending: Vec<Pending>,
    version: String,
    key: [u8; 32],
}

// One atomic file: read just the header on an idle Stop. The compressed
// index may be much larger and must outlive normal shared cache eviction.
fn open(path: &Path) -> Option<(Cursor, BufReader<File>)> {
    let mut reader = BufReader::new(File::open(path).ok()?);
    let mut header = String::new();
    reader.read_line(&mut header).ok()?;
    let cursor: Cursor = serde_json::from_str(&header).ok()?;
    (cursor.version == env!("CARGO_PKG_VERSION")).then_some((cursor, reader))
}

pub(super) struct Update {
    path: PathBuf,
    cursor: Cursor,
    bytes: Vec<u8>,
}

impl Update {
    pub fn save(self) -> Result<()> {
        save_with_body(&self.path, &self.cursor, &self.bytes)?;
        let _ = fs::remove_file(self.path.with_extension("notice"));
        Ok(())
    }
}

fn owns(edits: &Edits, path: &str, line: usize) -> bool {
    edits.touched.contains(path)
        && edits.ranges.get(path).is_none_or(|spans| {
            spans.is_empty() || spans.iter().any(|&(lo, hi)| (lo..=hi).contains(&line))
        })
}

#[derive(Default)]
struct Feedback {
    block: bool,
    lines: Vec<String>,
    dead: Option<DeadReport>,
}

impl Feedback {
    fn check(
        &mut self,
        mut report: Report,
        changed: &BTreeSet<String>,
        edits: &Edits,
        early: bool,
        dir: &Path,
    ) {
        let complete = report.coverage == Coverage::Complete;
        if !complete {
            self.lines.push(format!(
                "Partial comparison: {}. Keeping the previous baseline for retry.",
                report.gaps.first().expect("partial coverage has a gap")
            ));
        }
        if early {
            self.lines.push("Edits overlapped initial capture. Earlier changes may be missing; use kagami hook --wait at startup.".into());
        }
        report.groups.retain_mut(|group| {
            let cause = &group.cause;
            if !owns(edits, &cause.location.file, cause.location.line) {
                return false;
            }
            group.sites.retain(|s| {
                // Do not repeat the dead scanner's notices about new
                // definitions or surface ambiguous common-name matches.
                if s.evidence == Evidence::Unresolved || cause.change == Change::Added {
                    return false;
                }
                if matches!(s.kind, Kind::Unreachable | Kind::Cycle) && owns(edits, &s.file, s.line)
                {
                    return false;
                }
                // Never interrupt for a concurrently added use.
                if complete
                    && !early
                    && s.evidence == Evidence::Verified
                    && (!changed.contains(&s.file) || owns(edits, &s.file, s.line))
                {
                    self.block = true;
                }
                true
            });
            !group.sites.is_empty()
        });
        let total: usize = report.groups.iter().map(|g| g.sites.len()).sum();
        for (group, n) in report.groups.iter().zip(report.budgets(6)) {
            if n == 0 {
                continue;
            }
            self.lines.push(group.cause.label());
            let first = &group.sites[0];
            // Repeated callers of one removed symbol can often all fit
            // when we only repeat the lines, not the reason or path.
            if group.sites.len() > n
                && group.sites.iter().all(|s| {
                    s.kind == Kind::Reference
                        && s.evidence == first.evidence
                        && s.test == first.test
                })
            {
                let mut files = BTreeMap::<_, Vec<_>>::new();
                for site in &group.sites {
                    files
                        .entry(&site.file)
                        .or_default()
                        .push(site.line.to_string());
                }
                let places = files
                    .iter()
                    .take(5)
                    .map(|(file, lines)| {
                        let show = lines.len().min(6);
                        let more = if show < lines.len() { ",…" } else { "" };
                        format!("`{file}:{}{more}`", lines[..show].join(","))
                    })
                    .collect::<Vec<_>>()
                    .join(" · ");
                self.lines.push(format!(
                    "- {:?} · {} {}references in {} file{}: {places}. Example: {}",
                    first.evidence,
                    group.sites.len(),
                    if first.test { "test " } else { "" },
                    files.len(),
                    if files.len() == 1 { "" } else { "s" },
                    first.reason,
                ));
            } else {
                self.lines.extend(group.rows(n));
            }
        }
        if total > 6 {
            let label = match details(dir, report) {
                Ok(command) => format!("All {total} sites: `{command}`"),
                Err(err) => format!("{total} sites; full report unavailable: {err:#}"),
            };
            self.lines.push(label);
        }
    }
}

// HEAD may already include this change, and the capture can include
// pre-existing edits. A Git comparison cannot expand either faithfully.
fn details(dir: &Path, mut report: Report) -> Result<String> {
    report.base = "capture".into();
    report.head = "worktree".into();
    let full = report.render(Format::Md, 0, &[])?;
    let path = dir.join(format!("{}.leftovers", digest(&[&full])));
    atomic(&path, |writer| {
        writer.write_all(full.as_bytes())?;
        Ok(())
    })?;
    Ok(format!("cat {}", shell_quote_arg(&path.to_string_lossy())))
}

impl Window<'_> {
    fn capture_end(&self, offset: u64) -> u64 {
        if !self.start {
            return offset;
        }
        if let Some(path) = self.capture_log {
            return path.metadata().map_or(offset, |m| m.len());
        }
        let visits = self
            .dir
            .join(digest(&[self.session]))
            .with_extension("visits");
        load::<History>(&visits)
            .and_then(|h| h.editor_offset)
            .unwrap_or(offset)
    }

    fn compare_sources(&mut self, root: &Path, path: &Path) -> Result<Feedback> {
        let mut feedback = Feedback::default();
        let mut old = open(path);
        let Some(offset) = self.offset else {
            if old.is_some() {
                anyhow::bail!("no readable transcript for edit attribution");
            }
            return Ok(feedback);
        };
        let mut edits = Edits::default();
        if self.start {
            if self.preserve && old.is_some() {
                return Ok(feedback);
            }
            // A failed fresh startup must never resurrect another session's
            // or a cleared conversation's capture.
            if path.exists() {
                fs::remove_file(path)?;
            }
            let _ = fs::remove_file(path.with_extension("notice"));
            old = None;
        } else if old.as_ref().is_some_and(|(c, _)| c.offset > offset) {
            feedback.lines.push("Transcript window reset. Earlier edits cannot be attributed; starting a new baseline.".into());
            old = None;
        } else {
            let (from, pending) = old.as_ref().map_or((self.from, vec![]), |(cursor, _)| {
                (cursor.offset, cursor.pending.clone())
            });
            edits = Edits::collect(root, &self.receipts, from, pending, receipts::source);
            if edits.empty() {
                return Ok(feedback);
            }
            if old.is_none() {
                feedback.lines.push(
                    "No pre-edit source capture for this checkout. Starting a new baseline.".into(),
                );
            }
        }
        let head = git(root, &["rev-parse", "--verify", "HEAD"]).unwrap_or_default();
        if let Some((cursor, _)) = &old {
            if head == cursor.head {
                // A dirty file restored to HEAD or a deleted untracked
                // source is invisible to git status. The index comparison
                // still requires an actual change since capture.
                edits.touched.extend(std::mem::take(&mut edits.direct));
            }
            if !edits.empty() {
                edits.confirm(root, &cursor.head, &head);
            }
            // A sibling worktree is still waiting for its commit. Avoid
            // rescanning the parent checkout on every unrelated Stop.
            if edits.touched.is_empty() && head == cursor.head && edits.pending == cursor.pending {
                return Ok(feedback);
            }
        }
        let mut current = Worktree::capture(root).context("capturing worktree")?;
        let captured = self.capture_end(offset);
        if let Some((cursor, mut reader)) = old
            && !edits.touched.is_empty()
        {
            let early = self.receipts.iter().any(|r| {
                r.offset > cursor.offset
                    && r.offset <= cursor.captured
                    && r.file.starts_with(root)
                    && receipts::source(&r.file)
            });
            let mut archive = Archive {
                key: cursor.key,
                bytes: Vec::new(),
            };
            reader.read_to_end(&mut archive.bytes)?;
            if let Some((report, changed)) = current.compare(&archive, &edits.touched) {
                let partial = report.coverage != Coverage::Complete;
                feedback.check(report, &changed, &edits, early, self.dir);
                if partial {
                    self.retry = true;
                    return Ok(feedback);
                }
            } else {
                feedback
                    .lines
                    .push("Stored source baseline unavailable. Starting a new baseline.".into());
            }
        }
        let Archive { key, bytes } = current.take_archive()?;
        if std::env::var_os("KAGAMI_BIN").is_none() {
            feedback.dead = current.into_dead(root);
        }
        self.sources.push(Update {
            path: path.to_owned(),
            cursor: Cursor {
                head,
                offset,
                captured,
                pending: edits.pending,
                version: env!("CARGO_PKG_VERSION").to_owned(),
                key,
            },
            bytes,
        });
        Ok(feedback)
    }

    pub(super) fn leftovers(&mut self, root: &Path) -> (Option<String>, Option<DeadReport>) {
        let path = self.baseline(root, "").with_extension("source");
        let feedback = self.compare_sources(root, &path).unwrap_or_else(|err| {
            self.retry = true;
            Feedback {
                dead: None,
                block: false,
                lines: vec![format!(
                    "Unavailable: {err:#}. Keeping any previous baseline for retry."
                )],
            }
        });
        let dead = feedback.dead;
        if feedback.lines.is_empty() {
            return (None, dead);
        }
        let report = feedback.lines.join("\n");
        if feedback.block {
            return (
                Some(format!(
                    "{}:\nKagami leftovers since the previous capture:\n{report}\nFix unintended leftovers. Inferred sites are advisory only.",
                    root.display()
                )),
                dead,
            );
        }
        // A retry is not a new finding. Keep its notice separate from the
        // good cursor; successful comparisons clear it, allowing regressions.
        if !self.start {
            let notice = path.with_extension("notice");
            let key = digest(&[&report]);
            if load::<String>(&notice).as_ref() == Some(&key) {
                return (None, dead);
            }
            if let Err(err) = save(&notice, &key) {
                eprintln!("kagami hook: cannot save notice: {err}");
            }
        }
        self.advice.push(format!(
            "{}:\nKagami leftovers (advisory only):\n{report}",
            root.display()
        ));
        (None, dead)
    }
}
