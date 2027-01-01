//! Pin commits before reading either side. Read raw blobs without checkout,
//! filters, a temporary index, or access to the other revision's configuration.
use crate::git;
use anyhow::{Context, Result, ensure};
use kagami::config::{KagamiConfig, ResolvedPathFilter, normalize_rel_path};
use kagami::walker::{META_DIRS, detect_language, is_vendored_rel_path};
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Component, Path};
use std::process::Stdio;

const MAX_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Input {
    pub label: String,
    pub paths: HashSet<String>,
    pub nonregular: BTreeSet<String>,
    pub text: BTreeMap<String, String>,
    pub skipped: BTreeSet<String>,
    // Source selection needs both path lists and this revision's config.
    // Keep per-file errors separate until then, including for unreadable files.
    read_errors: BTreeMap<String, String>,
    pub config: KagamiConfig,
}

pub(crate) fn eligible(path: &str) -> bool {
    if path.split('/').any(|part| META_DIRS.contains(&part)) {
        return false;
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    detect_language(Path::new(path)).is_some()
        || matches!(
            name,
            "go.mod" | ".deadcode-allowlist" | ".env.example" | ".env.sample"
        )
        || matches!(
            name.rsplit_once('.').map(|(_, ext)| ext),
            Some("toml" | "json" | "jsonc" | "yml" | "yaml" | "snap" | "txt")
        )
}

pub(super) fn pin(root: &Path, name: &str) -> Result<String> {
    git::text(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{name}^{{commit}}"),
        ],
    )
    .with_context(|| format!("cannot resolve revision {name:?}"))
}

pub(super) fn check_root(root: &Path) -> Result<()> {
    ensure!(
        git::text(root, &["rev-parse", "--show-prefix"])?.is_empty()
            && git::text(root, &["rev-parse", "--is-inside-work-tree"])? == "true",
        "select the Git checkout root with --root"
    );
    Ok(())
}

