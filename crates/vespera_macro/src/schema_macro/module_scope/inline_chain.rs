//! The inline `mod` chain around a line, telling an unreadable or unparseable
//! file apart from one whose line sits at the top level.

use std::path::Path;
use std::sync::Arc;

use super::{FileLines, file_lines};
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
        match self {
            Self::Walk(scope) => scope.modules_at(line).unwrap_or_default(),
            Self::Parse(lines) => lines.modules_at(line),
        }
    }
}

/// The names of the inline `mod`s whose braces enclose `line` of `file`,
/// outermost first (empty at the file's top level); `None` when `file` cannot
/// be read or parsed.
pub fn inline_chain_in(file: &Path, line: usize) -> Option<Vec<String>> {
    Some(InlineChains::of(file)?.at(line))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema_macro::file_cache::{bump_epoch, facet_parses};

    /// The walk over the text answers, and the parse for a file it gives up on.
    #[test]
    fn a_line_has_the_modules_around_it() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = temp.path().join("a.rs");
        let modules = "mod a {\n    mod b {\n        struct S;\n    }\n}\nstruct T;\n";
        for (source, parses) in [
            (modules.to_owned(), 0),
            (format!("{modules}macro m() {{}}\n"), 1),
        ] {
            std::fs::write(&file, source).unwrap();
            bump_epoch();
            let parsed = facet_parses();
            assert_eq!(inline_chain_in(&file, 3).unwrap(), ["a", "b"]);
            assert_eq!(inline_chain_in(&file, 5).unwrap(), ["a"]);
            assert_eq!(inline_chain_in(&file, 6), Some(vec![]));
            assert_eq!(facet_parses() - parsed, parses);
        }
        std::fs::write(&file, "mod {").unwrap();
        bump_epoch();
        assert_eq!(inline_chain_in(&file, 1), None);
    }
}
