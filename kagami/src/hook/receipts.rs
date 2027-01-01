//! Read only completed edits from the byte window after the last Stop.
use super::{Range, Visit};
use kagami::{
    config::{KagamiConfig, normalize_rel_path},
    model::Language,
    walker::detect_language,
};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub(super) struct Receipt {
    pub offset: u64,
    pub file: PathBuf,
    pub departure: Option<String>,
    pub ranges: Vec<Range>,
}

pub(super) fn relevant(path: &Path) -> bool {
    code(path) || source(path)
}

pub(super) fn source(path: &Path) -> bool {
    // Check the name, not the absolute path: a checkout may itself live
    // under .worktrees/. Source selection is relative to each root.
    if path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(crate::leftovers::eligible)
    {
        return true;
    }
    // An explicit root list can have any filename. Only its exact path,
    // not all files with the same extension, should advance the capture.
    let Some(root) = path
        .ancestors()
        .skip(1)
        .find(|dir| dir.join(".git").exists())
    else {
        return false;
    };
    root.join(".kagami.toml")
        .symlink_metadata()
        .is_ok_and(|m| m.is_file())
        && KagamiConfig::load(root)
            .ok()
            .and_then(|config| config.dead.allowlist)
            .is_some_and(|file| root.join(normalize_rel_path(&file)) == path)
}

pub(super) fn code(path: &Path) -> bool {
    match detect_language(path) {
        Some(Language::Markdown) => false,
        Some(_) => true,
        None => {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let ext = path
                .extension()
                .unwrap_or_default()
                .to_string_lossy()
                .to_ascii_lowercase();
            matches!(name.as_ref(), "Makefile" | "Dockerfile" | "Taskfile.yaml" | "Taskfile.yml")
                || "py pyi java kt kts c cc cpp cxx h hh hpp hxx cs rb scala lua zig ex exs zsh sql proto graphql gql vue astro html css less sass scss"
                    .split_ascii_whitespace().any(|e| e == ext)
        }
    }
}

fn range(part: &str) -> Option<Range> {
    let part = part.strip_prefix('L')?;
    let (lo, hi) = part.split_once("-L").unwrap_or((part, part));
    Some((lo.parse().ok()?, hi.parse().ok()?))
}

// A structured change receipt occupies a whole output block. Do not
// interpret a status listing or an arbitrary line of shell output as one.
fn block(text: &str) -> Option<Vec<(&str, Vec<Range>)>> {
    let text = match text.strip_prefix("Shell changed (mchanges:") {
        Some(rest) => rest.split_once("):")?.1.trim_start(),
        None => text,
    };
    let mut entries = Vec::new();
    for line in text.trim_end().lines() {
        if line.starts_with("unchanged ") || line.starts_with("... +") {
            continue;
        }
        let (code, raw) = line.split_once(' ')?;
        if !matches!(code, "A" | "M" | "D" | "R") || raw.starts_with(char::is_whitespace) {
            return None;
        }
        let mut file = raw;
        let mut ranges = Vec::new();
        if let Some((name, meta)) = raw.strip_suffix(')').and_then(|s| s.rsplit_once(" ("))
            && (meta.starts_with('+') || meta.starts_with("mode ") || meta == "binary")
        {
            file = name;
            if let Some((_, lines)) = meta.split_once(' ') {
                ranges.extend(lines.split(',').filter_map(range));
            }
        }
        if code == "R" {
            let (old, new) = file.split_once(" -> ")?;
            entries.push((old, Vec::new()));
            file = new;
        }
        entries.push((file, ranges));
    }
    Some(entries)
}

pub(super) fn read(path: &Path, visits: &[Visit], end: u64) -> io::Result<Vec<Receipt>> {
    let mut files = Vec::new();
    let Some(first) = visits.first() else {
        return Ok(files);
    };
    let mut pos = first.offset;
    if pos >= end {
        return Ok(files);
    }
    let mut input = File::open(path)?;
    input.seek(SeekFrom::Start(pos))?;
    let mut reader = BufReader::new(input.take(end - pos));
    let mut line = String::new();
    let mut pending = HashMap::new();
    loop {
        line.clear();
        let bytes = reader.read_line(&mut line)?;
        if bytes == 0 {
            break;
        }
        let visit = &visits[visits
            .partition_point(|v| v.offset <= pos)
            .saturating_sub(1)];
        let cwd = &visit.cwd;
        pos += bytes as u64;
        if ![
            "custom_tool_call_output",
            "FileChange",
            "patch_apply_end",
            "tool_use",
            "tool_result",
        ]
        .iter()
        .any(|tag| line.contains(tag))
        {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let mut record = |file: PathBuf, ranges| {
            if relevant(&file) {
                let file = file.canonicalize().unwrap_or(file);
                files.push(Receipt {
                    offset: pos,
                    departure: visit
                        .departure
                        .as_ref()
                        .filter(|(tree, _)| file.starts_with(tree))
                        .map(|(_, head)| head.clone()),
                    file,
                    ranges,
                });
            }
        };
        let p = &row["payload"];
        match (row["type"].as_str(), p["type"].as_str()) {
            (Some("response_item"), Some("custom_tool_call_output")) if p["success"] != false => {
                for item in p["output"].as_array().into_iter().flatten() {
                    if let Some(entries) = item["text"].as_str().and_then(block) {
                        for (name, ranges) in entries {
                            record(cwd.join(name), ranges);
                        }
                    }
                }
            }
            (Some("event_msg"), Some(kind)) => {
                let edit = match kind {
                    "patch_apply_end" if p["success"] == true => p,
                    "item_completed"
                        if p["item"]["type"] == "FileChange"
                            && p["item"]["status"] == "completed" =>
                    {
                        &p["item"]
                    }
                    _ => continue,
                };
                if let Some(changes) = edit["changes"].as_object() {
                    for (name, change) in changes {
                        record(cwd.join(name), Vec::new());
                        if let Some(dest) = change["move_path"].as_str() {
                            record(cwd.join(dest), Vec::new());
                        }
                    }
                }
            }
            _ => {
                for item in row["message"]["content"].as_array().into_iter().flatten() {
                    let input = &item["input"];
                    if row["type"] == "assistant"
                        && item["type"] == "tool_use"
                        && matches!(
                            item["name"].as_str(),
                            Some("Edit" | "Write" | "MultiEdit" | "NotebookEdit")
                        )
                        && let Some(id) = item["id"].as_str()
                        && let Some(name) = input["file_path"]
                            .as_str()
                            .or_else(|| input["notebook_path"].as_str())
                    {
                        let dir = row["cwd"].as_str().map(Path::new).unwrap_or(cwd);
                        pending.insert(id.to_owned(), dir.join(name));
                    } else if row["type"] == "user"
                        && item["type"] == "tool_result"
                        && let Some(id) = item["tool_use_id"].as_str()
                        && let Some(file) = pending.remove(id)
                        && item["is_error"] != true
                    {
                        record(file, Vec::new());
                    }
                }
            }
        }
    }
    Ok(files)
}
