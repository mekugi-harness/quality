use crate::stage_cache;
use anyhow::{Context, Result, bail};
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_POOL_SLOTS: usize = 16;
const REPRO_REPO_MARKER: &str = ".repo";
const REPRO_LAST_USED_MARKER: &str = ".last-used";
const CACHE_LAST_PRUNE_MARKER: &str = ".last-prune";
const CACHE_PRUNE_INTERVAL: Duration = Duration::from_secs(60 * 60);
const DEFAULT_REPRO_TARGET_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const DEFAULT_REPRO_TARGET_MAX_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const DEFAULT_STAGE_CACHE_MAX_AGE: Duration = Duration::from_secs(14 * 24 * 60 * 60);
const DEFAULT_STAGE_CACHE_MAX_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub struct ReproCachePolicy {
    pub max_age: Duration,
    pub max_bytes: u64,
}

impl Default for ReproCachePolicy {
    fn default() -> Self {
        let max_bytes = std::env::var("KANTEI_REPRO_CACHE_MAX_BYTES")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_REPRO_TARGET_MAX_BYTES);
        Self {
            max_age: DEFAULT_REPRO_TARGET_MAX_AGE,
            max_bytes,
        }
    }
}

const GIT_LOCAL_ENV_VARS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_PREFIX",
];

struct SlotLock(File);

impl Drop for SlotLock {
    fn drop(&mut self) {
        // A concurrent fork can hold a copy of the descriptor until exec.
        // Closing our copy alone would leave the slot locked in the meantime.
        let _ = self.0.unlock();
    }
}

pub struct BuildCacheLease {
    root: PathBuf,
    path: PathBuf,
    lock_path: PathBuf,
    ephemeral: bool,
    policy: ReproCachePolicy,
    lock: Option<SlotLock>,
}

impl BuildCacheLease {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for BuildCacheLease {
    fn drop(&mut self) {
        if self.ephemeral {
            let _ = std::fs::remove_dir_all(&self.path);
            let _ = std::fs::remove_file(&self.lock_path);
            drop(self.lock.take());
        } else {
            touch_marker(&self.path.join(REPRO_LAST_USED_MARKER));
            drop(self.lock.take());
        }
        prune_repro_targets(&self.root, self.policy);
    }
}

pub struct WorktreeLease {
    repo: PathBuf,
    path: PathBuf,
    lock: Option<SlotLock>,
}

impl WorktreeLease {
    pub fn path(&self) -> &Path {
        &self.path
    }

    // Only stable, locked slots may retain build state. Ephemeral paths
    // would create an unbounded collection of single-use caches.
    pub fn acquire_build_cache(&self) -> Option<BuildCacheLease> {
        self.lock.as_ref()?;
        let repro_root = stage_cache::kantei_cache_root()?.join("repro-targets");
        acquire_build_cache_in(&self.repo, &repro_root, ReproCachePolicy::default())
    }
}

fn detect_git_common_dir(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    let meta = std::fs::metadata(&dot_git).ok()?;
    if meta.is_dir() {
        return Some(std::fs::canonicalize(&dot_git).unwrap_or(dot_git));
    }
    if !meta.is_file() {
        return None;
    }
    let text = std::fs::read_to_string(&dot_git).ok()?;
    let gitdir_raw = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("gitdir:"))?
        .trim();
    if gitdir_raw.is_empty() {
        return None;
    }
    let gitdir_path = {
        let p = PathBuf::from(gitdir_raw);
        if p.is_absolute() { p } else { root.join(p) }
    };
    let commondir_file = gitdir_path.join("commondir");
    if let Ok(common_raw) = std::fs::read_to_string(&commondir_file) {
        let trimmed = common_raw.trim();
        if !trimmed.is_empty() {
            let cp = PathBuf::from(trimmed);
            let resolved = if cp.is_absolute() {
                cp
            } else {
                gitdir_path.join(cp)
            };
            return Some(std::fs::canonicalize(&resolved).unwrap_or(resolved));
        }
    }
    Some(std::fs::canonicalize(&gitdir_path).unwrap_or(gitdir_path))
}

