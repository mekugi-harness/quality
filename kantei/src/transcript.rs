//! Diagnostic rollouts. Only the final report can seed a new review.
use crate::auth::ResolvedAuth;
use crate::git;
use crate::pipeline::PreflightError;
use crate::runner::StageConfig;
use crate::types::{ReviewReport, TargetInfo, Verdict};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::fs::{File, OpenOptions};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;

#[derive(Debug, Clone, clap::Args)]
pub struct TranscriptOptions {
    /// Choose a new private JSONL file outside the repository instead of the state directory
    #[arg(long, value_name = "PATH")]
    transcript: Option<PathBuf>,
    /// Do not save a rollout (default: $XDG_STATE_HOME/kantei/rollouts or ~/.local/state/kantei/rollouts)
    #[arg(long, conflicts_with = "transcript")]
    no_transcript: bool,
}

#[derive(Debug, Default, Clone)]
pub struct Transcript(Option<Arc<Rollout>>);

#[derive(Debug)]
struct Rollout {
    session_id: Option<String>,
    start: Instant,
    file: Mutex<Option<File>>,
}

// Canonicalize the existing parent, not the new file. Do not follow
// or replace an existing leaf, even if it is a dangling symlink.
fn destination(path: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(path)?;
    let dir = path
        .parent()
        .context("expected a file path")?
        .canonicalize()?;
    Ok(dir.join(path.file_name().context("expected a file name")?))
}

fn rollout_dir() -> Result<PathBuf> {
    let absolute = |key| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    let state = absolute("XDG_STATE_HOME")
        .or_else(|| absolute("HOME").map(|h| h.join(".local/state")))
        .context("no absolute XDG_STATE_HOME or HOME")?;
    Ok(state.join("kantei/rollouts"))
}

