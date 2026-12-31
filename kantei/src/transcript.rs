//! Optional, write-only diagnostics. A rollout is never a stage checkpoint.
use crate::auth::ResolvedAuth;
use crate::git;
use crate::pipeline::PreflightError;
use crate::runner::StageConfig;
use crate::types::TargetInfo;
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::fs::{File, OpenOptions};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;

#[derive(Debug, Default, Clone)]
pub struct Transcript(Option<Arc<Rollout>>);

#[derive(Debug)]
struct Rollout {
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

impl Transcript {
    pub async fn start(
        path: Option<&Path>,
        repo: &Path,
        target: &TargetInfo,
        command: &str,
        reserved: &[Option<&Path>],
    ) -> Result<Self> {
        let Some(path) = path else {
            return Ok(Self::default());
        };
        let open = async {
            let path = destination(path)?;
            ensure!(
                !path.starts_with(git::toplevel(repo)?),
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
            let mut file = opts.open(path).await?;
            let start = json!({
                "event":"start", "command":command, "version":env!("CARGO_PKG_VERSION"),
                "started_at":OffsetDateTime::now_utc().format(&Rfc3339)?,
                "base_sha":target.base_sha, "head_sha":target.head_sha,
            });
            file.write_all(format!("{start}\n").as_bytes()).await?;
            file.flush().await?;
            Ok::<_, anyhow::Error>(file)
        };
        let file = open
            .await
            .map_err(|err| PreflightError(format!("--transcript {}: {err:#}", path.display())))?;
        Ok(Self(Some(Arc::new(Rollout {
            start: Instant::now(),
            file: Mutex::new(Some(file)),
        }))))
    }

    // Record only the provider's final text. The start envelope contains
    // credentials, repository inputs and routing state, none of which belong here.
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
