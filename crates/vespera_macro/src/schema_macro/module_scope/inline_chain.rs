//! The inline `mod` chain around a line, telling an unreadable or unparseable
//! file apart from one whose line sits at the top level.

use std::path::Path;

use super::{FileLines, InlineMod, file_lines};

/// The names of the inline `mod`s whose braces enclose `line` of `file`,
/// outermost first (empty at the file's top level); `None` when `file` cannot
/// be read or parsed. Read off the cached line index [`super::inline_chain_at`]
/// uses (one fallback parse per content version), so a caller asking for every
/// schema of a file no longer parses it once per schema.
pub fn inline_chain_in(file: &Path, line: usize) -> Option<Vec<String>> {
    Some(file_lines(file)?.chain_at(line))
}

impl FileLines {
    /// The inline `mod`s whose braces enclose `line`, outermost first.
    pub fn chain_at(&self, line: usize) -> Vec<String> {
        fn enclosing(mods: &[InlineMod], line: usize, chain: &mut Vec<String>) {
            if let Some(module) = mods.iter().find(|module| module.lines.contains(&line)) {
                chain.push(module.name.clone());
                enclosing(&module.inner, line, chain);
            }
        }
        let mut chain = Vec::new();
        enclosing(&self.mods, line, &mut chain);
        chain
    }
}
