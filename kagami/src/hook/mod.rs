//! Agent event adapter. All Git and session state stays in the CLI, not the
//! single-snapshot analysis library.
mod changes;
mod findings;
mod receipts;
mod source;

use anyhow::{Context, Result};
use changes::{Edits, Pending, git};
use findings::Finding;
use kagami::graph::dead::DeadReport;
use receipts::Receipt;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

type Range = (usize, usize);
const SCHEMA: u8 = 3;

#[derive(Deserialize)]
struct Event {
    session_id: String,
    hook_event_name: String,
    cwd: PathBuf,
    source: Option<String>,
    transcript_path: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Antigravity {
    conversation_id: String,
    hook_event_name: String,
    cwd: Option<PathBuf>,
    #[serde(default)]
    workspace_paths: Vec<PathBuf>,
    termination_reason: Option<String>,
    error: Option<String>,
    tool_call: Option<serde_json::Value>,
}

impl Antigravity {
    fn into_event(self) -> Option<(Event, Option<PathBuf>)> {
        if self.conversation_id.is_empty() || self.error.is_some_and(|s| !s.is_empty()) {
            return None;
        }
        let cwd = self
            .cwd
            .filter(|p| p.is_absolute())
            .or_else(|| self.workspace_paths.into_iter().find(|p| p.is_absolute()))?;
        let edited = match self.hook_event_name.as_str() {
            "SessionStart" => None,
            "Stop" if self.termination_reason.as_deref() == Some("NO_TOOL_CALL") => None,
            "PostToolUse" => {
                let tool = self.tool_call?;
                if !matches!(tool["name"].as_str(), Some("edit_file" | "write_file")) {
                    return None;
                }
                let path = cwd.join(tool["args"]["Path"].as_str()?);
                if !receipts::relevant(&path) {
                    return None;
                }
                Some(path.canonicalize().unwrap_or(path))
            }
            _ => return None,
        };
        Some((
            Event {
                session_id: format!("antigravity:{}", self.conversation_id),
                hook_event_name: self.hook_event_name,
                cwd,
                source: None,
                transcript_path: None,
            },
            edited,
        ))
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Input {
    Standard(Event),
    Antigravity(Antigravity),
}

#[derive(Serialize, Deserialize)]
struct Visit {
    offset: u64,
    cwd: PathBuf,
    since: Option<i64>,
    #[serde(default)]
    departure: Option<(PathBuf, String)>,
}

#[derive(Default, Serialize, Deserialize)]
struct History {
    roots: BTreeSet<PathBuf>,
    visits: Vec<Visit>,
    // AGY tool results are separate events, not reliable transcript rows.
    // Keep the latest successful edit per path until all scanners catch up.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    edited: BTreeMap<PathBuf, u64>,
    // Advance before Stop so even an interrupted scan cannot reuse an ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    editor_offset: Option<u64>,
}

#[derive(Serialize, Deserialize)]
struct Baseline {
    version: u8,
    root: PathBuf,
    captured_at: String,
    head: String,
    tool_version: String,
    dirty_code: bool,
    transcript_offset: Option<u64>,
    #[serde(default)]
    pending_worktree: Vec<Pending>,
    keys: BTreeSet<String>,
}

fn digest(parts: &[&str]) -> String {
    use std::fmt::Write;
    let mut key = String::with_capacity(64);
    for byte in Sha256::digest(parts.join("\0")) {
        write!(key, "{byte:02x}").expect("writing to String");
    }
    key
}

fn state_dir() -> Result<PathBuf> {
    let dir = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::home_dir().map(|p| p.join(".local/state")))
        .context("missing state directory")?
        .join("baseline-gate");
    let mut options = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut options, 0o700);
    options.recursive(true).create(&dir)?;
    Ok(dir)
}

fn prune(dir: &Path) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if !matches!(
            path.extension().and_then(|s| s.to_str()),
            Some("json" | "visits" | "lock" | "route-lock" | "source" | "notice" | "leftovers")
        ) {
            continue;
        }
        let age = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok());
        if age.is_some_and(|d| d.as_secs() > 7 * 86400) {
            let _ = fs::remove_file(path);
        }
    }
}