fn touch_marker(marker: &Path) {
    if let Ok(meta) = std::fs::symlink_metadata(marker) {
        if meta.file_type().is_symlink() {
            return;
        }
        if let Ok(file) = OpenOptions::new().write(true).open(marker) {
            let _ = file.set_modified(SystemTime::now());
            return;
        }
    }
    let _ = std::fs::write(marker, b"");
}

pub fn acquire_build_cache_in(
    repo: &Path,
    repro_root: &Path,
    policy: ReproCachePolicy,
) -> Option<BuildCacheLease> {
    if std::fs::create_dir_all(repro_root).is_err() {
        return None;
    }
    let repo_canon = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
    let common_dir = detect_git_common_dir(&repo_canon).unwrap_or(repo_canon);
    let common_hash = stage_cache::hash_str(&common_dir.to_string_lossy());
    let repo_key = &common_hash[..16];

    for slot in 0..MAX_POOL_SLOTS {
        let dir_name = format!("{repo_key}-slot-{slot}");
        let lock_path = repro_root.join(format!(".{dir_name}.lock"));
        let Ok(file) = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
        else {
            continue;
        };
        if file.try_lock().is_ok() {
            let lock = SlotLock(file);
            let slot_dir = repro_root.join(&dir_name);
            if std::fs::create_dir_all(&slot_dir).is_err() {
                drop(lock);
                return None;
            }
            let repo_marker = slot_dir.join(REPRO_REPO_MARKER);
            if std::fs::symlink_metadata(&repo_marker).is_err() {
                let _ = std::fs::write(&repo_marker, common_dir.to_string_lossy().as_bytes());
            }
            touch_marker(&slot_dir.join(REPRO_LAST_USED_MARKER));
            prune_repro_targets(repro_root, policy);
            return Some(BuildCacheLease {
                root: repro_root.to_path_buf(),
                path: slot_dir,
                lock_path,
                // Keep at most one persistent target dir (slot-0) per repo;
                // concurrent overflow slots are disposable and removed on drop.
                ephemeral: slot > 0,
                policy,
                lock: Some(lock),
            });
        }
    }
    None
}

pub fn prune_kantei_caches_if_due() {
    let Some(root) = stage_cache::kantei_cache_root() else {
        return;
    };
    if !root.is_dir() {
        return;
    }
    let marker = root.join(CACHE_LAST_PRUNE_MARKER);
    if let Ok(meta) = std::fs::symlink_metadata(&marker) {
        if meta.file_type().is_symlink() {
            return;
        }
        if let Ok(modified) = meta.modified()
            && SystemTime::now()
                .duration_since(modified)
                .is_ok_and(|age| age < CACHE_PRUNE_INTERVAL)
        {
            return;
        }
    }
    touch_marker(&marker);
    prune_repro_targets(&root.join("repro-targets"), ReproCachePolicy::default());
    stage_cache::prune_stages_dir(
        &root.join("stages"),
        DEFAULT_STAGE_CACHE_MAX_AGE,
        DEFAULT_STAGE_CACHE_MAX_BYTES,
    );
}

