//! Locate the function a `#[serde(default = "path")]` names, from the
//! deriving struct's own module.
//!
//! A bare name is looked up in the module that DEFINES the struct — the
//! inline `mod` it sits in, not the file's top level (where a same-named
//! function of another module would be picked, or none found).  A
//! `crate::a::b::f` path (what `schema_type!` re-roots a source field's
//! default function to) is looked up in that module's items; `self::` /
//! `super::` / `child::f` walk the inline modules of the struct's file, and
//! when that finds nothing (an out-of-line `mod defaults;`, `super::` past
//! the file's top level, a `use`-imported name) the path is resolved through
//! the crate's module tree from the struct's absolute module.

use std::cell::OnceCell;
use std::path::Path;
use std::sync::Arc;

use crate::parser::strip_raw_prefix_owned;
use crate::schema_macro::{file_cache, module_scope};

mod functions;
use functions::{Found, Functions};

fn ident_name(ident: &syn::Ident) -> String {
    strip_raw_prefix_owned(ident.to_string())
}

/// The segments of the function path `fn_path`, without raw prefixes. `None` for one that
/// names nothing a file of the crate holds (`::krate::f`, `<T as Trait>::f`).
fn path_segments(fn_path: &str) -> Option<Vec<String>> {
    let is_name = |segment: &str| {
        segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            && segment.starts_with(|first: char| !first.is_ascii_digit())
    };
    // The usual path is read without the compiler's lexer, a round trip to it.
    if fn_path.split("::").all(is_name) {
        return Some(fn_path.split("::").map(str::to_owned).collect());
    }
    let path: syn::Path = syn::parse_str(fn_path).ok()?;
    let names = path.segments.iter().map(|s| ident_name(&s.ident));
    path.leading_colon.is_none().then(|| names.collect())
}

/// Looks up the default functions the fields of one struct name.
pub(super) struct DefaultFns<'a> {
    struct_name: &'a str,
    /// The line its ident starts at.
    line: usize,
    file_path: &'a Path,
    /// The inline modules around it, outermost first; `None` in a file that cannot be read.
    chain: OnceCell<Option<Vec<String>>>,
    /// The functions of its file, from the first field that needs them.
    functions: OnceCell<Arc<Functions>>,
}

impl<'a> DefaultFns<'a> {
    /// Those of the struct named `struct_name` (its ident starting at `line`) in
    /// `file_path`.
    pub(super) const fn of(struct_name: &'a str, line: usize, file_path: &'a Path) -> Self {
        Self {
            struct_name,
            line,
            file_path,
            chain: OnceCell::new(),
            functions: OnceCell::new(),
        }
    }

    /// The literal value the default function `fn_path` returns.
    pub(super) fn value(&self, fn_path: &str) -> Option<serde_json::Value> {
        let segments = path_segments(fn_path)?;
        let (fn_name, module) = segments.split_last()?;
        if module.first().is_some_and(|first| first == "crate") {
            return crate_fn_value(module, fn_name);
        }
        // Read off the file's cached line index.
        let chain =
            || module_scope::item_module_chain_cached(self.file_path, self.struct_name, self.line);
        let chain = self.chain.get_or_init(chain).as_deref()?;
        // A function the file's text never names is no item of it: the default
        // functions `schema_type!` emits for its DTO (`default_<len>_<Dto>_<field>`)
        // exist only in the expansion, so parsing the file for them finds nothing.
        // A non-ASCII name is always looked up: rustc reads identifiers NFC
        // normalized, so the text may spell the same name with other code points.
        let named = || {
            !(chain.is_empty() && module.is_empty() && fn_name.is_ascii())
                || file_cache::get_file_content(self.file_path)
                    .is_some_and(|content| content.contains(fn_name.as_str()))
        };
        let found = self.declared(named).map_or(Found::Missing, |functions| {
            self.in_file(functions, chain, module, fn_name)
        });
        match found {
            Found::Unique(Some(value)) => Some(value),
            // A platform twin pair of the struct's own module: the module tree
            // would find the same pair again, so it is not searched (the search
            // is a whole-crate parse for a file the tree does not load).
            Found::Ambiguous => None,
            Found::Unique(None) | Found::Missing => {
                in_module_tree(&segments, chain, self.file_path)
            }
        }
    }