fn repository(repo: &Path) -> Result<PathBuf> {
    let common = git::git_stdout(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    Ok(Path::new(common.trim_end_matches('\n')).canonicalize()?)
}

pub fn previous(repo: &Path, id: &str) -> Result<ReviewReport> {
    // Lookup only local sessions, never caller-supplied paths or aliases.
    ensure!(
        !id.is_empty()
            && id.len() <= 180
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
            && !id.starts_with('.'),
        "expected a session ID"
    );
    let path = destination(&rollout_dir()?.join(format!("{id}.jsonl")))?;
    ensure!(
        !path.starts_with(git::toplevel(repo)?.canonicalize()?)
            && path.symlink_metadata()?.is_file(),
        "expected a private session outside the checkout"
    );
    let mut rows = std::io::BufReader::new(std::fs::File::open(path)?).lines();
    let start: Value = serde_json::from_str(&rows.next().context("empty session")??)?;
    ensure!(
        start["event"] == "start" && start["command"] == "run",
        "not a review session"
    );
    let mut last = None;
    for line in rows {
        last = Some(line?);
    }
    let mut end: Value = serde_json::from_str(&last.context("missing final report")?)?;
    ensure!(end["event"] == "report", "missing final report");
    let report: ReviewReport = serde_json::from_value(end["report"].take())?;
    ensure!(
        matches!(report.verdict, Verdict::Clean | Verdict::Blocking)
            && (report.verdict == Verdict::Clean) == report.blocking_findings.is_empty(),
        "session did not complete a clean or blocking review"
    );
    ensure!(
        start["head_sha"] == report.target.head_sha && start["base_sha"] == report.target.base_sha,
        "inconsistent session metadata"
    );
    let same_repo = match (start.get("session_id"), start.get("repository")) {
        (Some(Value::String(saved)), Some(Value::String(common))) => {
            ensure!(
                saved == id && report.session_id.as_deref() == Some(id),
                "inconsistent session ID"
            );
            Path::new(common) == repository(repo)?
        }
        // Older headers omit both keys. Accept only the default filename
        // produced from the recorded start time, head and process ID.
        (None, None) if report.session_id.is_none() => {
            let time = start["started_at"].as_str().context("missing start time")?;
            let prefix = format!(
                "{}-run-{:.12}-",
                time.replace(':', "-"),
                report.target.head_sha
            );
            ensure!(
                id.strip_prefix(&prefix)
                    .is_some_and(|pid| pid.parse::<u32>().is_ok()),
                "not a default review transcript"
            );
            report.target.repo == crate::runner::repo_display(repo)
        }
        _ => anyhow::bail!("not a reusable review session"),
    };
    ensure!(same_repo, "session belongs to another repository");
    let head = &report.target.head_sha;
    ensure!(
        matches!(head.len(), 40 | 64)
            && head.bytes().all(|b| b.is_ascii_hexdigit())
            && git::rev_parse(repo, head)?.as_ref() == Some(head),
        "session head is no longer available"
    );
    Ok(report)
}

async fn default_path(root: &Path, id: &str) -> Result<PathBuf> {
    let dir = rollout_dir()?;
    // Check the existing ancestor before creating even an empty directory.
    // This also catches a state path symlinked into the reviewed tree.
    let existing = dir
        .ancestors()
        .find(|p| p.exists())
        .context("no state directory ancestor")?;
    let suffix = dir.strip_prefix(existing)?;
    ensure!(
        !suffix
            .components()
            .any(|c| c == std::path::Component::ParentDir)
            && !existing.canonicalize()?.join(suffix).starts_with(root),
        "keep transcripts outside the reviewed repository"
    );
    let mut builder = tokio::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder
        .create(&dir)
        .await
        .with_context(|| format!("create {}", dir.display()))?;
    Ok(dir.join(format!("{id}.jsonl")))
}

impl TranscriptOptions {
    pub async fn start(
        &self,
        repo: &Path,
        target: &TargetInfo,
        command: &str,
        reserved: &[Option<&Path>],
    ) -> Result<Transcript> {
        if self.no_transcript {
            return Ok(Transcript::default());
        }
        let open = async {
            // Use the same canonical prefix as the destination, including
            // verbatim drive and UNC paths on Windows.
            let root = git::toplevel(repo)?.canonicalize()?;
            let now = OffsetDateTime::now_utc();
            let time = now.format(&Rfc3339)?;
            let id = format!("{:x}-{:x}", now.unix_timestamp_nanos(), std::process::id());
            let session_id = (command == "run" && self.transcript.is_none()).then(|| id.clone());
            let common = session_id.as_ref().map(|_| repository(repo)).transpose()?;
            let path = match &self.transcript {
                Some(path) => destination(path)?,
                None => destination(&default_path(&root, &id).await?)?,
            };
            ensure!(
                !path.starts_with(&root),
                "keep transcripts outside the reviewed repository"
            );
            for other in reserved.iter().flatten() {
                ensure!(
                    destination(other).ok().as_ref() != Some(&path),
                    "use a separate file for the transcript"
                );
            }
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            opts.mode(0o600);
            let mut file = opts
                .open(&path)
                .await
                .with_context(|| format!("create {}", path.display()))?;
            let start = json!({
                "session_id":session_id,"repository":common,
                "event":"start", "command":command, "version":env!("CARGO_PKG_VERSION"),
                "started_at":time, "base_sha":target.base_sha, "head_sha":target.head_sha,
            });
            file.write_all(format!("{start}\n").as_bytes()).await?;
            file.flush().await?;
            if self.transcript.is_none() {
                eprintln!("kantei: transcript: {}", path.display());
            }
            Ok::<_, anyhow::Error>(Transcript(Some(Arc::new(Rollout {
                session_id,
                start: Instant::now(),
                file: Mutex::new(Some(file)),
            }))))
        };
        match open.await {
            Ok(log) => Ok(log),
            Err(err) => {
                if let Some(path) = &self.transcript {
                    return Err(PreflightError(format!(
                        "--transcript {}: {err:#}",
                        path.display()
                    ))
                    .into());
                }
                eprintln!("kantei: cannot save default transcript: {err:#}");
                Ok(Transcript::default())
            }
        }
    }
}

impl Transcript {
    pub fn session_id(&self) -> Option<String> {
        self.0.as_ref()?.session_id.clone()
    }
    // Record the output contract, not the raw request: the envelope also
    // contains credentials, repository content and routing state.
    pub async fn request(&self, cfg: &StageConfig, key: &str, schema: &Value) {
        self.write(&cfg.auth, || {
            json!({
                "event":"request", "stage":cfg.stage, "key":key,
                "backend":cfg.auth.backend().as_str(), "model":cfg.model,
                "effort":cfg.thinking_effort, "service_tier":cfg.service_tier.as_cli_str(),
                "max_steps":cfg.max_steps,
                "response_schema":schema,
            })
        })
        .await;
    }

    pub async fn recovery(&self, cfg: &StageConfig, key: &str, reason: &str, remaining: usize) {
        self.write(&cfg.auth, || {
            json!({
                "event":"context_recovery","stage":cfg.stage,"key":key,
                "reason":reason,"remaining_steps":remaining,
            })
        })
        .await;
    }

    pub async fn turn(
        &self,
        cfg: &StageConfig,
        key: &str,
        input: u64,
        cached: Option<u64>,
        output: u64,
        cumulative: bool,
    ) {
        self.write(&cfg.auth, || {
            json!({
                "event":"turn", "stage":cfg.stage, "key":key,
                "input_tokens":input, "cached_input_tokens":cached,
                "output_tokens":output, "cumulative":cumulative,
            })
        })
        .await;
    }

    pub async fn response(
        &self,
        cfg: &StageConfig,
        key: &str,
        source: &str,
        text: &str,
        exhausted: bool,
    ) {
        self.write(&cfg.auth, || {
            json!({
                "event":"response", "stage":cfg.stage, "key":key, "source":source,
                "backend":cfg.auth.backend().as_str(), "model":cfg.model,
                "budget_exhausted":exhausted, "text":text,
            })
        })
        .await;
    }

    pub async fn report(&self, auth: &ResolvedAuth, report: &impl Serialize) {
        self.write(auth, || json!({"event":"report","report":report}))
            .await;
    }

    async fn write(&self, auth: &ResolvedAuth, event: impl FnOnce() -> Value) {
        let Some(log) = &self.0 else { return };
        let mut slot = log.file.lock().await;
        let Some(file) = slot.as_mut() else { return };
        let mut row = event();
        row["elapsed_ms"] = json!(log.start.elapsed().as_millis());
        let secrets = match auth {
            ResolvedAuth::Openai {
                api_key,
                auth_account_id,
                ..
            } => [Some(api_key.as_str()), Some(auth_account_id.as_str())],
            ResolvedAuth::Claude {
                api_key,
                auth_token,
                ..
            } => [api_key.as_deref(), auth_token.as_deref()],
        };
        for secret in secrets.into_iter().flatten().filter(|s| !s.is_empty()) {
            redact(&mut row, secret);
        }
        let result = async {
            file.write_all(format!("{row}\n").as_bytes()).await?;
            file.flush().await
        }
        .await;
        if let Err(err) = result {
            eprintln!("kantei: transcript stopped: {err}");
            *slot = None;
        }
    }
}

// A provider can echo credentials in a response or diagnostic. Redact
// values before encoding so quotes and escapes cannot corrupt the JSONL.
fn redact(value: &mut Value, secret: &str) {
    match value {
        Value::String(text) if text.contains(secret) => *text = text.replace(secret, "[REDACTED]"),
        Value::Object(map) => map.values_mut().for_each(|v| redact(v, secret)),
        Value::Array(items) => items.iter_mut().for_each(|v| redact(v, secret)),
        _ => {}
    }
}
