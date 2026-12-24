//! The inline module each function of a file is declared in, and whether only a
//! test build has it.
//!
//! Every `#[route]` asks where its handler stands: `vespera!` rejects a
//! handler of an inline module, and a return-type alias is looked up from the
//! module that writes it. The collector's walk over the text of the file, which
//! `vespera!` needs as well, tells it for all of its handlers, where
//! `cron_impl::inline_module_of`, whose answers it gives, parses the file.

use std::path::Path;

use proc_macro2::LineColumn;

use crate::collector::FileScope;
use crate::cron_impl;
use crate::schema_macro::file_cache;

/// The path of the inline module that declares the function `name` (unraw)
/// whose name starts at `at` in `file`: what [`cron_impl::inline_module_of`]
/// answers.
pub fn inline_module_of(file: Option<&Path>, name: &str, at: LineColumn) -> Option<String> {
    let path = file?;
    let scope = FileScope::of(path)?;
    let position = (at.line, at.column);
    if let Some(module) = scope.fn_module(name, position) {
        return Some(module);
    }
    // The file declares no such function: a macro invocation named it
    // (`handler!(list);`). Where the text holds no `mod` the name still stands
    // at the file's level.
    if scope.is_walked() && file_cache::get_file_content(path)?.contains("mod") {
        return None;
    }
    cron_impl::inline_module_of(path.to_str(), name, at)
}

/// Whether only a test build is known to have the function `name` (unraw) whose
/// name starts at `at` in `file`, by a `#[cfg(test)]` (or the like) of its own or
/// of the macro call that writes it.
///
/// rustc hides a `cfg` that holds from the macros after it: the item a `#[route]`
/// is given does not tell it, the text does.
pub fn is_test_only(file: Option<&Path>, name: &str, at: LineColumn) -> bool {
    let scope = file.and_then(FileScope::of);
    scope.is_some_and(|scope| scope.fn_test_only(name, (at.line, at.column)))
}

/// Whether more than one module of `file` may declare a function `name`.
pub fn may_repeat(file: &Path, name: &str) -> bool {
    FileScope::of(file).is_none_or(|scope| scope.may_repeat_fn(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both readers give one answer for each name of the file, declared or
    /// passed to a macro, with and without a `mod` in the text, for a file
    /// only the parse can read, and for no file at all.
    #[test]
    fn a_name_is_placed_as_cron_places_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("routes.rs");
        for (text, walked) in [
            (
                "fn list() {}\nhandler!(show);\nimpl S { fn get() {} }",
                true,
            ),
            (
                "mod v1 { fn list() {} }\nhandler!(show);\nimpl S { fn get() {} }",
                true,
            ),
            // What only the parser reads.
            (
                "auto trait A {}\nmod v1 { fn list() {} }\nhandler!(show);\nimpl S { fn get() {} }",
                false,
            ),
        ] {
            std::fs::write(&path, text).unwrap();
            file_cache::bump_epoch();
            assert_eq!(FileScope::of(&path).unwrap().is_walked(), walked, "{text}");
            for name in ["list", "show", "get", "list2"] {
                for (index, line) in text.lines().enumerate() {
                    for column in 0..=line.chars().count() {
                        let at = LineColumn {
                            line: index + 1,
                            column,
                        };
                        assert_eq!(
                            inline_module_of(Some(&path), name, at),
                            cron_impl::inline_module_of(path.to_str(), name, at),
                            "{name} at {at:?} of {text}"
                        );
                    }
                }
            }
        }
        assert!(may_repeat(&path, "list"), "unknown");
        std::fs::write(&path, "fn list() {}").unwrap();
        file_cache::bump_epoch();
        assert!(!may_repeat(&path, "list"));
        let at = LineColumn { line: 1, column: 3 };
        assert_eq!(inline_module_of(None, "list", at), None);
        let gone = dir.path().join("gone.rs");
        assert_eq!(inline_module_of(Some(&gone), "list", at), None);
        assert!(!is_test_only(Some(&gone), "list", at) && !is_test_only(None, "list", at));
        assert!(may_repeat(&gone, "list"));
    }
}