    /// The functions of the struct's file. When no derive has asked for them yet the file is
    /// parsed, if `named` says that one of them may be the one looked for.
    fn declared(&self, named: impl FnOnce() -> bool) -> Option<&Functions> {
        if let Some(functions) = self.functions.get() {
            return Some(functions);
        }
        let read = || named().then(|| functions::read(self.file_path)).flatten();
        let functions = functions::known(self.file_path).or_else(read)?;
        Some(self.functions.get_or_init(|| functions))
    }

    /// `fn_name` through `module` (`self` / `super` / child segments) from the struct in the
    /// inline module `chain`, among the `functions` of its file only.
    fn in_file(
        &self,
        functions: &Functions,
        chain: &[String],
        module: &[String],
        fn_name: &str,
    ) -> Found {
        if let [owner] = module
            && let Found::Unique(own) = functions.inline(chain)
        {
            // `Self::f` / `Type::f`: an associated function of an inherent
            // `impl` in the struct's module.
            let owner = if owner == "Self" {
                self.struct_name
            } else {
                owner
            };
            let found = own.associated(owner, fn_name, || {
                let mut here = module_scope::file_module(self.file_path).unwrap_or_default();
                here.extend_from_slice(chain);
                here
            });
            if matches!(found, Found::Unique(Some(_)) | Found::Ambiguous) {
                return found;
            }
        }
        let mut chain = chain.to_vec();
        for segment in module {
            match segment.as_str() {
                "self" => {}
                "super" => {
                    if chain.pop().is_none() {
                        return Found::Missing;
                    }
                }
                child => chain.push(child.to_string()),
            }
        }
        match functions.inline(&chain) {
            Found::Unique(functions) => functions.free(fn_name),
            Found::Missing => Found::Missing,
            // A twin pair of a module on the chain: the tree below would descend
            // into whichever twin comes first (R65-SM0-2).
            Found::Ambiguous => Found::Ambiguous,
        }
    }
}

/// The function `fn_name` of the crate module `module`, following `pub use`
/// re-exports (`pub use inner::role;`) when the module does not define it.
fn crate_fn_value(module: &[String], fn_name: &str) -> Option<serde_json::Value> {
    let free =
        |module: &[String], name: &str| functions::of_module(module)?.free(name).into_value();
    free(module, fn_name)
        .or_else(|| {
            let (target, name) = crate::schema_macro::reexported_item(module, fn_name)?;
            free(&target, &name)
        })
        // `crate::m::Type::f` (what `schema_type!` makes of a source field's
        // `Self::f`): an associated function of an inherent `impl Type` in `m`.
        .or_else(|| {
            let (owner, parent) = module.split_last()?;
            functions::of_module(parent)?
                .associated(owner, fn_name, || parent.to_vec())
                .into_value()
        })
}

/// Whether the leading segments `qualifier` of a type path, written in the
/// module `here` (absolute, `crate` first), name `here`: `crate` restarts
/// from the crate root, `self` stays, `super` steps out, a child name steps in.
fn qualifier_names_module(qualifier: &[String], here: &[String]) -> bool {
    let (mut module, rest) = match qualifier.split_first() {
        Some((first, rest)) if first == "crate" => (vec!["crate".to_string()], rest),
        _ => (here.to_vec(), qualifier),
    };
    for segment in rest {
        match segment.as_str() {
            "self" => {}
            "super" => {
                if module.pop().is_none() {
                    return false;
                }
            }
            child => module.push(child.to_string()),
        }
    }
    module == here
}

