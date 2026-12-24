//! The inline `mod` chain around a line, telling an unreadable or unparseable
//! file apart from one whose line sits at the top level.

use std::path::Path;

use super::{InlineMod, file_lines};

/// The names of the inline `mod`s whose braces enclose `line` of `file`,
/// outermost first (empty at the file's top level); `None` when `file` cannot
/// be read or parsed. Read off the collector's walk over the file, and for a
/// file only a parse can tell it of off the cached line index
/// [`super::inline_chain_at`] uses (one fallback parse per content version).
pub fn inline_chain_in(file: &Path, line: usize) -> Option<Vec<String>> {
    fn enclosing(mods: &[InlineMod], line: usize, chain: &mut Vec<String>) {
        if let Some(module) = mods.iter().find(|module| module.lines.contains(&line)) {
            chain.push(module.name.clone());
            enclosing(&module.inner, line, chain);
        }
    }
    if let Some(chain) = crate::collector::inline_modules_at(file, line) {
        return Some(chain);
    }
    let lines = file_lines(file)?;
    let mut chain = Vec::new();
    enclosing(&lines.mods, line, &mut chain);
    Some(chain)
}
