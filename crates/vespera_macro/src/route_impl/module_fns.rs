//! The inline module each function of a file is declared in, and whether only a
//! test build has it.
//!
//! Every `#[route]` asks where its handler stands: `vespera!` rejects a
//! handler of an inline module, and a return-type alias is looked up from the
//! module that writes it. The collector's walk over the text of the file, which
//! `vespera!` needs as well, tells it for all of its handlers, where
//! `cron_impl::inline_module_of`, whose answers it gives, parses the file.

use std::path::{Path, PathBuf};

use proc_macro2::{LineColumn, TokenStream};

use crate::collector::FileScope;
use crate::cron_impl;
use crate::schema_macro::crate_layout::{
    call_site_file, item_position, place_at, place_of_call, tell_the_call, written_elsewhere,
};
use crate::schema_macro::file_cache;

use super::StoredRouteInfo;
use super::ambiguous_handlers::stored_signature_for_handler;

/// Where the handler a `#[route]` is on stands.
pub struct Handler {
    /// The file (none in unit tests).
    pub file: Option<PathBuf>,
    /// What [`inline_module_of`] says of it.
    pub inline_module: Option<String>,
    /// What [`is_test_only`] says of it.
    pub test_only: bool,
    /// Whether a macro writes it where no path leads `vespera!` to it: in an inline
    /// module. One that is given the name by a call in the same file is told from no
    /// other (rustc then reports the path), unless the module is a test's.
    pub out_of_reach: bool,
    /// The number of the macro call that writes it, when nothing tells where that is.
    pub macro_call: Option<u32>,
    /// Whether the text of the file has it: a macro writes any other one.
    declared: bool,
}

impl Handler {
    /// The handler of the signature `sig`, `others` being the rest of what is written
    /// of it.
    ///
    /// It stands where its name is written, which is in the file of the call when a
    /// macro of another file writes the rest (`crud!(list);`), its attribute and with
    /// it the call site included.
    pub fn of(sig: &syn::Signature, others: impl FnOnce() -> TokenStream) -> Self {
        let told = place_at(sig.ident.span(), sig.fn_token.span, others);
        let at = item_position(sig.ident.span());
        let name = crate::parser::ident_text(&sig.ident);
        let handler = Self::at(call_site_file(), &name, at, told.is_a_call());
        if !handler.declared {
            tell_the_call();
        }
        Self {
            macro_call: told.unplaced(),
            ..handler
        }
    }

    /// The handler called `name` that stands at `at` of `file`: where its name is, or
    /// (`in_a_call`) in the call of the macro that writes it.
    fn at(file: Option<PathBuf>, name: &str, at: LineColumn, in_a_call: bool) -> Self {
        let position = (at.line, at.column);
        let scope = file.as_deref().and_then(FileScope::of);
        let scope = scope.as_ref();
        let declared = scope.and_then(|scope| scope.fn_module(name, position));
        let test_only = scope.is_some_and(|scope| scope.fn_test_only(name, position));
        let (declared, inline_module) = match declared {
            Some(module) => (true, Some(module)),
            None => (false, inline_module_of(file.as_deref(), name, at)),
        };
        let unknown = scope.filter(|_| inline_module.is_none());
        let call = unknown.and_then(|scope| scope.call_module(position));
        let in_a_module = call.is_some_and(|module| !module.is_empty());
        Self {
            out_of_reach: in_a_module && (in_a_call || test_only || written_elsewhere()),
            file,
            inline_module,
            test_only,
            macro_call: None,
            declared,
        }
    }
}

/// Puts the handlers whose macro call another item of it has told the place of since
/// they were stored where they stand. Those out of reach there are no routes. The
/// others may stand in the file of the macro.
pub(super) fn place_the_rest(routes: &mut Vec<StoredRouteInfo>) {
    routes.retain_mut(|route| {
        let Some(call) = route.macro_call else {
            return true;
        };
        let told = place_of_call(call);
        let handler = told.map(|(file, at)| Handler::at(Some(file), &route.fn_name, at, true));
        let mut served = true;
        if let Some(handler) = handler {
            let file = handler.file.as_deref();
            route.file_path = file.map(|file| file.display().to_string());
            route.inline_module = handler.inline_module;
            route.own_test_only |= handler.test_only;
            route.macro_call = None;
            served = !handler.out_of_reach;
        }
        // Stored as the macro writes it: an alias in it is one of that file.
        if let Ok(signature) = syn::parse_str(&route.fn_sig_str) {
            let file = route.file_path.as_deref().map(Path::new);
            let module = route.inline_module.as_deref();
            route.fn_sig_str = stored_signature_for_handler(&signature, file, module);
        }
        served
    });
    crate::macro_storage::merge_unplaced(routes);
}

/// Says which handlers are not served because nothing tells where they stand, when
/// the file of the macro that writes them is none of the `scanned` route files.
pub fn warn_unplaced(routes: &[StoredRouteInfo], scanned: &[(PathBuf, u64)]) {
    if let Some(warning) = unplaced(routes, scanned) {
        eprintln!("{warning}");
    }
}

/// The text of [`warn_unplaced`]; `None` when there is no such handler.
pub(super) fn unplaced(routes: &[StoredRouteInfo], scanned: &[(PathBuf, u64)]) -> Option<String> {
    let cwd = file_cache::current_dir();
    let key = |file: &Path| crate::collector::route_file_key(file, &cwd);
    let mut names: Vec<String> = Vec::new();
    for route in routes.iter().filter(|route| route.macro_call.is_some()) {
        let file = route.file_path.as_deref().unwrap_or_default();
        let name = format!("`{}` (macro in {file})", route.fn_name);
        let written = key(Path::new(file));
        if !names.contains(&name) && !scanned.iter().any(|(file, _)| key(file) == written) {
            names.push(name);
        }
    }
    (!names.is_empty()).then(|| {
        format!(
            "warning: vespera: not served: {}. The macro that writes such a handler is \
             given nothing that stands in it, which is all that tells the route file it is \
             called in: hand it the name of the handler, its path or one of its types.",
            names.join(", ")
        )
    })
}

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