/// The value a std default function returns for a field of type `ty`:
/// `Default::default` (`std::default::Default::default`, `<T>::default`,
/// `<T as Default>::default`), `T::default` and a std container's / `String`'s
/// `T::new`, where `T` is the field's type. `None` for any other path.
pub(super) fn std_type_default(
    fn_path: &str,
    ty: &syn::Type,
    types: &super::TypeDefaults,
) -> Option<serde_json::Value> {
    let expr: syn::ExprPath = syn::parse_str(fn_path).ok()?;
    let segments: Vec<String> = expr
        .path
        .segments
        .iter()
        .map(|s| ident_name(&s.ident))
        .collect();
    let (function, owner) = segments.split_last()?;
    let is_default_trait = |path: &[String]| {
        matches!(path, [only] if only == "Default")
            || matches!(path, [root, module, name] if (root == "std" || root == "core")
                && module == "default" && name == "Default")
    };
    let last_name = |ty: &syn::Type| match ty {
        syn::Type::Path(path) => path.path.segments.last().map(|s| ident_name(&s.ident)),
        _ => None,
    };
    let field_ty = last_name(ty);
    let std_new = || {
        field_ty.as_deref().is_some_and(|name| {
            matches!(
                name,
                "String" | "Vec" | "VecDeque" | "HashSet" | "BTreeSet" | "HashMap" | "BTreeMap"
            )
        })
    };
    let applies = match &expr.qself {
        // `<T>::default` / `<T as Default>::default`, and `<T>::new` for a
        // std container `T` (the field's type).
        Some(qself) => {
            // The qualified type must be the field's own type for `default`
            // too (`<Other>::default` on a `Vec<String>` field is `Other`'s
            // default, not the field's; R23-SM2).
            let same_type = last_name(&qself.ty) == field_ty;
            (function == "default"
                && same_type
                && (owner.is_empty() && qself.position == 0
                    || is_default_trait(owner) && qself.position == owner.len()))
                || (function == "new"
                    && owner.is_empty()
                    && qself.position == 0
                    && std_new()
                    && last_name(&qself.ty) == field_ty)
        }
        None if function == "default" && is_default_trait(owner) => true,
        None => {
            let constructor = match function.as_str() {
                "default" => true,
                "new" => std_new(),
                _ => false,
            };
            constructor && owner.last().is_some() && owner.last() == field_ty.as_ref()
        }
    };
    if applies { types.value(ty) } else { None }
}

