//! Finds where a rendered class list was written.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub struct Index {
    files: Vec<(String, String)>,
    stories: Vec<String>,
    token_files: RefCell<HashMap<String, Vec<usize>>>,
    locate_cache: RefCell<HashMap<String, Option<String>>>,
}

const EXTENSIONS: &[&str] = &[
    "svelte", "tsx", "jsx", "vue", "ts", "js", "astro", "html", "css",
];

impl Index {
    pub fn build(root: &Path) -> Index {
        let (stories, files): (Vec<_>, Vec<_>) = ignore::WalkBuilder::new(root)
            .build()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .path()
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| EXTENSIONS.contains(&e))
                    && !entry.file_name().to_string_lossy().contains(".test.")
            })
            .filter_map(|entry| {
                let path = entry
                    .path()
                    .strip_prefix(root)
                    .unwrap_or(entry.path())
                    .display()
                    .to_string();
                Some((path, std::fs::read_to_string(entry.path()).ok()?))
            })
            .partition(|(path, _): &(String, String)| path.contains(".stories."));
        Index {
            files,
            stories: stories.into_iter().map(|(_, text)| text).collect(),
            token_files: RefCell::new(HashMap::new()),
            locate_cache: RefCell::new(HashMap::new()),
        }
    }

    fn files_with(&self, token: &str) -> Vec<usize> {
        if let Some(hit) = self.token_files.borrow().get(token) {
            return hit.clone();
        }
        let ids: Vec<usize> = self
            .files
            .iter()
            .enumerate()
            .filter_map(|(i, (_, text))| text.contains(token).then_some(i))
            .collect();
        self.token_files
            .borrow_mut()
            .insert(token.to_string(), ids.clone());
        ids
    }

    fn candidate_files(&self, tokens: &[&str]) -> Vec<usize> {
        let mut lists: Vec<Vec<usize>> = tokens.iter().map(|t| self.files_with(t)).collect();
        lists.sort_unstable_by_key(Vec::len);
        let Some((first, rest)) = lists.split_first() else {
            return vec![];
        };
        if first.is_empty() {
            return vec![];
        }
        first
            .iter()
            .copied()
            .filter(|id| rest.iter().all(|other| other.binary_search(id).is_ok()))
            .collect()
    }

    /// Whether the class list was written in a story and nowhere else, so the
    /// element is demo scaffolding and does not ship. Components often compose
    /// their list from parts, so a place using every class may have made it.
    pub fn only_in_stories(&self, class: &str) -> bool {
        let classes = without_scopes(class);
        classes.len() > 1
            && self
                .stories
                .iter()
                .any(|text| text.contains(&classes.join(" ")))
            && !self
                .candidate_files(&classes)
                .into_iter()
                .any(|i| composes(&self.files[i].1, &classes))
    }

    /// The line sharing the longest run of consecutive classes with the element.
    /// Component helpers merge class lists, so an exact match is not required.
    pub fn locate(&self, class: &str) -> Option<String> {
        if let Some(cached) = self.locate_cache.borrow().get(class) {
            return cached.clone();
        }
        let result = self.locate_uncached(class);
        self.locate_cache
            .borrow_mut()
            .insert(class.to_string(), result.clone());
        result
    }

    fn locate_uncached(&self, class: &str) -> Option<String> {
        let classes = without_scopes(class);
        // A class with its own CSS rule names its owner directly.
        for class in &classes {
            let brace = format!(".{class} {{");
            let comma = format!(".{class},");
            for i in self.files_with(class) {
                let (path, text) = &self.files[i];
                let rule = text.find(&brace).or_else(|| text.find(&comma));
                if let Some(at) = rule {
                    return Some(format!("{path}:{}", text[..at].matches('\n').count() + 1));
                }
            }
        }
        for length in (1..=classes.len()).rev() {
            for run in classes.windows(length) {
                let needle = run.join(" ");
                // A lone utility class such as `flex` says nothing about origin.
                if length < 3 && needle.len() < 12 && length < classes.len() {
                    continue;
                }
                let candidates = self.candidate_files(run);
                if candidates.is_empty() {
                    continue;
                }
                let mut found = None;
                let mut total = 0;
                'files: for i in candidates {
                    let (path, text) = &self.files[i];
                    for (at, _) in text.match_indices(&needle) {
                        total += 1;
                        if total > 8 {
                            break 'files;
                        }
                        found.get_or_insert_with(|| {
                            format!("{path}:{}", text[..at].matches('\n').count() + 1)
                        });
                    }
                }
                if total > 0 && total <= 8 {
                    let more = if total > 1 {
                        format!(" (+{} more)", total - 1)
                    } else {
                        String::new()
                    };
                    return found.map(|place| place + &more);
                }
            }
        }
        None
    }
}

/// Whether a few neighbouring lines name every class.
fn composes(text: &str, classes: &[&str]) -> bool {
    const LINES: usize = 8;
    if !classes.iter().all(|class| text.contains(class)) {
        return false;
    }
    let lines: Vec<HashSet<&str>> = text
        .lines()
        .map(|line| {
            line.split(|c: char| c.is_whitespace() || "\"'`{}<>=,;".contains(c))
                .collect()
        })
        .collect();
    lines.windows(LINES.min(lines.len())).any(|near| {
        classes
            .iter()
            .all(|class| near.iter().any(|line| line.contains(class)))
    })
}

/// Drops the hash classes Svelte adds to scope styles.
fn without_scopes(class: &str) -> Vec<&str> {
    class
        .split_whitespace()
        .filter(|c| !c.starts_with("svelte-"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_drops_markup_that_no_component_can_produce() {
        let index = Index {
            files: vec![(
                "Card.tsx".into(),
                "cn('card', outlined && 'bordered')\n.demo\n\n\n\n\n\n\n\n\n<i class='frame'>"
                    .into(),
            )],
            stories: vec!["<div class=\"card bordered\"><div class=\"demo frame\">".into()],
            token_files: RefCell::new(HashMap::new()),
            locate_cache: RefCell::new(HashMap::new()),
        };
        assert!(!index.only_in_stories("card bordered"));
        assert!(index.only_in_stories("demo frame"));
    }
}