pub fn prune_repro_targets(repro_root: &Path, policy: ReproCachePolicy) {
    let Ok(entries) = std::fs::read_dir(repro_root) else {
        return;
    };
    let now = SystemTime::now();
    let mut locked_bytes: u64 = 0;
    let mut unlocked_bytes: u64 = 0;
    let mut candidates: Vec<(PathBuf, PathBuf, u64, SystemTime)> = Vec::new();
    let mut lock_files: Vec<(String, PathBuf)> = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if let Some(stem) = name.strip_prefix('.').and_then(|n| n.strip_suffix(".lock")) {
            if meta.is_file() {
                lock_files.push((stem.to_string(), path));
            }
            continue;
        }
        if !meta.is_dir() {
            continue;
        }

        let lock_path = repro_root.join(format!(".{name}.lock"));
        let lock_file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .ok();
        let Some(lock_file) = lock_file else {
            continue;
        };
        if lock_file.try_lock().is_err() {
            // Actively held by another kantei process; count its size but never touch it.
            locked_bytes = locked_bytes.saturating_add(dir_size_bytes(&path));
            continue;
        }
        let guard = SlotLock(lock_file);

        if repo_marker_missing(&path.join(REPRO_REPO_MARKER)) {
            let _ = std::fs::remove_dir_all(&path);
            let _ = std::fs::remove_file(&lock_path);
            drop(guard);
            continue;
        }
        let last_used = repro_slot_last_used(&path, meta.modified().unwrap_or(UNIX_EPOCH));
        if now
            .duration_since(last_used)
            .is_ok_and(|age| age > policy.max_age)
        {
            let _ = std::fs::remove_dir_all(&path);
            let _ = std::fs::remove_file(&lock_path);
            drop(guard);
            continue;
        }

        let size = dir_size_bytes(&path);
        unlocked_bytes = unlocked_bytes.saturating_add(size);
        candidates.push((path, lock_path, size, last_used));
        drop(guard);
    }

    let mut total_bytes = locked_bytes.saturating_add(unlocked_bytes);
    if total_bytes > policy.max_bytes {
        candidates.sort_by_key(|(_, _, _, last_used)| *last_used);
        for (path, lock_path, size, _) in candidates {
            if total_bytes <= policy.max_bytes {
                break;
            }
            let Ok(lock_file) = OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(&lock_path)
            else {
                continue;
            };
            if lock_file.try_lock().is_err() {
                continue;
            }
            let guard = SlotLock(lock_file);
            if std::fs::remove_dir_all(&path).is_ok() {
                let _ = std::fs::remove_file(&lock_path);
                total_bytes = total_bytes.saturating_sub(size);
            }
            drop(guard);
        }
    }

    for (stem, lock_path) in lock_files {
        if repro_root.join(&stem).exists() {
            continue;
        }
        if let Ok(file) = OpenOptions::new().read(true).write(true).open(&lock_path)
            && file.try_lock().is_ok()
        {
            let guard = SlotLock(file);
            let _ = std::fs::remove_file(&lock_path);
            drop(guard);
        }
    }
}

fn repo_marker_missing(marker: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(marker) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return false;
    }
    let Ok(raw) = std::fs::read_to_string(marker) else {
        return false;
    };
    let trimmed = raw.trim();
    !trimmed.is_empty() && !Path::new(trimmed).exists()
}

fn repro_slot_last_used(dir: &Path, fallback: SystemTime) -> SystemTime {
    let marker = dir.join(REPRO_LAST_USED_MARKER);
    if let Ok(meta) = std::fs::symlink_metadata(&marker)
        && !meta.file_type().is_symlink()
        && let Ok(modified) = meta.modified()
    {
        return modified;
    }
    fallback
}

fn dir_size_bytes(root: &Path) -> u64 {
    let mut total: u64 = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

impl Drop for WorktreeLease {
    fn drop(&mut self) {
        if let Err(err) = remove_checkout(&self.repo, &self.path) {
            eprintln!(
                "kantei: cannot remove worktree {}: {err:#}",
                self.path.display()
            );
        }
        drop(self.lock.take());
    }
}

fn remove_checkout(repo: &Path, path: &Path) -> Result<()> {
    if path.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
        std::fs::remove_file(path)?;
        return Ok(());
    }
    if path.canonicalize().is_ok_and(|p| p == repo) {
        bail!("refusing to remove the repository root");
    }
    let out = git_cmd(repo)
        .args(["worktree", "remove", "--force"])
        .arg(path)
        .output()
        .context("spawn git worktree remove")?;
    if !out.status.success() && path.join(".git").exists() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    if path.try_exists()? {
        std::fs::remove_dir_all(path)?;
    }
    Ok(())
}

pub(crate) fn git_cmd(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    for var in GIT_LOCAL_ENV_VARS {
        cmd.env_remove(var);
    }
    cmd.arg("-C").arg(dir);
    cmd
}

