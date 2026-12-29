//! Wire format of `togi check --format json`. Keep rendering dependencies out
//! of consumers. Older reports can omit the extra presentation fields.

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub struct Report {
    pub coverage: Coverage,
    pub findings: Vec<Finding>,
    #[serde(default)]
    pub accepted: Vec<Accepted>,
}

/// What was and was not rendered, so silence is never mistaken for a pass.
#[derive(Default, Serialize, Deserialize)]
pub struct Coverage {
    pub rendered: usize,
    /// The page rendered, but one of its scripts or a story's scripted
    /// interaction did not finish.
    pub partial: Vec<String>,
    /// Rendered without error yet painted no text or image, such as an app that
    /// waits for its backend.
    pub blank: Vec<String>,
    pub failed: Vec<String>,
    /// Findings dropped because their markup exists only in a story file.
    #[serde(default)]
    pub story_markup: usize,
}

/// One defect, merged across every state and width that shows it.
#[derive(Serialize, Deserialize)]
pub struct Finding {
    pub rule: String,
    pub element: String,
    #[serde(default)]
    pub class: String,
    pub message: String,
    pub source: Option<String>,
    #[serde(default)]
    pub story_file: String,
    pub count: usize,
    /// First place it was seen: state id, viewport width and box.
    pub state: String,
    pub width: u32,
    #[serde(default)]
    pub rect: [i64; 4],
    pub text: String,
    /// Position among the document's elements, for finding it in a browser.
    #[serde(default)]
    pub index: usize,
}

/// How many findings each entry accepted, so stale entries are visible.
#[derive(Serialize, Deserialize)]
pub struct Accepted {
    pub rule: String,
    pub element: String,
    pub reason: String,
    pub count: usize,
}
