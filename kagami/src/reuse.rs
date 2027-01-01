//! Destination paths select the question, not the candidate universe.
use anyhow::{Result, ensure};
use kagami::config::KagamiConfig;
use kagami::graph::SourceIndex;
use kagami::graph::reuse::{Reuse, candidate_languages};
use kagami::ir::similar::SimilarOptions;
use kagami::model::Language;
use kagami::output::Format;
use kagami::walker::{DiscoveredFile, detect_language};
use std::collections::HashSet;
use std::fmt::Write;
use std::path::Path;

pub struct Display<'a> {
    pub root: &'a Path,
    pub paths: &'a [String],
    pub draft: Option<&'a str>,
    pub uses: &'a [String],
    pub format: Format,
    pub cache: bool,
    pub expand: &'a str,
}

impl Display<'_> {
    fn select(
        &self,
        files: &mut Vec<DiscoveredFile>,
        opts: &mut SimilarOptions,
        cfg: &KagamiConfig,
    ) -> Result<()> {
        // Once a draft selects one file, wider path filters must not
        // confer access to private helpers in other packages.
        if let Some(file) = self.draft {
            ensure!(opts.matches_path(file), "draft {file} is outside --path");
            ensure!(
                !cfg.build_ignore_globset()?.is_match(file),
                "ignored draft: {file}"
            );
            let lang = detect_language(Path::new(file))
                .ok_or_else(|| anyhow::anyhow!("unsupported --reuse draft: {file}"))?;
            ensure!(
                opts.langs.as_ref().is_none_or(|set| set.contains(&lang)),
                "--lang excludes the --reuse draft: {file}"
            );
            opts.path_filter = None;
            opts.focus_paths = Some(HashSet::from([file.to_owned()]));
        } else {
            // Freeze the destination before language filtering or a skipped
            // parse removes it. For example, --path '*.svelte' --lang ts
            // can use TypeScript exports even without parsing components.
            if let Some(glob) = opts.path_filter.take() {
                opts.focus_paths.get_or_insert_default().extend(
                    files
                        .iter()
                        .filter(|f| glob.is_match(&f.rel_path))
                        .map(|f| f.rel_path.clone()),
                );
            }
            // Resolution represents an existing directory as a glob. Keep
            // its literal location for package access even if it is empty.
            for path in self.paths {
                if self.root.join(path).is_dir() || path.ends_with('/') {
                    opts.focus_paths
                        .get_or_insert_default()
                        .insert(format!("{}/", path.trim_end_matches('/')));
                } else if detect_language(Path::new(path)).is_none()
                    && self.root.join(path).is_file()
                {
                    anyhow::bail!(
                        "unsupported --reuse destination: {path}; select a source file or directory"
                    );
                }
            }
        }
        let languages =
            candidate_languages(opts, files.iter().map(|f| (f.rel_path.as_str(), f.lang)))?;
        files.retain(|f| languages.contains(&f.lang) && self.draft != Some(f.rel_path.as_str()));
        Ok(())
    }

    pub fn run(
        self,
        mut files: Vec<DiscoveredFile>,
        mut opts: SimilarOptions,
        cfg: &KagamiConfig,
    ) -> Result<()> {
        ensure!(
            !self.uses.iter().any(|s| s.trim().is_empty()),
            "--uses requires a name"
        );
        self.select(&mut files, &mut opts, cfg)?;
        let draft = self
            .draft
            .map(|file| std::io::read_to_string(std::io::stdin()).map(|text| (file, text)))
            .transpose()?;
        let index = SourceIndex::build(
            self.root,
            &files,
            self.cache,
            cfg,
            draft.as_ref().map(|(path, text)| (*path, text.as_str())),
        )?;
        let report = index.reuse(&opts, self.uses, |file| {
            if let Some((name, text)) = &draft
                && file == *name
            {
                Some(text.clone())
            } else {
                std::fs::read_to_string(self.root.join(file)).ok()
            }
        })?;
        match self.format {
            Format::Json => println!("{}", serde_json::to_string_pretty(&report)?),
            Format::Md => print!("{}", self.markdown(&report, opts.limit == 0)?),
        }
        Ok(())
    }

    fn markdown(&self, report: &Reuse, all: bool) -> Result<String> {
        let mut text = format!("## Reuse candidates: **{}**\n", report.total);
        if !self.uses.is_empty() {
            writeln!(text, "\nUses `{}`.", self.uses.join("`, `"))?;
        }
        if let Some(module) = &report.unlinked_module {
            if let Some(parent) = &module.parent {
                writeln!(
                    text,
                    "\n**Inferred**: access assumes adding `{}` as a child module of `{parent}`.",
                    module.file
                )?;
            } else {
                writeln!(
                    text,
                    "\n**Partial**: no unique parent for `{}`. Select the declaring module with `--path` to include private helpers.",
                    module.file
                )?;
            }
        }
        let (notice, clipped) = crate::coverage_notice(
            report.skipped.iter(),
            report.incomplete.iter(),
            "source or manifest",
            all,
        );
        if !notice.is_empty() {
            writeln!(text, "\n{notice}")?;
        }
        for group in &report.groups {
            let candidate = &group.candidate;
            let loc = &candidate.location;
            writeln!(
                text,
                "\n### `{}` · `{}:{}`",
                candidate.signature, loc.file, loc.line
            )?;
            let audience = if candidate.test_only {
                " · test-only"
            } else {
                ""
            };
            writeln!(text, "\n{} · {}{audience}", group.basis, candidate.access)?;
            if let Some(method) = &candidate.method {
                writeln!(text, "Method `{method}`: check receiver before reusing.")?;
            }
            if !candidate.typed
                && !matches!(
                    detect_language(Path::new(&loc.file)),
                    Some(Language::Just | Language::Bash)
                )
            {
                writeln!(text, "Input or return type not established.")?;
            }
            writeln!(
                text,
                "\n- `{}:{}` · `{}`",
                loc.file, candidate.use_line, candidate.snippet
            )?;
            if let Some(site) = &candidate.test {
                writeln!(
                    text,
                    "- Test caller `{}` at `{}:{}`",
                    site.symbol, site.file, site.line
                )?;
            }
            if let Some(site) = &candidate.caller {
                writeln!(
                    text,
                    "- Used by `{}` at `{}:{}`",
                    site.symbol, site.file, site.line
                )?;
            }
            for peer in &group.also {
                let loc = &peer.location;
                write!(
                    text,
                    "- Also `{}` at `{}:{}`",
                    loc.symbol, loc.file, loc.line
                )?;
                if peer.local {
                    write!(text, " (local closure or nested function)")?;
                } else if peer.access != candidate.access {
                    write!(text, " · {}", peer.access)?;
                }
                if peer.test_only {
                    write!(text, " (test-only)")?;
                }
                if let Some(score) = peer.similarity {
                    write!(text, " · IR {score:.3}")?;
                    if let Some([a, b]) = &peer.difference {
                        write!(
                            text,
                            "\n  - Difference: line {} `{}` vs line {} `{}`",
                            a.line, a.text, b.line, b.text
                        )?;
                    }
                }
                writeln!(text)?;
            }
        }
        if report.total == 0 {
            writeln!(
                text,
                "\n_No accessible match established. This does not rule out reuse._"
            )?;
        }
        if report.inaccessible > 0 {
            writeln!(
                text,
                "\nOutside the destination's access boundary: {}.",
                report.inaccessible
            )?;
        }
        if clipped || report.groups.len() < report.total {
            write!(text, "\n_")?;
            if report.groups.len() < report.total {
                write!(
                    text,
                    "Showing {} of {} groups. ",
                    report.groups.len(),
                    report.total
                )?;
            }
            write!(text, "Expand: `{}`.", self.expand)?;
            if self.draft.is_some() {
                write!(text, " Supply the same complete file on stdin.")?;
            }
            writeln!(text, "_")?;
        }
        Ok(text)
    }
}