fn is_worktrees_dir_gitignored(repo: &Path) -> bool {
    // Check a probe path inside `.worktrees/` so directory-only gitignore rules
    // (like `/.worktrees/`) match even before `.worktrees/` exists on disk.
    git_cmd(repo)
        .args(["check-ignore", "-q", ".worktrees/probe"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn resolve_pool_root(repo: &Path) -> Option<PathBuf> {
    if is_worktrees_dir_gitignored(repo) {
        return Some(repo.join(".worktrees"));
    }
    let cache_root = stage_cache::kantei_cache_root()?;
    let repo_hash = stage_cache::hash_str(&repo.to_string_lossy());
    Some(cache_root.join("worktrees").join(repo_hash))
}

fn create_detached_worktree_at(
    repo: &Path,
    wt_path: &Path,
    sha: &str,
    deadline: Option<Instant>,
) -> Result<()> {
    if deadline.is_some_and(|d| d <= Instant::now()) {
        bail!("repro timeout before checkout");
    }
    // Replace a missing checkout's stale registration without pruning other worktrees.
    let mut git = git_cmd(repo);
    git.args([
        "-c",
        "core.hooksPath=/dev/null",
        "worktree",
        "add",
        "--detach",
        "--force",
    ])
    .arg(wt_path)
    .arg(sha);
    let out = match deadline {
        Some(end) => crate::process::group_output(&mut git, Some(end)),
        None => git.output(),
    };
    if out
        .as_ref()
        .is_err_and(|err| err.kind() == std::io::ErrorKind::TimedOut)
    {
        // An interrupted add can leave our checkout locked as "initializing".
        // Only unlock the path we just created, while still holding its lease.
        let _ = git_cmd(repo)
            .args(["worktree", "unlock"])
            .arg(wt_path)
            .output();
        remove_checkout(repo, wt_path)?;
        bail!("repro timed out during checkout");
    }
    let out = out.context("spawn git worktree add")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// Acquires a disposable detached worktree at a stable, locked path.
///
/// Uses `<repo>/.worktrees` when `.worktrees` is gitignored, otherwise places
/// pooled slots under `$XDG_CACHE_HOME/kantei/worktrees/<repo_hash>` so the
/// repository working tree stays untouched. Falls back to an ephemeral worktree
/// removed on drop if all pool slots are simultaneously locked or no cache dir
/// is available.
pub fn acquire_slot(repo: &Path, kind: &str, sha: &str) -> Result<WorktreeLease> {
    acquire_slot_until(repo, kind, sha, None)
}

pub fn acquire_slot_until(
    repo: &Path,
    kind: &str,
    sha: &str,
    deadline: Option<Instant>,
) -> Result<WorktreeLease> {
    let repo_canon = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
    if let Some(pool_root) = resolve_pool_root(&repo_canon) {
        return acquire_slot_in(&repo_canon, &pool_root, kind, sha, deadline);
    }
    let wt_root = repo_canon.join(".worktrees");
    acquire_ephemeral_in(&repo_canon, &wt_root, kind, sha, deadline)
}

pub fn acquire_slot_in(
    repo: &Path,
    pool_root: &Path,
    kind: &str,
    sha: &str,
    deadline: Option<Instant>,
) -> Result<WorktreeLease> {
    let repo_canon = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
    std::fs::create_dir_all(pool_root)
        .with_context(|| format!("create worktree pool dir {}", pool_root.display()))?;

    for slot in 0..MAX_POOL_SLOTS {
        let lock_path = pool_root.join(format!(".kantei-{kind}-slot-{slot}.lock"));
        let Ok(file) = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
        else {
            continue;
        };
        match file.try_lock() {
            Ok(()) => {
                let lock = SlotLock(file);
                let slot_path = pool_root.join(format!("kantei-{kind}-slot-{slot}"));
                // Recover a slot retained by older versions or an interrupted run.
                if slot_path.symlink_metadata().is_ok() {
                    remove_checkout(&repo_canon, &slot_path)?;
                }
                create_detached_worktree_at(&repo_canon, &slot_path, sha, deadline)?;
                return Ok(WorktreeLease {
                    repo: repo_canon,
                    path: slot_path,
                    lock: Some(lock),
                });
            }
            Err(TryLockError::WouldBlock) => continue,
            Err(TryLockError::Error(_)) => continue,
        }
    }

    acquire_ephemeral_in(&repo_canon, pool_root, kind, sha, deadline)
}

pub(crate) fn acquire_ephemeral_in(
    repo_canon: &Path,
    wt_root: &Path,
    kind: &str,
    sha: &str,
    deadline: Option<Instant>,
) -> Result<WorktreeLease> {
    std::fs::create_dir_all(wt_root).with_context(|| format!("create {}", wt_root.display()))?;
    let run_id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let wt_path = wt_root.join(format!("kantei-{kind}-tmp-{}-{run_id}", std::process::id()));
    create_detached_worktree_at(repo_canon, &wt_path, sha, deadline)?;
    Ok(WorktreeLease {
        repo: repo_canon.to_path_buf(),
        path: wt_path,
        lock: None,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn make_temp_repo(label: &str) -> (PathBuf, String, String) {
        let uniq = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "kantei-wt-pool-{label}-{}-{uniq}",
            std::process::id()
        ));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join(".gitignore"), ".worktrees/\n.cache-dir/\n").unwrap();
        std::fs::write(dir.join("src/lib.rs"), "pub fn v() -> u32 { 1 }\n").unwrap();
        let run = |args: &[&str]| {
            let out = git_cmd(&dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        run(&["init"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        run(&["add", "."]);
        run(&["commit", "-m", "v1"]);
        let sha1 = run(&["rev-parse", "HEAD"]);

        std::fs::write(dir.join("src/lib.rs"), "pub fn v() -> u32 { 2 }\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "v2"]);
        let sha2 = run(&["rev-parse", "HEAD"]);
        (dir, sha1, sha2)
    }

    #[test]
    fn test_disposable_checkout_reuses_slot_path() {
        let (repo, sha1, sha2) = make_temp_repo("remove-ignored");
        let pool_root = repo.join(".worktrees");

        let first_path = pool_root.join("kantei-repro-head-slot-0");
        let cache = first_path.join(".cache-dir");
        let stale = cache.join("stale-runner");

        assert!(acquire_slot_until(&repo, "repro-head", &sha1, Some(Instant::now())).is_err());
        assert!(!first_path.exists());
        let lease = acquire_slot_in(&repo, &pool_root, "repro-head", &sha1, None).unwrap();
        assert_eq!(lease.path(), first_path);
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(&stale, "old").unwrap();

        // Model a concurrent fork holding the same open file until exec.
        let inherited = lease.lock.as_ref().unwrap().0.try_clone().unwrap();
        drop(lease);
        assert!(!first_path.try_exists().unwrap());

        // Also exercise cleanup on acquisition if a previous run left files behind.
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(&stale, "left behind").unwrap();
        let lease2 = acquire_slot_in(&repo, &pool_root, "repro-head", &sha2, None).unwrap();
        assert_eq!(lease2.path(), first_path.as_path());
        assert!(!stale.try_exists().unwrap());
        drop(inherited);
        drop(lease2);

        // A removed directory can still have a Git registration.
        create_detached_worktree_at(&repo, &first_path, &sha1, None).unwrap();
        std::fs::remove_dir_all(&first_path).unwrap();
        let recovered = acquire_slot_in(&repo, &pool_root, "repro-head", &sha2, None).unwrap();
        assert_eq!(recovered.path(), first_path);
        drop(recovered);

        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn test_concurrent_leases_use_distinct_slots_and_release() {
        let (repo, sha1, sha2) = make_temp_repo("concurrent");
        let pool_root = repo.join(".worktrees");

        let lease0 = acquire_slot_in(&repo, &pool_root, "gates", &sha1, None).unwrap();
        let lease1 = acquire_slot_in(&repo, &pool_root, "gates", &sha2, None).unwrap();
        assert!(lease0.path().ends_with("kantei-gates-slot-0"));
        assert!(lease1.path().ends_with("kantei-gates-slot-1"));
        assert_ne!(lease0.path(), lease1.path());
        let repro_root = repo.join(".repro-cache-test");
        let cache0 =
            acquire_build_cache_in(&repo, &repro_root, ReproCachePolicy::default()).unwrap();
        let cache1 =
            acquire_build_cache_in(&repo, &repro_root, ReproCachePolicy::default()).unwrap();
        let cache0_path = cache0.path().to_path_buf();
        let cache1_path = cache1.path().to_path_buf();
        assert!(!cache0_path.starts_with(lease0.path()));
        assert_ne!(cache0_path, cache1_path);

        drop(cache0);
        drop(lease0);
        assert!(lease1.path().join("src/lib.rs").is_file());
        let lease_reused = acquire_slot_in(&repo, &pool_root, "gates", &sha2, None).unwrap();
        assert!(lease_reused.path().ends_with("kantei-gates-slot-0"));
        let cache_reused =
            acquire_build_cache_in(&repo, &repro_root, ReproCachePolicy::default()).unwrap();
        assert_eq!(cache0_path, cache_reused.path());
        drop(cache_reused);
        drop(cache1);
        assert!(
            !cache1_path.exists(),
            "disposable concurrent overflow slot must be removed on drop"
        );
        drop(lease_reused);
        drop(lease1);

        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn test_corrupted_slot_recovers_automatically() {
        let (repo, sha1, _sha2) = make_temp_repo("corrupt");
        let pool_root = repo.join(".worktrees");
        let corrupt_slot = pool_root.join("kantei-gates-slot-0");
        std::fs::create_dir_all(&corrupt_slot).unwrap();
        std::fs::write(corrupt_slot.join("junk.txt"), "broken").unwrap();

        let lease = acquire_slot_in(&repo, &pool_root, "gates", &sha1, None).unwrap();
        assert_eq!(lease.path(), corrupt_slot.as_path());
        assert!(!corrupt_slot.join("junk.txt").exists());
        assert!(corrupt_slot.join("src/lib.rs").exists());
        drop(lease);

        let _ = std::fs::remove_dir_all(&repo);
    }

    #[cfg(unix)]
    #[test]
    fn test_symlink_slot_pointing_to_repo_is_unlinked_without_touching_repo() {
        let (repo, sha1, _sha2) = make_temp_repo("symlink");
        let pool_root = repo.join(".worktrees");
        std::fs::create_dir_all(&pool_root).unwrap();
        let slot = pool_root.join("kantei-gates-slot-0");
        std::fs::write(repo.join("untracked-user-work.txt"), "keep me").unwrap();
        std::os::unix::fs::symlink(&repo, &slot).unwrap();

        let lease = acquire_slot_in(&repo, &pool_root, "gates", &sha1, None).unwrap();
        assert!(!slot.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(
            std::fs::read_to_string(repo.join("untracked-user-work.txt")).unwrap(),
            "keep me",
            "user repo must never be reset or cleaned through a slot symlink"
        );
        drop(lease);

        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn test_is_worktrees_dir_gitignored_matches_dir_only_rule_before_dir_exists() {
        let (repo, _sha1, _sha2) = make_temp_repo("ignore-check");
        assert!(!repo.join(".worktrees").exists());
        assert!(
            is_worktrees_dir_gitignored(&repo),
            "/.worktrees/ rule must match before .worktrees directory is created"
        );
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn test_linked_worktrees_share_repro_target_slots() {
        let (repo, sha1, _sha2) = make_temp_repo("shared-target");
        let linked = repo.join(".worktrees/linked-wt");
        create_detached_worktree_at(&repo, &linked, &sha1, None).unwrap();
        let repro_root = repo.join(".repro-targets-test");
        let policy = ReproCachePolicy {
            max_age: Duration::from_secs(3600),
            max_bytes: 1024 * 1024,
        };

        let lease_main = acquire_build_cache_in(&repo, &repro_root, policy).unwrap();
        let main_slot = lease_main.path().to_path_buf();
        // Concurrent acquisition from a linked worktree gets disposable slot-1 instead of contending.
        let lease_linked_concurrent = acquire_build_cache_in(&linked, &repro_root, policy).unwrap();
        let overflow_slot = lease_linked_concurrent.path().to_path_buf();
        assert_ne!(main_slot, overflow_slot);
        drop(lease_linked_concurrent);
        assert!(
            !overflow_slot.exists(),
            "concurrent overflow slot should be deleted immediately on drop"
        );
        drop(lease_main);

        // Once released, the linked worktree reuses the single persistent slot-0.
        let lease_linked = acquire_build_cache_in(&linked, &repro_root, policy).unwrap();
        assert_eq!(main_slot, lease_linked.path());
        drop(lease_linked);

        let _ = remove_checkout(&repo, &linked);
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn test_prune_repro_targets_evicts_dead_repos_stale_and_lru_while_keeping_locked() {
        let (repo, _sha1, _sha2) = make_temp_repo("prune-targets");
        let repro_root = repo.join(".repro-prune-test");
        std::fs::create_dir_all(&repro_root).unwrap();

        // 1. Dead repo slot (marker points to missing directory) -> removed immediately.
        let dead_slot = repro_root.join("deadrepo-repro-head-slot-0");
        std::fs::create_dir_all(&dead_slot).unwrap();
        std::fs::write(
            dead_slot.join(REPRO_REPO_MARKER),
            "/nonexistent/kantei-repo",
        )
        .unwrap();
        std::fs::write(dead_slot.join("artifact.bin"), vec![0u8; 64]).unwrap();

        // 2. Legacy untracked slot older than max_age -> removed by TTL.
        let legacy_slot = repro_root.join("0123456789abcdef0123456789abcdef");
        std::fs::create_dir_all(&legacy_slot).unwrap();
        let legacy_file = legacy_slot.join(REPRO_LAST_USED_MARKER);
        std::fs::write(&legacy_file, b"").unwrap();
        let old_time = SystemTime::now() - Duration::from_secs(7200);
        OpenOptions::new()
            .write(true)
            .open(&legacy_file)
            .unwrap()
            .set_modified(old_time)
            .unwrap();

        // 3. Two live slots: older one should be evicted by LRU size cap, newer one kept.
        let older_live = repro_root.join("live-older-slot-0");
        std::fs::create_dir_all(&older_live).unwrap();
        std::fs::write(
            older_live.join(REPRO_REPO_MARKER),
            repo.to_string_lossy().as_bytes(),
        )
        .unwrap();
        std::fs::write(older_live.join("data.bin"), vec![1u8; 200]).unwrap();
        let older_marker = older_live.join(REPRO_LAST_USED_MARKER);
        std::fs::write(&older_marker, b"").unwrap();
        OpenOptions::new()
            .write(true)
            .open(&older_marker)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(120))
            .unwrap();

        let newer_live = repro_root.join("live-newer-slot-0");
        std::fs::create_dir_all(&newer_live).unwrap();
        std::fs::write(
            newer_live.join(REPRO_REPO_MARKER),
            repo.to_string_lossy().as_bytes(),
        )
        .unwrap();
        std::fs::write(newer_live.join("data.bin"), vec![2u8; 200]).unwrap();
        touch_marker(&newer_live.join(REPRO_LAST_USED_MARKER));

        // 4. Actively locked slot must never be deleted even when over budget.
        let active_policy = ReproCachePolicy {
            max_age: Duration::from_secs(3600),
            max_bytes: 250,
        };
        let active = acquire_build_cache_in(&repo, &repro_root, active_policy).unwrap();
        std::fs::write(active.path().join("big.bin"), vec![3u8; 200]).unwrap();

        prune_repro_targets(&repro_root, active_policy);

        assert!(!dead_slot.exists(), "dead repo slot should be removed");
        assert!(!legacy_slot.exists(), "stale legacy slot should be removed");
        assert!(
            !older_live.exists(),
            "older unlocked slot should be evicted by LRU size cap"
        );
        assert!(
            active.path().exists(),
            "actively locked slot must never be evicted"
        );

        drop(active);
        let _ = std::fs::remove_dir_all(&repo);
    }
}
