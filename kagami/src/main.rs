mod blast;
mod dead;
mod git;
mod hook;
mod leftovers;
mod reuse;

use anyhow::Result;
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use kagami::config::{
    KagamiConfig, MultiRootError, load_allowlist, resolve_path_filters, resolve_target_root,
    shell_quote_arg,
};
use kagami::graph::blast::{BlastOptions, Direction};
use kagami::graph::dead::{DeadKinds, DeadOptions, DeadScope};
use kagami::graph::{CodeGraph, QueryGraph};
use kagami::ir::similar::{SimilarOptions, find_similar_from_sig_cache};
use kagami::model::{Confidence, Language};
use kagami::output::{Format, render_similar};
use kagami::walker::{discover_files, discover_files_with_filter, discover_files_with_focus};
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(Parser, Debug)]
#[command(
    name = "kagami",
    version,
    about = "Polyglot code-graph & canonical-IR analyzer (blast-radius, dead, similar, leftovers)"
)]
struct Cli {
    /// Repository root directory
    #[arg(long, global = true, default_value = ".")]
    root: PathBuf,

    /// Restrict scope to matching relative path globs (repeatable and accepts multiple values;
    /// targets inside a nested git worktree or submodule re-root analysis to that checkout, and
    /// multi-root targets error with per-root --root commands)
    #[arg(long = "path", global = true, num_args = 1.., action = clap::ArgAction::Append)]
    paths: Vec<String>,

    /// Disable incremental cache
    #[arg(long, global = true)]
    no_cache: bool,

    /// Override cache base directory (default: $XDG_CACHE_HOME/kagami or $HOME/.cache/kagami)
    #[arg(long = "cache-dir", global = true)]
    cache_dir: Option<PathBuf>,

    /// Output format
    #[arg(long, global = true, value_enum, default_value = "md")]
    format: CliFormat,

    #[command(subcommand)]
    command: Commands,
}

#[derive(ValueEnum, Debug, Clone, Copy)]
enum CliFormat {
    Md,
    Json,
}

impl From<CliFormat> for Format {
    fn from(f: CliFormat) -> Self {
        match f {
            CliFormat::Md => Format::Md,
            CliFormat::Json => Format::Json,
        }
    }
}

#[derive(ValueEnum, Debug, Clone, Copy)]
enum CliDirection {
    Callers,
    Callees,
    Both,
}

impl From<CliDirection> for Direction {
    fn from(d: CliDirection) -> Self {
        match d {
            CliDirection::Callers => Direction::Callers,
            CliDirection::Callees => Direction::Callees,
            CliDirection::Both => Direction::Both,
        }
    }
}

#[derive(ValueEnum, Debug, Clone, Copy)]
enum CliDeadScope {
    Prod,
    All,
}

impl From<CliDeadScope> for DeadScope {
    fn from(s: CliDeadScope) -> Self {
        match s {
            CliDeadScope::Prod => DeadScope::Prod,
            CliDeadScope::All => DeadScope::All,
        }
    }
}

#[derive(ValueEnum, Debug, Clone, Copy)]
enum CliDeadKinds {
    Callables,
    Types,
    Docs,
    Code,
    All,
}

impl From<CliDeadKinds> for DeadKinds {
    fn from(k: CliDeadKinds) -> Self {
        match k {
            CliDeadKinds::Callables => DeadKinds::Callables,
            CliDeadKinds::Types => DeadKinds::Types,
            CliDeadKinds::Docs => DeadKinds::Docs,
            CliDeadKinds::Code => DeadKinds::Code,
            CliDeadKinds::All => DeadKinds::All,
        }
    }
}

#[derive(ValueEnum, Debug, Clone, Copy)]
enum CliConfidence {
    Heuristic,
    Resolved,
    Exact,
}

impl From<CliConfidence> for Confidence {
    fn from(c: CliConfidence) -> Self {
        match c {
            CliConfidence::Heuristic => Confidence::Heuristic,
            CliConfidence::Resolved => Confidence::Resolved,
            CliConfidence::Exact => Confidence::Exact,
        }
    }
}

