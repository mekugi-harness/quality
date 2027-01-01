//! Trace the audit's explicit roots in both directions. Removing a rule
//! can strand a live component. Removing its last definition can leave
//! behind an ineffective rule, even if no production code calls it.
use super::changes::Diff;
use super::input::Input;
use super::report::{Cause, Change, Evidence, Findings, Kind, Site, TextMatch};
use kagami::config::allowlist_entries;
use kagami::graph::dead::DeadOptions;
use kagami::graph::impact::Location;
use kagami::model::Symbol;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize, Deserialize)]
pub(super) struct Allowlist {
    pub path: String,
    setting: Option<usize>,
    rules: BTreeMap<String, Rule>,
}

#[derive(Serialize, Deserialize)]
struct Rule {
    line: usize,
    targets: BTreeSet<usize>,
}

impl Allowlist {
    pub fn index(input: &Input, symbols: &[Symbol]) -> (Self, DeadOptions) {
        let path = input.allowlist();
        let mut rules = BTreeMap::new();
        if let Some(text) = input.text.get(path) {
            for (line, name) in allowlist_entries(text) {
                rules.entry(name.to_owned()).or_insert_with(|| Rule {
                    line,
                    targets: BTreeSet::new(),
                });
            }
        }
        let options = DeadOptions {
            allowlist: rules.keys().cloned().collect(),
            ..Default::default()
        };
        if !rules.is_empty() {
            for (i, symbol) in symbols.iter().enumerate() {
                for key in options.matching_rules(symbol) {
                    rules
                        .get_mut(key)
                        .expect("indexed allowlist key")
                        .targets
                        .insert(i);
                }
            }
        }
        let setting = input.config.dead.allowlist.as_ref().and_then(|_| {
            let text = input.text.get(".kagami.toml")?;
            // Locate the selected value even for dotted keys or comments
            // containing the same path. Input already validated the config.
            #[derive(Deserialize)]
            struct Config {
                dead: BTreeMap<String, toml::Spanned<toml::Value>>,
            }
            let cfg = toml::from_str::<Config>(text).ok()?;
            let offset = cfg.dead.get("allowlist")?.span().start;
            Some(text[..offset].lines().count())
        });
        (
            Self {
                path: path.into(),
                setting,
                rules,
            },
            options,
        )
    }
}

pub(super) fn compare(diff: &Diff<'_>, out: &mut Findings, mut seed: impl FnMut(usize, Cause)) {
    let old = &diff.old.allowlist;
    let new = &diff.new.allowlist;
    for (key, rule) in &old.rules {
        if let Some(current) = new.rules.get(key) {
            if !current.targets.is_empty() || diff.new.known.contains(key) {
                continue;
            }
            for &i in &rule.targets {
                if let Some(cause) = diff.removed.get(&i) {
                    out.add(
                        cause,
                        Site {
                            evidence: Evidence::Inferred,
                            kind: Kind::Configuration,
                            text_match: Some(TextMatch::Exact),
                            file: new.path.clone(),
                            line: current.line,
                            test: false,
                            reason: format!(
                                "allowlist rule `{key}` no longer matches a definition"
                            ),
                        },
                    );
                    seed(i, cause.clone());
                }
            }
            continue;
        }
        let (file, line, change) = if old.path == new.path {
            (old.path.as_str(), rule.line, Change::Removed)
        } else if let Some(line) = new.setting {
            (".kagami.toml", line, Change::Changed)
        } else if let Some(line) = old.setting {
            (".kagami.toml", line, Change::Removed)
        } else {
            continue;
        };
        if !diff.selected(file) {
            continue;
        }
        for &i in &rule.targets {
            seed(
                i,
                Cause {
                    change,
                    location: Location {
                        file: file.to_owned(),
                        line,
                        symbol: format!("allowlist root {key}"),
                    },
                    replacement: None,
                },
            );
        }
    }
}