fn lock(path: PathBuf) -> Result<File> {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    file.lock()?;
    Ok(file)
}

fn load<T: DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn save(path: &Path, value: &impl Serialize) -> Result<()> {
    save_with_body(path, value, &[])
}

fn save_with_body(path: &Path, value: &impl Serialize, body: &[u8]) -> Result<()> {
    atomic(path, |writer| {
        serde_json::to_writer(&mut *writer, value)?;
        writeln!(writer)?;
        writer.write_all(body)?;
        Ok(())
    })
}

fn atomic(path: &Path, write: impl FnOnce(&mut dyn Write) -> Result<()>) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().context("missing state parent")?)?;
    let mut writer = io::BufWriter::new(&mut tmp);
    write(&mut writer)?;
    writer.flush()?;
    drop(writer);
    tmp.persist(path)?;
    Ok(())
}

fn baseline_path(dir: &Path, session: &str, root: &Path, build: &str) -> PathBuf {
    let tool = if build.is_empty() { "kagami" } else { "togi" };
    let key = digest(&[session, &root.to_string_lossy(), tool, build]);
    dir.join(format!("{key}.json"))
}

fn moved_primary_roots(
    dir: &Path,
    session: &str,
    roots: &BTreeSet<PathBuf>,
    current: Option<&Path>,
) -> Vec<PathBuf> {
    let mut moved = Vec::new();
    for root in roots.iter().map(PathBuf::as_path).chain(current) {
        if !root.join(".git").is_dir() || moved.iter().any(|p| p == root) {
            continue;
        }
        let path = baseline_path(dir, session, root, "");
        let Some(prev) = load::<Baseline>(&path).filter(|b| b.version == SCHEMA && b.root == root)
        else {
            continue;
        };
        let Some(head) = git(root, &["rev-parse", "--verify", "HEAD"]) else {
            continue;
        };
        if !head.is_empty() && head != prev.head {
            moved.push(root.to_path_buf());
        }
    }
    moved
}

struct Window<'a> {
    session: &'a str,
    dir: &'a Path,
    start: bool,
    post_tool_use: bool,
    preserve: bool,
    from: u64,
    offset: Option<u64>,
    since: Option<i64>,
    receipts: Vec<Receipt>,
    refresh: Vec<(PathBuf, Baseline)>,
    capture_log: Option<&'a Path>,
    sources: Vec<source::Update>,
    advice: Vec<String>,
    retry: bool,
}

