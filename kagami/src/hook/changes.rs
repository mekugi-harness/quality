//! Correlate edit receipts with changes in a particular checkout.
//! A command name, a dirty path or a merge alone does not imply ownership.
use super::{Range, receipts::Receipt};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

pub(super) fn git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .current_dir(root)
        .args(["--literal-pathspecs", "--no-optional-locks"])
        .args(args)
        .output()
        .ok()?;
    out.status.success().then(|| {
        String::from_utf8_lossy(&out.stdout)
            .trim_end_matches('\n')
            .to_string()
    })
}

pub(super) fn root(dir: &Path) -> Option<PathBuf> {
    let root = git(dir, &["rev-parse", "--show-toplevel"])?;
    Path::new(&root).canonicalize().ok()
}

#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Pending {
    path: String,
    blob: String,
}

#[derive(Default)]
pub(super) struct Edits {
    pub pending: Vec<Pending>,
    pub touched: BTreeSet<String>,
    pub ranges: BTreeMap<String, Vec<Range>>,
    direct: BTreeSet<String>,
}

impl Edits {
    pub fn collect(root: &Path, receipts: &[Receipt], from: u64, pending: Vec<Pending>) -> Self {
        let mut edits = Self::default();
        let mut worktrees: BTreeMap<_, _> = pending.into_iter().map(|p| (p.path, p.blob)).collect();
        for r in receipts.iter().filter(|r| r.offset > from) {
            let Some(rel) = r.file.strip_prefix(root).ok().and_then(|p| p.to_str()) else {
                continue;
            };
            let rel = rel.replace('\\', "/");
            let path = if let Some((_, name)) = worktree(&rel) {
                let blob = r
                    .departure
                    .as_ref()
                    .and_then(|head| {
                        git(root, &["rev-parse", "--verify", &format!("{head}:{name}")])
                    })
                    .unwrap_or_default();
                worktrees.insert(rel.clone(), blob);
                name
            } else {
                edits.direct.insert(rel.clone());
                &rel
            };
            edits
                .ranges
                .entry(path.to_string())
                .or_default()
                .extend(&r.ranges);
        }
        edits.pending = worktrees
            .into_iter()
            .map(|(path, blob)| Pending { path, blob })
            .collect();
        edits
    }

    pub fn empty(&self) -> bool {
        self.direct.is_empty() && self.pending.is_empty()
    }

    // Without an initial HEAD, bound history to the receipt window and
    // exact edited paths. The parent of the earliest commit is the base.
    pub fn base(&self, root: &Path, since: Option<i64>) -> Option<String> {
        if self.direct.is_empty() {
            return None;
        }
        let since = format!("--since=@{}", since?);
        let mut args = vec![
            "log",
            "--first-parent",
            "--no-merges",
            &since,
            "--format=%H:%P",
            "--",
        ];
        args.extend(self.direct.iter().map(String::as_str));
        // A newly discovered worktree may already have a root commit
        // from this same second. Without a before-scan, do not attribute
        // its entire contents to this session.
        let log = git(root, &args)?;
        let (commit, parent) = log.lines().last()?.split_once(':')?;
        Some(if parent.is_empty() { commit } else { parent }.to_owned())
    }

    pub fn confirm(&mut self, root: &Path, base: &str, head: &str) {
        if !self.direct.is_empty() {
            let mut args = vec!["status", "--porcelain=v1", "-z", "-uall", "--"];
            args.extend(self.direct.iter().map(String::as_str));
            let status = git(root, &args).unwrap_or_default();
            let mut entries = status.split('\0');
            while let Some(entry) = entries.next() {
                if let Some(file) = entry.get(3..) {
                    if self.direct.contains(file) {
                        self.touched.insert(file.to_string());
                    }
                    if entry[..2].contains(['R', 'C']) {
                        entries.next();
                    }
                }
            }
        }
        let mut committed = BTreeSet::new();
        if !head.is_empty() && head != base {
            let revision = if base.is_empty() {
                head.to_owned()
            } else {
                format!("{base}..{head}")
            };
            let log = git(
                root,
                &[
                    "log",
                    "--first-parent",
                    "--no-merges",
                    "--name-only",
                    "--pretty=format:",
                    "-z",
                    &revision,
                ],
            )
            .unwrap_or_default();
            for file in log
                .split('\0')
                .map(|s| s.trim_matches('\n'))
                .filter(|s| !s.is_empty())
            {
                if self.direct.contains(file) {
                    self.touched.insert(file.to_owned());
                }
                if !self.pending.is_empty() {
                    committed.insert(file.to_owned());
                }
            }
        }
        // Keep a blob identity across Stops, not just a path: a sibling
        // worktree can commit the same file while our edit is pending.
        self.pending.retain_mut(|edit| {
            let Some((dir, file)) = worktree(&edit.path) else {
                return false;
            };
            let dir = root.join(dir);
            let live = dir.join(".git").exists();
            if live && edit.blob.is_empty() {
                edit.blob = git(&dir, &["hash-object", "--", file]).unwrap_or_default();
            }
            if committed.contains(file)
                && !edit.blob.is_empty()
                && git(root, &["rev-parse", "--verify", &format!("{head}:{file}")]).as_deref()
                    == Some(&edit.blob)
            {
                self.touched.insert(file.to_owned());
                return false;
            }
            live && !edit.blob.is_empty()
        });
    }
}

fn worktree(rel: &str) -> Option<(&str, &str)> {
    let (_, file) = rel.strip_prefix(".worktrees/")?.split_once('/')?;
    Some((&rel[..rel.len() - file.len()], file))
}

pub(super) fn additions(root: &Path, file: &str, base: &str) -> Vec<Range> {
    if base.is_empty() {
        return vec![(1, usize::MAX)];
    }
    let diff = git(
        root,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--unified=0",
            base,
            "--",
            file,
        ],
    )
    .unwrap_or_default();
    let mut spans: Vec<_> = diff
        .lines()
        .filter_map(|line| {
            let s = line
                .strip_prefix("@@ -")?
                .split_once(" +")?
                .1
                .split_once(' ')?
                .0;
            let (start, count) = s.split_once(',').unwrap_or((s, "1"));
            let start: usize = start.parse().ok()?;
            let count: usize = count.parse().ok()?;
            (count > 0).then(|| (start, start + count - 1))
        })
        .collect();
    if spans.is_empty()
        && git(
            root,
            &["ls-files", "--others", "--exclude-standard", "--", file],
        )
        .is_some_and(|s| !s.is_empty())
    {
        spans.push((1, usize::MAX));
    }
    spans
}