/// The function `segments` names from the struct's absolute module (the
/// file's module plus `chain`), through the crate's module tree: out-of-line
/// child modules, `super::` past the file and `use` imports included.
fn in_module_tree(
    segments: &[String],
    chain: &[String],
    file_path: &Path,
) -> Option<serde_json::Value> {
    let mut module = module_scope::file_module(file_path)?;
    module.extend(chain.iter().cloned());
    let module_scope::Resolved::Path(mut target) =
        module_scope::resolve_value_name(segments, &module)
    else {
        return None;
    };
    let fn_name = target.pop()?;
    if target.first().is_none_or(|root| root != "crate") {
        return None;
    }
    crate_fn_value(&target, &fn_name)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::{Value, json};

    use super::*;
    use crate::schema_macro::file_cache::{ast_parse_count, bump_epoch};

    /// The first struct of a file reads what the functions its fields name return, in every
    /// way their paths are written; the next one parses no file for them. The values follow
    /// an edit of each file.
    #[test]
    fn a_file_is_parsed_once_for_the_default_functions_of_its_structs() {
        const PATHS: [&str; 10] = [
            "own",
            "computed",
            "inner::own",
            "Self::own",
            "imported",
            "shared::size",
            "Page::limit",
            "crate::shared::size",
            "crate::shared::Page::limit",
            "Vec::new",
        ];
        let dir = tempfile::TempDir::new().unwrap();
        let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        let write = |name: &str, text: &str| {
            let file = src.join(name);
            std::fs::write(&file, text).unwrap();
            crate::trust::test_support::backdate(&file);
            file
        };
        write("lib.rs", "pub mod dto; pub mod shared;");
        write(
            "shared.rs",
            "pub fn size() -> u32 { 20 } pub struct Page; impl Page { pub fn limit() -> u32 { 5 } }",
        );
        let dto = |own: &str| {
            format!(
                "use crate::shared::{{self, Page, size as imported}};
                fn own() -> u32 {{ {own} }}
                fn computed() -> u32 {{ compute() }}
                mod inner {{ pub fn own() -> u32 {{ 8 }} }}
                struct First;
                struct Second;
                impl First {{ fn own() -> u32 {{ 9 }} }}
                impl Second {{ fn own() -> u32 {{ 10 }} }}"
            )
        };
        let file = write("dto.rs", &dto("7"));
        let values = |name: &str, line: usize| {
            bump_epoch();
            let functions = DefaultFns::of(name, line, &file);
            PATHS.map(|path| functions.value(path))
        };
        let expected = |own: u32, own_of_type: u32, size: u32| {
            let known = |value: u32| Some(json!(value));
            let values: [Option<Value>; PATHS.len()] = [
                known(own),
                None,
                known(8),
                known(own_of_type),
                known(size),
                known(size),
                known(5),
                known(size),
                known(5),
                None,
            ];
            values
        };
        assert_eq!(values("First", 5), expected(7, 9, 20));
        let parsed = ast_parse_count();
        assert_eq!(values("Second", 6), expected(7, 10, 20));
        assert_eq!(ast_parse_count(), parsed, "a field parsed a file again");

        write(
            "shared.rs",
            "pub fn size() -> u32 { 200 } pub struct Page; impl Page { pub fn limit() -> u32 { 5 } }",
        );
        assert_eq!(values("First", 5), expected(7, 9, 200));
        write("dto.rs", &dto("70"));
        assert_eq!(values("First", 5), expected(70, 9, 200));
    }

    /// The default function `schema_type!` makes for a DTO is in no file: a file that does
    /// not name it is not parsed for it, whichever derive asks first.
    #[test]
    fn a_function_the_file_does_not_name_costs_no_parse() {
        let dir = tempfile::TempDir::new().unwrap();
        let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        let file = dir.path().join("generated.rs");
        std::fs::write(&file, "struct Dto; fn other() -> u32 { 1 }").unwrap();
        bump_epoch();
        let functions = DefaultFns::of("Dto", 1, &file);
        assert_eq!(functions.value("default_3_Dto_page"), None);
        assert!(functions.functions.get().is_none() && functions::known(&file).is_none());
        // A name with other letters may be spelled otherwise in the text: it is looked up.
        assert_eq!(functions.value("값"), None);
        assert!(functions::known(&file).is_some());
        assert_eq!(functions.value("other"), Some(json!(1)));
    }

    /// A path of plain names is split as the lexer reads it, every other one goes through
    /// the lexer. No names come back for a path that names nothing in a file of the crate.
    #[rstest]
    #[case::bare("limit", &["limit"])]
    #[case::qualified("crate::defaults::limit_2", &["crate", "defaults", "limit_2"])]
    #[case::relative("super::_f", &["super", "_f"])]
    #[case::associated("Self::limit", &["Self", "limit"])]
    #[case::raw("r#type", &["type"])]
    #[case::raw_segment("self::r#mod::f", &["self", "mod", "f"])]
    #[case::non_ascii("기본::값", &["기본", "값"])]
    #[case::turbofish("Vec::<String>::new", &["Vec", "new"])]
    #[case::spaced("a :: b", &["a", "b"])]
    #[case::of_a_crate("::krate::f", &[])]
    #[case::of_a_qualified_self("<T as Tr>::f", &[])]
    #[case::digits_first("a::2b", &[])]
    #[case::open_end("a::", &[])]
    #[case::empty("", &[])]
    fn a_function_path_is_split_into_its_names(#[case] fn_path: &str, #[case] expected: &[&str]) {
        assert_eq!(path_segments(fn_path).unwrap_or_default(), expected);
    }

    /// R98-SM0-1: the qualifier of an `impl` path resolves to the module it is
    /// written in (`here`) only through `crate`, `self`, `super` steps and
    /// child names; a `super` past the crate root names nothing.
    #[rstest]
    #[case::bare(&[], &["crate", "m"], true)]
    #[case::crate_root(&["crate"], &["crate"], true)]
    #[case::crate_path(&["crate", "m"], &["crate", "m"], true)]
    #[case::self_path(&["self"], &["crate", "m"], true)]
    #[case::super_then_child(&["super", "m"], &["crate", "m"], true)]
    #[case::super_is_another_module(&["super"], &["crate", "m"], false)]
    #[case::super_past_the_root(&["super", "super"], &["crate"], false)]
    #[case::other_child(&["other"], &["crate", "m"], false)]
    #[case::crate_to_another_module(&["crate", "other"], &["crate", "m"], false)]
    fn qualifier_names_the_module_it_is_written_in(
        #[case] qualifier: &[&str],
        #[case] here: &[&str],
        #[case] expected: bool,
    ) {
        let qualifier: Vec<String> = qualifier.iter().map(ToString::to_string).collect();
        let here: Vec<String> = here.iter().map(ToString::to_string).collect();
        assert_eq!(qualifier_names_module(&qualifier, &here), expected);
    }
}