impl Window<'_> {
    fn baseline(&self, root: &Path, build: &str) -> PathBuf {
        baseline_path(self.dir, self.session, root, build)
    }

    fn scan(
        &mut self,
        root: &Path,
        build: &str,
        dead: Option<DeadReport>,
        added: &mut Vec<Finding>,
    ) -> Option<()> {
        let visual = !build.is_empty();
        let path = self.baseline(root, build);
        let mut prev = load::<Baseline>(&path).filter(|b| b.version == SCHEMA && b.root == root);
        if self.start && self.preserve && prev.is_some() {
            return Some(());
        }
        let mut edits = Edits::default();
        if !self.start {
            if let Some(old) = &mut prev {
                let Some(end) = self.offset else {
                    return Some(());
                };
                let from = old.transcript_offset.unwrap_or(end);
                if !self.post_tool_use && from == end && old.pending_worktree.is_empty() {
                    return Some(());
                }
                edits = Edits::collect(
                    root,
                    &self.receipts,
                    from,
                    std::mem::take(&mut old.pending_worktree),
                    receipts::code,
                );
                if edits.empty() {
                    old.transcript_offset = self.offset;
                    if self.post_tool_use
                        && let Some(head) = git(root, &["rev-parse", "--verify", "HEAD"])
                        && !head.is_empty()
                    {
                        old.head = head;
                    }
                    self.refresh.push((path, prev?));
                    return Some(());
                }
            } else if !visual {
                edits = Edits::collect(root, &self.receipts, self.from, Vec::new(), receipts::code);
            }
        }
        let bin = if visual {
            env::var_os("TOGI_BIN")
                .map(PathBuf::from)
                .unwrap_or_else(|| "togi".into())
        } else {
            env::var_os("KAGAMI_BIN")
                .map(PathBuf::from)
                .or_else(|| env::current_exe().ok())?
        };
        let tool_version = findings::output(Command::new(&bin).arg("--version"))?
            .trim()
            .to_owned();
        let head = git(root, &["rev-parse", "--verify", "HEAD"]).unwrap_or_default();
        let base = prev
            .as_ref()
            .map(|b| b.head.clone())
            .or_else(|| edits.base(root, self.since))
            .unwrap_or_else(|| head.clone());
        if !edits.empty() {
            edits.confirm(root, &base, &head);
        }
        let changed = !edits.touched.is_empty();
        let upgraded = prev
            .as_ref()
            .is_some_and(|old| old.tool_version != tool_version);
        if !self.start
            && !changed
            && !upgraded
            && let Some(old) = &mut prev
            && !old.dirty_code
            && old.head == head
        {
            old.transcript_offset = self.offset;
            old.pending_worktree = edits.pending;
            self.refresh.push((path, prev?));
            return Some(());
        }
        let current = if visual {
            findings::visual(&bin, root, build)?
        } else {
            findings::code(&bin, root, dead)?
        };
        let keys = current.iter().map(|f| f.key.clone()).collect();
        if changed && !upgraded {
            let mut additions = BTreeMap::new();
            let mut seen = prev
                .as_mut()
                .map(|b| std::mem::take(&mut b.keys))
                .unwrap_or_default();
            for item in current {
                if seen.contains(&item.key) {
                    continue;
                }
                let relevant = item.sites.is_empty()
                    || item.sites.iter().any(|(file, span)| {
                        if !edits.touched.contains(file) {
                            return false;
                        }
                        let ranges = edits
                            .ranges
                            .get(file)
                            .map(Vec::as_slice)
                            .unwrap_or_default();
                        if prev.is_some() && (visual || ranges.is_empty()) {
                            return true;
                        }
                        let Some((lo, hi)) = span else { return false };
                        let overlaps = |(a, b): &Range| lo <= b && hi >= a;
                        if !ranges.is_empty() && !ranges.iter().any(overlaps) {
                            return false;
                        }
                        // No prior scan for a checkout discovered by receipt.
                        // Require added lines, not just a matching dirty file.
                        prev.is_some()
                            || additions
                                .entry(file.clone())
                                .or_insert_with(|| changes::additions(root, file, &base))
                                .iter()
                                .any(overlaps)
                    });
                if relevant && seen.insert(item.key.clone()) {
                    added.push(item);
                }
            }
        }
        self.refresh.push((
            path,
            Baseline {
                version: SCHEMA,
                root: root.to_owned(),
                captured_at: OffsetDateTime::now_utc().format(&Rfc3339).ok()?,
                head,
                tool_version,
                dirty_code: changed,
                transcript_offset: self.offset,
                pending_worktree: edits.pending,
                keys,
            },
        ));
        Some(())
    }

    fn check(&mut self, root: &Path) -> Option<String> {
        if !root.join(".git").exists() {
            return None;
        }
        let (verified, dead) = self.leftovers(root);
        let mut added = Vec::new();
        if self.scan(root, "", dead, &mut added).is_none() {
            self.retry = true;
        }
        if let Some(build) = git(root, &["config", "--local", "--get", "baseline.togiBuild"])
            && !build.is_empty()
            && !build.starts_with('-')
            && !Path::new(&build).is_absolute()
            && root
                .join(&build)
                .canonicalize()
                .is_ok_and(|p| p.starts_with(root))
            && self.scan(root, &build, None, &mut added).is_none()
        {
            self.retry = true;
        }
        let other = (!added.is_empty()).then(|| findings::reason(root, added));
        match (verified, other) {
            (Some(a), Some(b)) => Some(format!("{a}\n\n{b}")),
            (first, second) => first.or(second),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Capture {
    session_id: String,
    root: PathBuf,
    transcript_path: Option<PathBuf>,
    offset: u64,
    preserve: bool,
}

fn start(capture: Capture) -> Result<()> {
    // A detached, one-shot process owns its own lock and atomic writes.
    // It must not retain the client's stdin, stdout or stderr.
    let mut cmd = Command::new(env::current_exe()?);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    cmd.args(["hook", "--capture"])
        .arg(serde_json::to_string(&capture)?)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

pub(super) fn run(capture: Option<String>, wait: bool) -> Result<()> {
    let mut antigravity = false;
    let (event, worker) = if let Some(payload) = capture {
        let job: Capture = serde_json::from_str(&payload)?;
        (
            Event {
                session_id: job.session_id,
                hook_event_name: "capture".into(),
                cwd: job.root,
                source: None,
                transcript_path: job.transcript_path,
            },
            Some((job.offset, job.preserve)),
        )
    } else {
        match serde_json::from_reader::<_, Input>(io::stdin().lock()) {
            Ok(Input::Standard(event)) => (event, None),
            Ok(Input::Antigravity(input)) => {
                let Some((event, edited)) = input.into_event() else {
                    return Ok(());
                };
                if let Some(path) = edited {
                    let key = state_dir()?.join(digest(&[&event.session_id]));
                    let _route = lock(key.with_extension("route-lock"))?;
                    let file = key.with_extension("visits");
                    let mut history: History = load(&file).unwrap_or_default();
                    let offset = history.editor_offset.unwrap_or_default() + 1;
                    history.editor_offset = Some(offset);
                    history.edited.insert(path, offset);
                    return save(&file, &history);
                }
                antigravity = true;
                (event, None)
            }
            Err(_) => return Ok(()),
        }
    };
    if event.session_id.is_empty() || !event.cwd.is_absolute() {
        return Ok(());
    }
    let dir = state_dir()?;
    let key = dir.join(digest(&[&event.session_id]));
    let file = key.with_extension("visits");
    let root = changes::root(&event.cwd);
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let offset = worker.map(|w| w.0).or_else(|| {
        fs::metadata(event.transcript_path.as_ref()?)
            .ok()
            .map(|s| s.len())
    });
    let visit = |pos: Option<u64>| Visit {
        offset: pos.unwrap_or_default(),
        cwd: event.cwd.clone(),
        since: Some(now),
        departure: None,
    };
    if matches!(
        event.hook_event_name.as_str(),
        "SessionStart" | "CwdChanged"
    ) {
        let reset = matches!(event.source.as_deref(), Some("startup" | "clear"));
        if reset || antigravity {
            prune(&dir);
        }
        let _route = lock(key.with_extension("route-lock"))?;
        let mut history: History = if reset {
            History::default()
        } else {
            load(&file).unwrap_or_default()
        };
        if let Some(last) = history.visits.last_mut()
            && last.cwd.components().any(|c| c.as_os_str() == ".worktrees")
            && let Some(tree) = changes::root(&last.cwd)
            && let Some(head) = git(&tree, &["rev-parse", "--verify", "HEAD"])
        {
            last.departure = Some((tree, head));
        }
        if !antigravity || history.visits.is_empty() {
            history.visits.push(visit(offset));
        }
        let first = root
            .as_ref()
            .is_some_and(|p| history.roots.insert(p.clone()));
        save(&file, &history)?;
        if first && let Some(root) = root {
            let job = Capture {
                session_id: event.session_id,
                root,
                transcript_path: event.transcript_path,
                offset: offset.unwrap_or_default(),
                preserve: !reset,
            };
            if wait {
                drop(_route);
                return run(Some(serde_json::to_string(&job)?), false);
            }
            start(job)?;
        }
        return Ok(());
    }
    let post_tool_use = worker.is_none() && event.hook_event_name == "PostToolUse";
    if worker.is_none() && !post_tool_use && event.hook_event_name != "Stop" {
        return Ok(());
    }
    if post_tool_use {
        let preview: History = load(&file).unwrap_or_default();
        if moved_primary_roots(&dir, &event.session_id, &preview.roots, root.as_deref()).is_empty()
        {
            return Ok(());
        }
    }
    let _scan = lock(key.with_extension("lock"))?;
    let _route = if worker.is_none() {
        Some(lock(key.with_extension("route-lock"))?)
    } else {
        None
    };
    let mut history: History = load(&file).unwrap_or_default();
    let post_targets = if post_tool_use {
        let moved = moved_primary_roots(&dir, &event.session_id, &history.roots, root.as_deref());
        if moved.is_empty() {
            return Ok(());
        }
        Some(moved)
    } else {
        None
    };
    // An AGY session needs no transcript mount, including in containers.
    let offset = if antigravity {
        history.editor_offset.or(Some(0))
    } else {
        offset
    };
    let mut window = Window {
        session: &event.session_id,
        dir: &dir,
        start: worker.is_some(),
        post_tool_use,
        preserve: worker.is_some_and(|w| w.1),
        from: offset.unwrap_or_default(),
        offset,
        since: None,
        receipts: Vec::new(),
        refresh: Vec::new(),
        capture_log: event.transcript_path.as_deref(),
        sources: Vec::new(),
        advice: Vec::new(),
        retry: false,
    };
    if worker.is_some() {
        history.roots.clear();
    } else if history.visits.is_empty()
        && let Some(root) = &root
        && let Some(old) = load::<Baseline>(&window.baseline(root, ""))
        && let Some(offset) = old.transcript_offset
    {
        history.visits.push(visit(Some(offset)));
    }
    if let Some(root) = root {
        history.roots.insert(root);
    }
    if worker.is_none()
        && let (Some(end), Some(first)) = (offset, history.visits.first())
    {
        window.from = first.offset;
        window.since = first.since;
        if antigravity {
            window.receipts = history
                .edited
                .iter()
                .map(|(file, &offset)| Receipt {
                    file: file.clone(),
                    offset,
                    departure: None,
                    ranges: Vec::new(),
                })
                .collect();
        } else if let Some(path) = &event.transcript_path {
            window.receipts = receipts::read(path, &history.visits, end)?;
        }
        let dirs: BTreeSet<_> = window
            .receipts
            .iter()
            .filter_map(|r| r.file.parent())
            .collect();
        history
            .roots
            .extend(dirs.into_iter().filter_map(changes::root));
    }
    let mut reasons: Vec<_> = if let Some(targets) = &post_targets {
        targets
            .iter()
            .filter_map(|root| window.check(root))
            .collect()
    } else {
        history
            .roots
            .iter()
            .filter_map(|root| window.check(root))
            .collect()
    };
    // A verified defect can use the host's existing stop protocol. Never
    // manufacture an interruption just to deliver an advisory.
    if !reasons.is_empty() {
        reasons.extend(window.advice);
        println!(
            "{}",
            json!({"decision":if antigravity {"continue"} else {"block"},"reason":reasons.join("\n\n")})
        );
    } else if !window.advice.is_empty() {
        let message = window.advice.join("\n\n");
        if antigravity || worker.is_some() {
            eprintln!("{message}");
        } else {
            println!("{}", json!({"systemMessage":message}));
        }
    }
    for update in window.sources {
        update.save()?;
    }
    for (path, value) in window.refresh {
        save(&path, &value)?;
    }
    if worker.is_none() && !post_tool_use && offset.is_some() && !window.retry {
        history.visits = vec![visit(offset)];
        history.edited.clear();
        save(&file, &history)?;
    }
    Ok(())
}
