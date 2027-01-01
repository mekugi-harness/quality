//! Load the active conversation, not the model's reconstructed prompt.
mod claude;
mod codex;

use crate::auth;
use anyhow::{Context, Result, bail, ensure};
use ignore::WalkBuilder;
use serde::Serialize;
use serde_json::Value;
use std::env;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Harness {
    Codex,
    Claude,
    Antigravity,
}

#[derive(Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Role {
    User,
    Assistant,
}

#[derive(Serialize)]
pub(super) struct Message {
    /// JSONL line, so a reviewer can trace the quote without a second transcript.
    pub source: usize,
    pub role: Role,
    pub text: String,
    #[serde(skip_serializing_if = "str::is_empty")]
    selections: String,
}

pub(super) struct Rollout {
    pub harness: Harness,
    pub messages: Vec<Message>,
}

fn variable(key: &str) -> Option<String> {
    env::var(key).ok().filter(|id| !id.trim().is_empty())
}

impl Harness {
    fn current() -> Result<(Self, String)> {
        let claude = variable("CLAUDE_SESSION_ID");
        let code = variable("CLAUDE_CODE_SESSION_ID");
        ensure!(
            claude.is_none() || code.is_none() || claude == code,
            "conflicting CLAUDE_SESSION_ID and CLAUDE_CODE_SESSION_ID; unset the unrelated ID"
        );
        // Codex's session ID is shared by child threads. The thread ID,
        // when available, identifies the conversation that invoked us.
        let mut active = [
            (
                Self::Codex,
                variable("CODEX_THREAD_ID").or_else(|| variable("CODEX_SESSION_ID")),
            ),
            (Self::Claude, claude.or(code)),
            (Self::Antigravity, variable("AGY_SESSION_ID")),
        ]
        .into_iter()
        .filter_map(|(h, id)| id.map(|id| (h, id)));
        let (harness, id) = active.next().context(
            "no active session; run inside Codex (CODEX_THREAD_ID or CODEX_SESSION_ID), \
             Claude Code (CLAUDE_SESSION_ID or CLAUDE_CODE_SESSION_ID) or Antigravity (AGY_SESSION_ID)"
        )?;
        ensure!(
            active.next().is_none(),
            "multiple active harnesses; unset the unrelated session IDs"
        );
        ensure!(
            Path::new(&id).file_name() == Some(id.as_ref()),
            "invalid session ID"
        );
        Ok((harness, id))
    }

    fn path(self, id: &str) -> Result<PathBuf> {
        let (root, depth) = match self {
            Self::Codex => (
                auth::codex_config_dir()
                    .context("set CODEX_HOME or HOME")?
                    .join("sessions"),
                4,
            ),
            Self::Claude => (
                auth::claude_config_dir()
                    .context("set CLAUDE_CONFIG_DIR or HOME")?
                    .join("projects"),
                2,
            ),
            Self::Antigravity => {
                return Ok(PathBuf::from(variable("HOME").context("set HOME")?)
                    .join(".gemini/antigravity-cli/brain")
                    .join(id)
                    .join(".system_generated/logs/transcript_full.jsonl"));
            }
        };
        // A session may change working directories or worktrees. Search by
        // identity only, without applying ignore rules or following links.
        let name = format!("{id}.jsonl");
        let mut found = None;
        for entry in WalkBuilder::new(&root)
            .standard_filters(false)
            .max_depth(Some(depth))
            .build()
        {
            let entry = entry?;
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let filename = entry.file_name().to_string_lossy();
            let matches = match self {
                Self::Codex => {
                    filename.starts_with("rollout-")
                        && filename
                            .strip_suffix(&name)
                            .is_some_and(|p| p.ends_with('-'))
                }
                _ => filename == name,
            };
            if matches {
                ensure!(
                    found.is_none(),
                    "multiple session rollouts in {}",
                    root.display()
                );
                found = Some(entry.into_path());
            }
        }
        found.with_context(|| format!("active session not found in {}", root.display()))
    }
}

