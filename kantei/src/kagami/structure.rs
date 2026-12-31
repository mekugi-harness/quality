use super::{ChangedFileLines, ParseControl, SymbolKind};
use kagami::lang::structure::{self, Fact};
use std::collections::{BTreeSet, HashSet};

/// A bounded summary of syntax at added lines. Surface locations are
/// indices into PinnedDiff::added_lines, not copies of the source.
#[derive(Debug, Clone, Default)]
pub struct FileStructure {
    pub branches: usize,
    pub nested_branches: usize,
    pub loops: bool,
    pub dispatch: bool,
    pub jump: bool,
    pub large_enum: bool,
    pub state_types: Vec<String>,
    /// Changed external callers before sampling. None means incomplete coverage.
    pub changed_callers: Option<HashSet<String>>,
    pub public_types: BTreeSet<usize>,
    pub low_level: BTreeSet<usize>,
    pub routes: BTreeSet<usize>,
}

impl FileStructure {
    pub const MAX_PUBLIC: usize = 40;
    pub const MAX_LOW_LEVEL: usize = 30;
    pub const MAX_ROUTES: usize = 25;

    pub fn state_heavy(&self) -> bool {
        self.state_types.len() >= 3
    }

    pub fn inspect(
        path: &str,
        src: &str,
        changed: &ChangedFileLines,
        control: ParseControl<'_>,
    ) -> Option<Self> {
        let mut out = Self::default();
        structure::visit(path, src, control, |line, fact| {
            let Ok(i) = changed.added_lines.binary_search(&line) else {
                return;
            };
            match fact {
                Fact::Branch { nested, dispatch } => {
                    out.branches += 1;
                    out.nested_branches += usize::from(nested);
                    out.dispatch |= dispatch;
                }
                Fact::Loop => out.loops = true,
                Fact::Jump => out.jump = true,
                Fact::Declaration {
                    name,
                    kind,
                    members,
                    public,
                } => {
                    if public && out.public_types.len() < Self::MAX_PUBLIC {
                        out.public_types.insert(i);
                    }
                    if members >= 3 && out.state_types.len() < 40 {
                        out.state_types.push(name.to_owned());
                    }
                    out.large_enum |= kind == SymbolKind::Enum && members >= 6;
                }
                Fact::UnsafeOrForeign
                | Fact::Call {
                    receiver: "libc" | "ffi" | "syscall",
                    ..
                }
                | Fact::Call {
                    name: "syscall", ..
                } if out.low_level.len() < Self::MAX_LOW_LEVEL => {
                    out.low_level.insert(i);
                }
                Fact::Attribute("get" | "post" | "put" | "delete")
                | Fact::Call { name: "route", .. }
                | Fact::Call {
                    receiver: "Router",
                    name: "new",
                } if out.routes.len() < Self::MAX_ROUTES => {
                    out.routes.insert(i);
                }
                _ => {}
            }
        })?;
        Some(out)
    }
}