impl Input {
    /// A skipped, ignored or nonregular path still exists. Never mistake
    /// missing source coverage for the removal of all its symbols.
    fn path<'a>(&mut self, raw: &'a [u8]) -> Option<&'a str> {
        let Ok(path) = std::str::from_utf8(raw) else {
            self.skipped.insert("non-UTF-8 path".into());
            return None;
        };
        if path.is_empty()
            || path.contains('\\')
            || Path::new(path)
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
        {
            self.skipped.insert(format!("{path:?}: non-portable path"));
            return None;
        }
        // An explicitly local cache must not invalidate its own inputs.
        if path.split('/').any(|part| part == ".kagami") {
            return None;
        }
        self.paths.insert(path.to_owned());
        Some(path)
    }

    fn source(&mut self, path: &str, source: Result<Vec<u8>>) {
        match source.and_then(|b| String::from_utf8(b).context("non-UTF-8 source")) {
            Ok(text) if !text.as_bytes().contains(&0) => {
                self.text.insert(path.to_owned(), text);
            }
            Ok(_) => {
                self.read_errors.insert(path.into(), "binary input".into());
            }
            Err(err) => {
                self.read_errors.insert(path.into(), err.to_string());
            }
        }
    }

    pub(super) fn revision(root: &Path, rev: String) -> Result<Self> {
        let entries = git::bytes(root, &["ls-tree", "-rz", "--full-tree", &rev])?;
        let mut input = Self {
            label: rev,
            ..Self::default()
        };
        let mut blobs = Vec::new();
        let mut auxiliary = Vec::new();
        for row in entries.split(|b| *b == 0).filter(|r| !r.is_empty()) {
            let tab = row
                .iter()
                .position(|&b| b == b'\t')
                .context("invalid tree entry")?;
            let Some(path) = input.path(&row[tab + 1..]) else {
                continue;
            };
            let meta = std::str::from_utf8(&row[..tab])?;
            if meta.starts_with("100") {
                let (_, id) = meta.rsplit_once(' ').context("invalid object name")?;
                if eligible(path) {
                    blobs.push((path, id));
                } else {
                    auxiliary.push((path, id));
                }
            } else if eligible(path) {
                input.nonregular.insert(path.to_owned());
            }
        }
        input.read_blobs(root, &blobs)?;
        if let Some(path) = input.configure()?
            && let Some(blob) = auxiliary.iter().find(|(name, _)| *name == path)
        {
            input.read_blobs(root, &[*blob])?;
        }
        Ok(input)
    }

    fn read_blobs(&mut self, root: &Path, blobs: &[(&str, &str)]) -> Result<()> {
        if blobs.is_empty() {
            return Ok(());
        }
        let mut child = git::command(root)
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let mut stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        // The object list and individual responses can both exceed a pipe.
        // Drop the reader before joining on every failure, and reap Git.
        let result = std::thread::scope(|scope| -> Result<()> {
            let writer = scope.spawn(move || -> std::io::Result<()> {
                for (_, id) in blobs {
                    writeln!(stdin, "{id}")?;
                }
                Ok(())
            });
            let mut header = String::new();
            let read = blobs.iter().try_for_each(|&(path, id)| -> Result<()> {
                header.clear();
                stdout.read_line(&mut header)?;
                let length: u64 = header
                    .strip_prefix(id)
                    .and_then(|s| s.strip_prefix(" blob "))
                    .with_context(|| format!("{path}: missing Git blob {id}"))?
                    .trim_end()
                    .parse()?;
                if length > MAX_BYTES {
                    std::io::copy(&mut stdout.by_ref().take(length), &mut std::io::sink())?;
                    self.read_errors
                        .insert(path.into(), format!("over {MAX_BYTES} bytes"));
                } else {
                    let mut bytes = vec![0; length as usize];
                    stdout.read_exact(&mut bytes)?;
                    self.source(path, Ok(bytes));
                }
                let mut end = [0];
                stdout.read_exact(&mut end)?;
                ensure!(end == *b"\n", "{path}: invalid blob framing");
                Ok(())
            });
            drop(stdout);
            let written = writer
                .join()
                .map_err(|_| anyhow::anyhow!("Git writer panicked"))?;
            read?;
            Ok(written?)
        });
        let status = child.wait()?;
        result?;
        ensure!(status.success(), "git cat-file failed: {status}");
        Ok(())
    }

    pub(super) fn worktree(root: &Path) -> Result<Self> {
        let entries = git::bytes(
            root,
            &[
                "ls-files",
                "-tz",
                "--cached",
                "--others",
                "--exclude-standard",
            ],
        )?;
        let mut input = Self {
            label: "worktree".into(),
            ..Self::default()
        };
        let mut paths = BTreeSet::new();
        for row in entries.split(|b| *b == 0).filter(|r| !r.is_empty()) {
            let Some(path) = input.path(row.get(2..).context("invalid ls-files entry")?) else {
                continue;
            };
            if row[0] == b'S' {
                if eligible(path) {
                    input
                        .read_errors
                        .insert(path.into(), "sparse checkout".into());
                }
                continue;
            }
            let file = root.join(path);
            match fs::symlink_metadata(&file) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    input.paths.remove(path);
                }
                _ if !eligible(path) => {}
                Ok(meta) if meta.is_file() && meta.len() <= MAX_BYTES => {
                    paths.insert(path);
                }
                Ok(meta) if meta.is_file() => {
                    input
                        .read_errors
                        .insert(path.into(), format!("over {MAX_BYTES} bytes"));
                }
                Ok(meta) if meta.is_symlink() || meta.is_dir() => {
                    input.nonregular.insert(path.to_owned());
                }
                Ok(_) => {
                    input
                        .read_errors
                        .insert(path.into(), "not a regular file".into());
                }
                Err(e) => {
                    input.read_errors.insert(path.into(), e.to_string());
                }
            }
        }
        let read = |path: &str| -> Result<Vec<u8>> {
            let file = root.join(path);
            ensure!(file.canonicalize()? == file, "symlink in source path");
            let meta = fs::metadata(&file)?;
            ensure!(
                meta.is_file() && meta.len() <= MAX_BYTES,
                "not a supported regular file"
            );
            Ok(fs::read(file)?)
        };
        let sources: Vec<_> = paths.par_iter().map(|&path| (path, read(path))).collect();
        for (path, source) in sources {
            input.source(path, source);
        }
        if let Some(name) = input.configure()? {
            input.source(&name, read(&name));
        }
        Ok(input)
    }

    // A custom allowlist need not have a recognized source extension.
    // Read it only from the input that declared it.
    fn configure(&mut self) -> Result<Option<String>> {
        if let Some(raw) = self.text.get(".kagami.toml") {
            self.config = KagamiConfig::parse(raw).context("invalid .kagami.toml")?;
        } else {
            ensure!(
                !self.paths.contains(".kagami.toml"),
                "cannot read .kagami.toml"
            );
        }
        if let Some(path) = &mut self.config.dead.allowlist {
            *path = normalize_rel_path(path);
            if !Path::new(path)
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
            {
                self.skipped
                    .insert("allowlist outside the selected checkout".into());
            } else if self.paths.contains(path) && !eligible(path) {
                return Ok(Some(path.clone()));
            }
        }
        Ok(None)
    }

    pub fn allowlist(&self) -> &str {
        self.config
            .dead
            .allowlist
            .as_deref()
            .unwrap_or(".deadcode-allowlist")
    }

    pub(super) fn select(&mut self, focus: &ResolvedPathFilter) -> Result<()> {
        let ignores = self.config.build_ignore_globset()?;
        let allowlist = self.allowlist().to_owned();
        if self.paths.contains(&allowlist) && !self.text.contains_key(&allowlist) {
            self.skipped
                .insert(format!("{allowlist}: cannot read allowlist"));
        }
        let selected = |path: &String| {
            path == ".kagami.toml"
                || path == &allowlist
                || (!ignores.is_match(path)
                    && (!is_vendored_rel_path(path) || !focus.is_empty() && focus.matches(path)))
        };
        self.text.retain(|path, _| selected(path));
        self.nonregular.retain(selected);
        for (path, reason) in std::mem::take(&mut self.read_errors) {
            if selected(&path) {
                self.skipped.insert(format!("{path}: {reason}"));
            }
        }
        Ok(())
    }

    // Paths without source text still affect link resolution. Hash them
    // too, including file kind and selection. Inputs cannot contain NUL.
    pub fn fingerprint(&self) -> [u8; 32] {
        let mut hash = blake3::Hasher::new();
        hash.update(b"source-evidence-v1\0");
        let mut paths: Vec<_> = self.paths.iter().collect();
        paths.sort_unstable();
        for path in paths {
            hash.update(path.as_bytes()).update(&[0]);
            if let Some(text) = self.text.get(path) {
                hash.update(b"T").update(text.as_bytes()).update(&[0]);
            } else {
                hash.update(if self.nonregular.contains(path) {
                    b"L"
                } else {
                    b"P"
                });
            }
        }
        hash.finalize().into()
    }
}

/// Preserve literal routes like [id] even when the file has been deleted
/// locally or only exists in the two historical inputs.
pub(super) fn scope(paths: &[String], a: &Input, b: &Input) -> Result<ResolvedPathFilter> {
    let mut exact = HashSet::new();
    let mut patterns = Vec::new();
    for path in paths {
        let path = normalize_rel_path(path);
        let dir = format!("{}/", path.trim_end_matches('/'));
        if a.paths.contains(&path) || b.paths.contains(&path) {
            exact.insert(path);
        } else if path.contains(['[', ']', '{', '}'])
            && a.paths.iter().chain(&b.paths).any(|f| f.starts_with(&dir))
        {
            patterns.push(format!("{}**", kagami::config::escape_glob_literal(&dir)));
        } else {
            patterns.push(path);
        }
    }
    let mut filter = kagami::config::resolve_path_filters(None, &patterns)?;
    if !exact.is_empty() {
        filter
            .exact
            .get_or_insert_with(Default::default)
            .extend(exact);
    }
    Ok(filter)
}