fn language_filter(value: &str) -> Result<HashSet<Language>, String> {
    value
        .split(',')
        .map(|name| Language::parse(name).ok_or_else(|| format!("unknown language '{name}'")))
        .collect()
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Check new findings on agent edits (reads one JSON hook event from stdin)
    Hook {
        /// Finish startup capture before returning to the agent
        #[arg(long)]
        wait: bool,
        #[arg(long, hide = true)]
        capture: Option<String>,
    },
    /// Return a symbol, its references, and relationships across languages
    BlastRadius {
        /// File path relative to repo root
        #[arg(required_unless_present = "targets", conflicts_with = "targets")]
        file_path: Option<String>,
        /// Symbol name (or Type.Method / Type::method; optional — defaults to <doc> for Markdown or file-level <file> for code)
        symbol: Option<String>,
        /// Query multiple targets in the same index; repeat for each file or symbol
        #[arg(long = "target", num_args = 1..=2, value_names = ["FILE", "SYMBOL"], action = clap::ArgAction::Append)]
        targets: Vec<String>,
        /// Display matching paths only, without restricting discovery
        #[arg(long, num_args = 1.., action = clap::ArgAction::Append)]
        focus: Vec<String>,
        /// Max traversal depth (0 = unbounded)
        #[arg(long, default_value_t = 3)]
        depth: usize,
        /// Traversal direction
        #[arg(long, value_enum, default_value = "both")]
        direction: CliDirection,
        /// Disable cross-language bridge traversal
        #[arg(long)]
        no_cross_lang: bool,
        /// Include environment variable bridges
        #[arg(long)]
        include_env: bool,
        /// Exclude test symbols
        #[arg(long)]
        no_tests: bool,
        /// Exclude Markdown documents and sections from results
        #[arg(long)]
        no_docs: bool,
        /// Max rows in the first view (0 = all rows and sites)
        #[arg(long, default_value_t = 12)]
        limit: usize,
    },
    /// Return symbols with no reachable call site
    Dead {
        /// Explain why one symbol is live, dead or excluded from the report
        #[arg(long, num_args = 2, value_names = ["FILE", "SYMBOL"])]
        explain: Option<Vec<String>>,
        /// Reachability scope (prod excludes test callers)
        #[arg(long, value_enum, default_value = "prod")]
        scope: CliDeadScope,
        /// Comma-separated language filter (go,rust,ts,js,svelte,just,sh,md,php,swift)
        #[arg(long, value_parser = language_filter)]
        lang: Option<HashSet<Language>>,
        /// Explicit allowlist path (defaults to .deadcode-allowlist if present)
        #[arg(long)]
        allowlist: Option<PathBuf>,
        /// Exclude unreachable call cycles (report only 0-caller symbols)
        #[arg(long)]
        no_clusters: bool,
        /// Minimum confidence level to report (heuristic, resolved, exact)
        #[arg(long = "min-confidence", value_enum, default_value = "heuristic")]
        min_confidence: CliConfidence,
        /// Symbol kinds to report (callables, types, docs, code, all; defaults to code, or docs when --lang md is passed)
        #[arg(long, value_enum)]
        kinds: Option<CliDeadKinds>,
        /// Max rows in markdown output (0 = unlimited)
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    /// Find what a change left behind. --path selects causes, not consequences.
    Leftovers {
        /// Starting commit (no implicit merge base)
        #[arg(long, default_value = "HEAD")]
        base: String,
        /// Ending commit (defaults to the working tree, including untracked sources)
        #[arg(long)]
        head: Option<String>,
        /// Max sites in Markdown (0 = all sites)
        #[arg(long, default_value_t = 12)]
        limit: usize,
    },
    /// Return a JSON/Markdown table of structurally similar functions via canonical IR
    Similar {
        /// Find accessible implementations, grouping helpers and local closures
        #[arg(long)]
        reuse: bool,
        /// Require an operation, type or identifier (repeat for all)
        #[arg(long, requires = "reuse", value_name = "NAME")]
        uses: Vec<String>,
        /// Compare stdin as the complete prospective file without saving it
        #[arg(long, requires = "reuse", value_name = "FILE")]
        draft: Option<String>,
        /// Comma-separated language filter (go,rust,ts,js,svelte,just,sh,md,php,swift)
        #[arg(long, value_parser = language_filter)]
        lang: Option<HashSet<Language>>,
        /// Exclude Markdown prose sections and fenced code blocks
        #[arg(long)]
        no_docs: bool,
        /// Exclude test functions and test-path files
        #[arg(long)]
        no_tests: bool,
        /// Minimum similarity score in [0.0, 1.0]
        #[arg(long = "min-similarity", default_value_t = 0.85)]
        min_similarity: f64,
        /// Minimum canonical IR nodes per function
        #[arg(long, default_value_t = 12)]
        min_nodes: usize,
        /// Compare raw IR across languages, not access across incompatible runtimes
        #[arg(long, conflicts_with = "reuse")]
        cross_lang: bool,
        /// Preserve exact literal values instead of type-class bucketing
        #[arg(long)]
        strict_literals: bool,
        /// Max results (100 pairs or 8 reuse groups; 0 = unlimited)
        #[arg(long)]
        limit: Option<usize>,
    },
}

fn is_known_subcommand(arg: &std::ffi::OsStr) -> bool {
    matches!(
        arg.to_str(),
        Some("blast-radius" | "dead" | "similar" | "leftovers" | "hook" | "help")
    )
}

/// Rewrite pre-subcommand `--path v1 v2 <subcommand>` tokens as `--path=v1 --path=v2 <subcommand>`
/// so clap's multi-value `num_args = 1..` does not greedily consume the subcommand name.
fn has_subcommand_after(args: &[OsString], start: usize) -> bool {
    let mut i = start;
    while i < args.len() {
        let a = &args[i];
        if a == "--" {
            return false;
        }
        if matches!(a.to_str(), Some("--root" | "--cache-dir" | "--format")) {
            i += 2;
            continue;
        }
        if is_known_subcommand(a) {
            return true;
        }
        i += 1;
    }
    false
}

fn normalize_cli_args(args: Vec<OsString>) -> Vec<OsString> {
    let mut out = Vec::with_capacity(args.len());
    if args.is_empty() {
        return out;
    }
    out.push(args[0].clone());
    let mut i = 1;
    let mut seen_subcommand = false;
    while i < args.len() {
        let arg = &args[i];
        if seen_subcommand || arg == "--" {
            out.extend_from_slice(&args[i..]);
            break;
        }
        if arg == "--path" {
            i += 1;
            let mut vals = Vec::new();
            while i < args.len() {
                let next = &args[i];
                let is_flag = next.to_str().is_some_and(|s| s.starts_with('-'));
                if is_flag {
                    break;
                }
                if is_known_subcommand(next) {
                    // If --path has not yet consumed a required value and another subcommand
                    // appears later (e.g. `kagami --path dead similar`), treat this token as a
                    // path value rather than the subcommand.
                    if vals.is_empty() && has_subcommand_after(&args, i + 1) {
                        vals.push(next.clone());
                        i += 1;
                        continue;
                    }
                    break;
                }
                vals.push(next.clone());
                i += 1;
            }
            if vals.is_empty() {
                out.push(OsString::from("--path"));
            } else {
                for v in vals {
                    let mut kv = OsString::from("--path=");
                    kv.push(v);
                    out.push(kv);
                }
            }
            continue;
        }
        if matches!(arg.to_str(), Some("--root" | "--cache-dir" | "--format")) {
            out.push(arg.clone());
            if i + 1 < args.len() {
                out.push(args[i + 1].clone());
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if is_known_subcommand(arg) {
            seen_subcommand = true;
        }
        out.push(arg.clone());
        i += 1;
    }
    out
}

fn build_multi_root_commands(
    normalized_args: &[OsString],
    base_root: &Path,
    mre: &MultiRootError,
) -> Vec<String> {
    // Strip --root and --path (with their values) from normalized_args[1..] so each suggested
    // command is directly runnable against its detected git root.
    let mut tail: Vec<String> = Vec::new();
    let mut i = 1;
    while i < normalized_args.len() {
        let s = normalized_args[i].to_string_lossy();
        if s == "--root" {
            i += 2;
            continue;
        }
        if s.starts_with("--root=") || s.starts_with("--path=") {
            i += 1;
            continue;
        }
        if s == "--path" {
            i += 1;
            while i < normalized_args.len() {
                let next = normalized_args[i].to_string_lossy();
                if next.starts_with('-') {
                    break;
                }
                i += 1;
            }
            continue;
        }
        tail.push(s.into_owned());
        i += 1;
    }

    let file_command = tail
        .iter()
        .position(|a| a == "blast-radius" || a == "--explain");

    // For single-file queries, suggest only the checkout that owns the target file
    // so retries never target an unrelated checkout.
    let suggested_roots: Vec<&PathBuf> = if file_command.is_some()
        && let Some(ref file_root) = mre.target_file_root
    {
        vec![file_root]
    } else {
        mre.roots.iter().collect()
    };

    suggested_roots
        .iter()
        .map(|target_root| {
            let mut root_tail = tail.clone();
            if let Some(bi) = file_command
                && let Ok(rel_prefix) = target_root.strip_prefix(base_root)
            {
                let prefix_str = rel_prefix.to_string_lossy().replace('\\', "/");
                if !prefix_str.is_empty() {
                    let prefix_slash = format!("{prefix_str}/");
                    // The file follows --explain directly or blast-radius options.
                    let mut j = bi + 1;
                    while j < root_tail.len() {
                        let tok = &root_tail[j];
                        if tok == "--" {
                            j += 1;
                            break;
                        }
                        if tok.starts_with('-') {
                            if matches!(
                                tok.as_str(),
                                "--depth" | "--direction" | "--limit" | "--format" | "--cache-dir"
                            ) {
                                j += 2;
                            } else {
                                j += 1;
                            }
                            continue;
                        }
                        break;
                    }
                    if j < root_tail.len() {
                        let norm_fp = root_tail[j].trim_start_matches("./").replace('\\', "/");
                        if let Some(rebased) = norm_fp.strip_prefix(&prefix_slash) {
                            root_tail[j] = rebased.to_string();
                        }
                    }
                }
            }
            let mut parts = vec![
                "kagami".to_string(),
                "--root".to_string(),
                shell_quote_arg(&target_root.to_string_lossy()),
            ];
            parts.extend(root_tail.iter().map(|a| shell_quote_arg(a)));
            parts.join(" ")
        })
        .collect()
}

fn expand_command(args: &[OsString], limit: usize) -> String {
    let mut parts = vec!["kagami".to_owned()];
    let mut args = args.iter().skip(1);
    for arg in args.by_ref() {
        let val = arg.to_string_lossy();
        if val == "--" {
            break;
        }
        parts.push(val.into_owned());
    }
    let mut ordered = vec![];
    let mut head = parts.into_iter().peekable();
    while let Some(value) = head.next() {
        // A display focus can hide whole consumers. Expand those too,
        // without removing an explicit --path index restriction.
        if value == "--focus" {
            while head.next_if(|arg| !arg.starts_with('-')).is_some() {}
            continue;
        }
        if value.starts_with("--focus=") {
            continue;
        }
        if value == "--limit" {
            head.next();
            continue;
        }
        if !value.starts_with("--limit=") {
            ordered.push(shell_quote_arg(&value));
        }
    }
    ordered.push(format!("--limit {limit}"));
    let tail = args
        .map(|a| shell_quote_arg(&a.to_string_lossy()))
        .collect::<Vec<_>>();
    if !tail.is_empty() {
        ordered.push("--".into());
        ordered.extend(tail);
    }
    ordered.join(" ")
}

/// Formats the same indexed limits for all snapshot commands. Raw
/// similarity JSON is a published array, so its notice goes to stderr.
fn source_coverage(gaps: &kagami::cache::SourceGaps, all: bool) -> String {
    let (mut note, clipped) = coverage_notice(
        gaps.skipped.iter(),
        gaps.recovered
            .iter()
            .map(|(path, line)| format!("{path}:{line}")),
        "syntax",
        all,
    );
    if clipped {
        note.push_str(" Use --limit 0 for all gaps.");
    }
    if !note.is_empty() {
        note.push('\n');
    }
    note
}

fn coverage_notice(
    skipped: impl ExactSizeIterator<Item = impl std::fmt::Display>,
    affected: impl ExactSizeIterator<Item = impl std::fmt::Display>,
    issue: &str,
    all: bool,
) -> (String, bool) {
    let mut notes = Vec::new();
    let max = if all { usize::MAX } else { 1 };
    let clipped = skipped.len() > max || affected.len() > max;
    if skipped.len() > 0 {
        let count = skipped.len();
        let files = skipped
            .take(max)
            .map(|path| format!("`{path}`"))
            .collect::<Vec<_>>();
        notes.push(format!("{count} skipped: {}", files.join(", ")));
    }
    if affected.len() > 0 {
        let count = affected.len();
        let files = affected
            .take(max)
            .map(|path| format!("`{path}`"))
            .collect::<Vec<_>>();
        notes.push(format!("{count} with {issue} gaps: {}", files.join(", ")));
    }
    if notes.is_empty() {
        return (String::new(), false);
    }
    (
        format!(
            "**Partial**: {}. Results may be incomplete.",
            notes.join("; ")
        ),
        clipped,
    )
}

fn main() -> Result<()> {
    let normalized_args = normalize_cli_args(std::env::args_os().collect());
    let mut matches = Cli::command().get_matches_from(&normalized_args);
    // Clap flattens variadic repeated options into Vec<String> when deriving
    // the CLI. Retain occurrence boundaries for file-only targets.
    let mut batch: Vec<(String, String)> = matches
        .subcommand_matches("blast-radius")
        .and_then(|args| args.get_occurrences::<String>("targets"))
        .into_iter()
        .flatten()
        .map(|mut pair| {
            (
                pair.next().unwrap().clone(),
                pair.next().cloned().unwrap_or_default(),
            )
        })
        .collect();
    let cli = Cli::from_arg_matches_mut(&mut matches).unwrap_or_else(|e| e.exit());
    if let Commands::Hook { capture, wait } = cli.command {
        if let Err(err) = hook::run(capture, wait) {
            eprintln!("kagami hook: {err:#}");
        }
        return Ok(());
    }
    if let Some(ref cache_dir) = cli.cache_dir {
        kagami::cache::set_cache_base_dir_override(cache_dir.clone());
    }
    let base_root = cli.root.canonicalize().unwrap_or(cli.root.clone());
    let target_file = match &cli.command {
        Commands::BlastRadius { file_path, .. } => file_path
            .as_deref()
            .or_else(|| batch.first().map(|t| t.0.as_str())),
        Commands::Dead {
            explain: Some(args),
            ..
        } => Some(args[0].as_str()),
        Commands::Similar { draft, .. } => draft.as_deref(),
        _ => None,
    };
    let target = match resolve_target_root(&base_root, &cli.paths, target_file) {
        Ok(t) => t,
        Err(e) => {
            if let Some(mre) = e.downcast_ref::<MultiRootError>() {
                let cmds = build_multi_root_commands(&normalized_args, &base_root, mre);
                eprintln!("Error: {}", mre.format_with_commands(&cmds));
                std::process::exit(1);
            }
            return Err(e);
        }
    };
    let root = target.root;
    for (file, _) in &mut batch {
        let selected = resolve_target_root(&base_root, &cli.paths, Some(file))?;
        if selected.root != root {
            anyhow::bail!(
                "batch spans multiple Git roots: {} and {}; run separate --root queries",
                root.display(),
                selected.root.display()
            );
        }
        if let Some(path) = selected.file_path {
            *file = path;
        }
    }
    let fmt: Format = cli.format.into();
    // A comparison uses each input's own configuration, not the local
    // checkout's (possibly unrelated or even invalid) .kagami.toml.
    if let Commands::Leftovers { base, head, limit } = cli.command {
        let report = leftovers::run(&root, &base, head.as_deref(), target.paths, !cli.no_cache);
        println!("{}", report.render(fmt, limit, &normalized_args)?);
        if leftovers::unavailable(&report) {
            std::process::exit(2);
        }
        return Ok(());
    }
    let cfg = KagamiConfig::load(&root)?;
    let extra_ignores = cfg.build_ignore_globset()?;
    let test_paths = cfg.build_test_paths_globset()?;
    let resolved_paths = resolve_path_filters(Some(&root), &target.paths)?;

    let build_query =
        |files: &[kagami::walker::DiscoveredFile], scoped: bool| -> Result<QueryGraph> {
            let mut query =
                CodeGraph::build_for_query(&root, files, !cli.no_cache, scoped, &cfg.markdown)?;
            if let Some(ref paths) = test_paths {
                query.apply_test_paths(paths);
            }
            Ok(query)
        };

    match cli.command {
        Commands::Hook { .. } | Commands::Leftovers { .. } => unreachable!(),
        Commands::BlastRadius {
            file_path: _,
            symbol,
            targets: _,
            focus,
            depth,
            direction,
            no_cross_lang,
            include_env,
            no_tests,
            no_docs,
            limit,
        } => {
            let prof = std::env::var_os("KAGAMI_PROFILE").is_some();
            let t0 = std::time::Instant::now();
            let is_batch = !batch.is_empty();
            if !is_batch {
                batch.push((
                    target.file_path.expect("positional target"),
                    symbol.unwrap_or_default(),
                ));
            }
            let focus = resolve_path_filters(Some(&root), &focus)?;
            let blast_scope = (!resolved_paths.is_empty()).then_some(&resolved_paths);
            let files = discover_files_with_filter(&root, &extra_ignores, blast_scope)?;
            let t_walk = t0.elapsed();
            let blast_opts = BlastOptions {
                depth,
                direction: direction.into(),
                cross_lang: !no_cross_lang,
                include_env,
                include_tests: !no_tests,
                include_docs: !no_docs,
            };
            let query = build_query(&files, blast_scope.is_some())?;
            let t_build = t0.elapsed();

            let ok = blast::Display {
                root: &root,
                format: fmt,
                focus: &focus,
                scope: &target.paths,
                expand: &expand_command(&normalized_args, 0),
                limit,
                batch: is_batch,
            }
            .run(query, &blast_opts, batch)?;
            if prof {
                let t_blast = t0.elapsed() - t_build;
                eprintln!(
                    "[profile] discover_files: {:.3}s ({} files)",
                    t_walk.as_secs_f64(),
                    files.len()
                );
                eprintln!(
                    "[profile] CodeGraph::build total: {:.3}s",
                    (t_build - t_walk).as_secs_f64()
                );
                eprintln!("[profile] analyze_blast: {:.3}s", t_blast.as_secs_f64());
                eprintln!("[profile] total wall: {:.3}s", t0.elapsed().as_secs_f64());
            }
            if !ok {
                std::process::exit(2);
            }
        }
        Commands::Dead {
            explain,
            scope,
            lang: langs,
            allowlist,
            no_clusters,
            min_confidence,
            kinds,
            limit,
        } => {
            let prof = std::env::var_os("KAGAMI_PROFILE").is_some();
            let t0 = std::time::Instant::now();
            // Index whole repo so callers outside --path still keep symbols alive
            let files = discover_files(&root, &extra_ignores, None)?;
            let t_walk = t0.elapsed();
            let effective_kinds: DeadKinds = match kinds {
                Some(k) => k.into(),
                None => match langs.as_ref() {
                    Some(ls) if ls.contains(&Language::Markdown) && ls.len() == 1 => {
                        DeadKinds::Docs
                    }
                    Some(ls) if ls.contains(&Language::Markdown) => DeadKinds::All,
                    _ => DeadKinds::Code,
                },
            };
            let allow_path = allowlist
                .map(|p| {
                    if p.is_relative() && root != base_root {
                        let from_base = base_root.join(&p);
                        if from_base.exists() {
                            return from_base;
                        }
                    }
                    p
                })
                .or_else(|| cfg.dead.allowlist.as_ref().map(PathBuf::from));
            let allow = load_allowlist(&root, allow_path.as_deref());
            let dead_opts = DeadOptions {
                scope: scope.into(),
                langs,
                allowlist: allow,
                include_clusters: !no_clusters,
                path_filter: resolved_paths.glob,
                exact_paths: resolved_paths.exact,
                min_confidence: min_confidence.into(),
                kinds: effective_kinds,
            };
            let query = build_query(&files, false)?.into_snapshot()?;
            let t_build = t0.elapsed();

            if let Some(args) = explain {
                let file = target.file_path.as_deref().unwrap_or(&args[0]);
                let report = match query.explain_audit(file, &args[1], &dead_opts) {
                    Ok(report) => report,
                    Err(err) => {
                        eprintln!("Error: {err}");
                        std::process::exit(2);
                    }
                };
                print!("{}", dead::explanation(&report, fmt)?);
                return Ok(());
            }
            let report = query.audit(&dead_opts, |file| {
                std::fs::read_to_string(root.join(file)).ok()
            });
            if prof {
                let t_dead = t0.elapsed() - t_build;
                eprintln!(
                    "[profile] discover_files: {:.3}s ({} files)",
                    t_walk.as_secs_f64(),
                    files.len()
                );
                eprintln!(
                    "[profile] CodeGraph::build total: {:.3}s",
                    (t_build - t_walk).as_secs_f64()
                );
                eprintln!("[profile] analyze_dead (RTA): {:.3}s", t_dead.as_secs_f64());
                eprintln!("[profile] total wall: {:.3}s", t0.elapsed().as_secs_f64());
            }
            print!(
                "{}",
                dead::render(&report, fmt, limit, &expand_command(&normalized_args, 0))?
            );
        }
        Commands::Similar {
            reuse,
            uses,
            draft: _,
            lang: langs,
            no_docs,
            no_tests,
            min_similarity,
            min_nodes,
            cross_lang,
            strict_literals,
            limit,
        } => {
            let prof = std::env::var_os("KAGAMI_PROFILE").is_some();
            let t0 = std::time::Instant::now();
            // Index the full repository so --path targets are compared against unchanged code/docs
            // elsewhere, while still admitting vendored/third_party files explicitly selected by --path.
            let files = discover_files_with_focus(&root, &extra_ignores, Some(&resolved_paths))?;
            let t_walk = t0.elapsed();
            let mut opts = SimilarOptions {
                min_similarity: min_similarity.clamp(0.0, 1.0),
                min_nodes,
                cross_lang,
                strict_literals,
                limit: limit.unwrap_or(if reuse { 8 } else { 100 }),
                langs,
                include_docs: !no_docs,
                include_tests: !no_tests,
                path_filter: resolved_paths.glob,
                focus_paths: resolved_paths.exact,
            };
            if reuse {
                let display = reuse::Display {
                    root: &root,
                    paths: &target.paths,
                    draft: target.file_path.as_deref(),
                    uses: &uses,
                    format: fmt,
                    cache: !cli.no_cache,
                    expand: &expand_command(&normalized_args, 0),
                };
                return display.run(files, opts, &cfg);
            }
            let (ir_sigs, mut gaps) = CodeGraph::load_ir_query(
                &root,
                &files,
                !cli.no_cache,
                strict_literals,
                &cfg.markdown,
            )?;
            let t_load = t0.elapsed();
            // The matcher sorts all pairs before truncating. Apply the
            // same cap here so Markdown can distinguish a preview from a
            // complete result, without a second search.
            let limit = std::mem::take(&mut opts.limit);
            let mut pairs = find_similar_from_sig_cache(&ir_sigs, &opts, test_paths.as_ref());
            let total = pairs.len();
            if limit != 0 {
                pairs.truncate(limit);
            }
            if prof {
                let t_sim = t0.elapsed() - t_load;
                eprintln!(
                    "[profile] discover_files: {:.3}s ({} files)",
                    t_walk.as_secs_f64(),
                    files.len()
                );
                eprintln!(
                    "[profile] load_ir_signatures: {:.3}s",
                    (t_load - t_walk).as_secs_f64()
                );
                eprintln!(
                    "[profile] find_similar: {:.3}s ({} pairs)",
                    t_sim.as_secs_f64(),
                    pairs.len()
                );
                eprintln!("[profile] total wall: {:.3}s", t0.elapsed().as_secs_f64());
            }
            // Unlike graph reachability, a pair cannot depend on a
            // language outside the search. Focus limits one endpoint.
            let focus: HashSet<_> = files
                .iter()
                .filter(|f| opts.matches_path(&f.rel_path))
                .map(|f| f.lang)
                .collect();
            let relevant = |path: &str| {
                if !opts.include_tests
                    && (kagami::lang::is_test_path(path)
                        || test_paths.as_ref().is_some_and(|set| set.is_match(path)))
                {
                    return false;
                }
                let Some(lang) = kagami::walker::detect_language(Path::new(path)) else {
                    return false;
                };
                if !opts.cross_lang && !focus.contains(&lang) {
                    return false;
                }
                if lang == Language::Markdown {
                    return opts.include_docs
                        && (opts.cross_lang
                            || opts.langs.as_ref().is_none_or(|set| set.contains(&lang)));
                }
                opts.langs.as_ref().is_none_or(|set| set.contains(&lang))
            };
            gaps.skipped.retain(|path| relevant(path));
            gaps.recovered.retain(|path, _| relevant(path));
            let notice = source_coverage(&gaps, limit == 0);
            if fmt == Format::Json {
                eprint!("{notice}");
            } else {
                print!("{notice}");
            }
            print!("{}", render_similar(&pairs, fmt)?);
            if fmt == Format::Md && pairs.len() < total {
                println!(
                    "\n_Showing {limit} of {total} pairs. Expand: `{}`._",
                    expand_command(&normalized_args, 0)
                );
            }
        }
    }

    Ok(())
}