impl Rollout {
    pub fn load() -> Result<Self> {
        let (harness, id) = Harness::current()?;
        let path = harness.path(&id)?;
        let file = File::open(&path).with_context(|| format!("open rollout {}", path.display()))?;
        // Bound the read to the snapshot at invocation, even on an active thread.
        let len = file.metadata()?.len();
        let mut reader = BufReader::new(file.take(len));
        let mut messages = Vec::new();
        let mut codex = codex::Codex::default();
        let mut claude = claude::Claude::default();
        let mut row = String::new();
        for source in 1.. {
            row.clear();
            if reader
                .read_line(&mut row)
                .with_context(|| format!("read rollout line {source}"))?
                == 0
            {
                break;
            }
            if row.trim().is_empty() {
                continue;
            }
            let record: Value = serde_json::from_str(&row)
                .with_context(|| format!("invalid rollout JSON at line {source}"))?;
            let message = match harness {
                Harness::Codex => codex.read(&record, source, &id, &mut messages)?,
                Harness::Claude => {
                    claude.read(&record, source);
                    continue;
                }
                Harness::Antigravity => antigravity(&record, source)?,
            };
            if let Some(message) = message {
                messages.push(message);
            }
        }
        if matches!(harness, Harness::Claude) {
            messages = claude.messages()?;
        }
        ensure!(
            messages.iter().any(|m| m.role == Role::User),
            "no user text in active session rollout"
        );
        Ok(Self { harness, messages })
    }
}

fn message(source: usize, role: Role, mut text: String) -> Option<Message> {
    // A selection is quoted material, not a claim by the user.
    let selections = if role == Role::User
        && let Some(index) = text.find("\n\n---\nUser selections:\n")
    {
        text.split_off(index)
    } else {
        String::new()
    };
    (!text.trim().is_empty()).then_some(Message {
        source,
        role,
        text,
        selections,
    })
}

fn text_part(part: &Value) -> Option<&str> {
    match part["type"].as_str()? {
        "text" | "Text" | "input_text" | "output_text" => part["text"].as_str(),
        _ => None,
    }
}

fn content(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        return text.to_owned();
    }
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(text_part)
        .collect()
}

// A human's selected labels and notes are citable. The questions and
// unselected options explain the answer, but are not the user's words.
#[derive(Default)]
struct Answers {
    text: String,
    selections: Vec<Value>,
}

impl Answers {
    fn add<'a>(&mut self, question: &Value, words: impl IntoIterator<Item = &'a str>) {
        let words: Vec<_> = words.into_iter().filter(|s| !s.trim().is_empty()).collect();
        if words.is_empty() {
            return;
        }
        if !self.text.is_empty() {
            self.text.push('\n');
        }
        self.text.push_str(&words.join("\n"));
        self.selections
            .push(serde_json::json!({"prompt": question, "answers": words}));
    }

    fn message(self, source: usize) -> Option<Message> {
        let mut msg = message(source, Role::User, self.text)?;
        if !self.selections.is_empty() {
            msg.selections = Value::Array(self.selections).to_string();
        }
        Some(msg)
    }
}

fn antigravity(record: &Value, source: usize) -> Result<Option<Message>> {
    let role = match record["type"].as_str() {
        Some("USER_INPUT") => Role::User,
        Some("PLANNER_RESPONSE") => Role::Assistant,
        _ => return Ok(None),
    };
    if record["truncated_fields"]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v == "content"))
    {
        bail!("truncated session message at line {source}");
    }
    let text = record["content"].as_str().unwrap_or_default();
    let text = if role == Role::User
        && let Some(body) = text.strip_prefix("<USER_REQUEST>")
    {
        let (body, _) = body
            .rsplit_once("</USER_REQUEST>")
            .context("incomplete user request")?;
        let body = body.strip_prefix('\n').unwrap_or(body);
        body.strip_suffix('\n').unwrap_or(body)
    } else {
        text
    };
    Ok(message(source, role, text.to_owned()))
}
