//! The inline `mod` chain around a line, telling an unreadable or unparseable
//! file apart from one whose line sits at the top level.

use std::path::Path;
use std::sync::Arc;

use super::{FileLines, InlineMod, file_lines};
use crate::collector::FileScope;

/// The inline `mod`s of one file by line, for a caller that asks for many lines
/// of it.
pub enum InlineChains {
    /// Off the collector's walk over the file.
    Walk(FileScope),
    /// Off the cached line index [`super::inline_chain_at`] uses (one fallback
    /// parse per content version), for a file only a parse can tell them of.
    Parse(Arc<FileLines>),
}

impl InlineChains {
    /// Those of `file`; `None` when it cannot be read or parsed.
    pub fn of(file: &Path) -> Option<Self> {
        let walk = FileScope::of(file)?;
        if walk.modules_at(0).is_some() {
            return Some(Self::Walk(walk));
        }
        file_lines(file).map(Self::Parse)
    }

    /// The names of the inline `mod`s whose braces enclose `line`, outermost
    /// first (empty at the file's top level).
    pub fn at(&self, line: usize) -> Vec<String> {
        fn enclosing(mods: &[InlineMod], line: usize, chain: &mut Vec<String>) {
            if let Some(module) = mods.iter().find(|module| module.lines.contains(&line)) {
                chain.push(module.name.clone());
                enclosing(&module.inner, line, chain);
            }
        }
        match self {
            Self::Walk(scope) => scope.modules_at(line).unwrap_or_default(),
            Self::Parse(lines) => {
                let mut chain = Vec::new();
                enclosing(&lines.mods, line, &mut chain);
                chain
            }
        }
    }
}

/// The names of the inline `mod`s whose braces enclose `line` of `file`,
/// outermost first (empty at the file's top level); `None` when `file` cannot
/// be read or parsed.
pub fn inline_chain_in(file: &Path, line: usize) -> Option<Vec<String>> {
    Some(InlineChains::of(file)?.at(line))
}
