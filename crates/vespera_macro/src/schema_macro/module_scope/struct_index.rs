//! The structs of the crate's modules, and their definitions as text.
//!
//! Where a struct is written is read off the one fallback parse of its file
//! ([`Structs`], part of the index of its module), so a struct is found, or
//! known not to be there, without parsing anything. Its definition is the text
//! the compiler prints for it, the text the struct's own derive stores, so it
//! is read by the thread that asks, with that thread's lexer: out of the bytes
//! of that one struct, the first time somebody asks for it.
//!
//! (A lookup used to parse the whole file: once per `schema_type!` call in
//! what goes through the module tree, 300 parses of one 517 KB file for its 300
//! DTOs, then once per module for its structs, once more for its scope and once
//! more for the file by its path.)

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::ops::Range;
use std::path::Path;

use quote::quote;

use super::declared::{ModuleIndex, located};
use super::{file_cache, file_lines, ident_name};
use crate::schema_macro::cfg_eval;

/// The structs of one module the build keeps, by name (raw prefix stripped).
#[cfg_attr(test, derive(Debug))]
pub(super) struct Structs(HashMap<String, Written>);

/// Where the text of a struct is.
#[cfg_attr(test, derive(Debug))]
struct Written {
    /// Its bytes in the text of the file, attributes included.
    bytes: Range<usize>,
    /// Whether the module declares the name again (`#[cfg]` twins the macro
    /// cannot tell apart): the first one is the module's.
    twins: bool,
}

impl Structs {
    /// The structs of `items`, whose spans count the bytes of the file's text
    /// from `base`.
    pub(super) fn of(items: &[syn::Item], base: usize) -> Self {
        let mut structs = HashMap::new();
        for item in items {
            let syn::Item::Struct(item) = item else {
                continue;
            };
            if cfg_eval::compiled_out(&item.attrs) {
                continue;
            }
            match structs.entry(ident_name(&item.ident)) {
                Entry::Occupied(mut first) => {
                    let first: &mut Written = first.get_mut();
                    first.twins = true;
                }
                Entry::Vacant(free) => {
                    let bytes = bytes_of(item);
                    free.insert(Written {
                        bytes: base + bytes.start..base + bytes.end,
                        twins: false,
                    });
                }
            }
        }
        Self(structs)
    }
}

/// The bytes `item` was parsed from, its attributes included.
fn bytes_of(item: &syn::ItemStruct) -> Range<usize> {
    let vis = match &item.vis {
        syn::Visibility::Public(public) => public.span,
        syn::Visibility::Restricted(restricted) => restricted.pub_token.span,
        syn::Visibility::Inherited => item.struct_token.span,
    };
    let first = item.attrs.first().map_or(vis, |attr| attr.pound_token.span);
    let last = match (&item.fields, item.semi_token) {
        (syn::Fields::Named(fields), None) => fields.brace_token.span.close(),
        // Every other struct ends in its `;`.
        (_, semi) => semi.map_or(first, |semi| semi.span),
    };
    first.byte_range().start..last.byte_range().end
}

/// The definitions this thread has read out of one version of a file, by the
/// byte each starts at.
#[derive(Default)]
struct Definitions(RefCell<HashMap<usize, String>>);

/// What this thread asked of [`definition`] (the profile report).
#[derive(Clone, Copy, Default)]
pub struct DefinitionCounts {
    /// Definitions read out of their file.
    pub read: usize,
    /// The bytes of their text.
    pub bytes: usize,
    /// Definitions handed out again.
    pub hits: usize,
}

thread_local! {
    static COUNTS: Cell<DefinitionCounts> = const {
        Cell::new(DefinitionCounts { read: 0, bytes: 0, hits: 0 })
    };
}

/// What this thread has read of its structs' definitions so far.
pub fn definition_counts() -> DefinitionCounts {
    COUNTS.get()
}

/// The struct `written` in the file at `path` as this thread's tokens print it.
fn definition(path: &Path, written: &Written) -> Option<String> {
    let counts = COUNTS.get();
    // Kept while the file reads the same: the index that has `written` is one
    // of the same version, as every read of an expansion is.
    let kept = file_cache::derived(path, |_| Definitions::default())?;
    if let Some(text) = kept.0.borrow().get(&written.bytes.start) {
        COUNTS.set(DefinitionCounts {
            hits: counts.hits + 1,
            ..counts
        });
        return Some(text.clone());
    }
    let content = file_cache::get_file_content(path)?;
    let item = file_cache::parse_struct_cached(content.get(written.bytes.clone())?).ok()?;
    let text = quote!(#item).to_string();
    COUNTS.set(DefinitionCounts {
        read: counts.read + 1,
        bytes: counts.bytes + text.len(),
        ..counts
    });
    let mut texts = kept.0.borrow_mut();
    texts.insert(written.bytes.start, text.clone());
    Some(text)
}

/// Token-string definition of the struct `name` the module at `module_path`
/// defines (`crate::a::b` or `a::b`, as [`super::module_items`] reads it).
/// `None` when the module is not found or defines no such struct.
pub fn module_struct(module_path: &[String], name: &str) -> Option<String> {
    let module = located(module_path)?;
    definition(&module.file, module.index.structs.0.get(name)?)
}

/// Token-string definition of the struct `name` (`r#type` and `type` are one) at
/// the top level of the file at `path`. `None` when the file cannot be read or
/// parsed, or defines no such struct.
pub fn file_struct(path: &Path, name: &str) -> Option<String> {
    let lines = file_lines(path)?;
    let name = name.strip_prefix("r#").unwrap_or(name);
    definition(path, lines.top.structs.0.get(name)?)
}

/// The struct `name` defined anywhere in the file at `path` (inline modules
/// included) when exactly one such struct exists, with the inline module chain.
/// Structs and inline modules the compiler drops by `#[cfg]` do not count.
pub fn unique_nested_struct(path: &Path, name: &str) -> Option<(String, Vec<String>)> {
    type Found<'a> = Vec<(&'a Written, Vec<String>)>;
    fn walk<'a>(
        module: &'a ModuleIndex,
        name: &str,
        chain: &mut Vec<String>,
        found: &mut Found<'a>,
    ) {
        let own = module.structs.0.get(name);
        found.extend(own.map(|written| (written, chain.clone())));
        for child in module.mods.iter().filter(|child| !child.compiled_out) {
            if let Some(inner) = &child.inline {
                chain.push(child.name.clone());
                walk(inner, name, chain, found);
                chain.pop();
            }
        }
    }
    let lines = file_lines(path)?;
    let mut found = Vec::new();
    walk(&lines.top, name, &mut Vec::new(), &mut found);
    let (written, chain) = found.pop().filter(|_| found.is_empty())?;
    let definition = definition(path, Some(written).filter(|written| !written.twins)?)?;
    Some((definition, chain))
}

/// The definition a walk of the module's items gives the struct `name`: what
/// the index must hand out for it.
#[cfg(test)]
pub fn struct_in_items(items: &[syn::Item], name: &str) -> Option<String> {
    items.iter().find_map(|item| match item {
        syn::Item::Struct(item)
            if ident_name(&item.ident) == name && !cfg_eval::compiled_out(&item.attrs) =>
        {
            Some(quote!(#item).to_string())
        }
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::super::{module_items, module_walks};
    use super::*;
    use crate::schema_macro::file_cache::bump_epoch;

    fn path(module: &str) -> Vec<String> {
        module.split("::").map(String::from).collect()
    }

    /// A crate whose `crate::models` is an inline module of the root holding
    /// `models`: what a lookup reads through the module tree, never through
    /// the definitions of a file of its own.
    fn crate_with(models: &str) -> (tempfile::TempDir, impl Drop) {
        let dir = tempfile::TempDir::new().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        let lib = src.join("lib.rs");
        std::fs::write(&lib, format!("pub mod models {{ {models} }}\n")).unwrap();
        // Outside the racy window: the fingerprint then vouches for the text.
        crate::trust::test_support::backdate(&lib);
        let guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        bump_epoch();
        (dir, guard)
    }

    /// The module is looked for once however many structs are asked of it, in
    /// one expansion or in the next ones: 300 `schema_type!` calls of one
    /// source file used to parse that file 300 times.
    #[test]
    fn a_module_is_walked_once_while_its_files_are_unchanged() {
        let models = "pub struct A { pub a: u8 } pub struct B { pub b: u8 } \
                      #[cfg(any())] pub struct Gone; pub struct r#Raw;";
        let (_dir, _guard) = crate_with(models);
        let module = path("crate::models");
        let (before, read) = (module_walks(), definition_counts());
        let a = module_struct(&module, "A").unwrap();
        assert!(a.contains("pub a : u8"), "{a}");
        assert_eq!(module_walks() - before, 1);
        for _ in 0..3 {
            bump_epoch();
            assert_eq!(module_struct(&module, "A").as_deref(), Some(a.as_str()));
            assert!(module_struct(&module, "B").unwrap().contains("pub b : u8"));
            // One the build drops is no definition; a raw name is its name.
            assert_eq!(module_struct(&module, "Gone"), None);
            assert!(module_struct(&module, "Raw").is_some());
            assert_eq!(module_struct(&module, "Missing"), None);
        }
        assert_eq!(module_walks() - before, 1, "the same content is one walk");
        // A module that is not there is remembered too.
        assert_eq!(module_struct(&path("crate::nowhere"), "A"), None);
        assert_eq!(module_struct(&path("crate::nowhere"), "A"), None);
        assert_eq!(module_walks() - before, 2);
        // `A`, `B` and `Raw`, each read once and handed out again.
        let now = definition_counts();
        assert_eq!((now.read - read.read, now.hits - read.hits), (3, 7));
        assert!(now.bytes - read.bytes > a.len());
    }

    /// An edit of a file the walk read is seen by the next expansion (which
    /// starts with an epoch bump), and the definition a hit hands out is the
    /// one the items give: a hit and a miss expand to the same tokens.
    #[test]
    fn an_edit_is_a_new_walk() {
        let (dir, _guard) = crate_with("pub struct A { pub a: u8 }");
        let module = path("crate::models");
        let before = module_walks();
        assert!(module_struct(&module, "A").unwrap().contains("pub a : u8"));
        assert_eq!(module_struct(&module, "B"), None);

        let lib = dir.path().join("src/lib.rs");
        let edited = "pub mod models { pub struct A { pub renamed: u16 } pub struct B; }\n";
        std::fs::write(&lib, edited).unwrap();
        // Within the expansion that read the file nothing is read again.
        assert!(module_struct(&module, "A").unwrap().contains("pub a : u8"));
        assert_eq!(module_walks() - before, 1);
        bump_epoch();
        let a = module_struct(&module, "A").unwrap();
        assert!(a.contains("pub renamed : u16"), "{a}");
        assert!(module_struct(&module, "B").is_some());
        assert_eq!(module_walks() - before, 2);

        let items = module_items(&module).unwrap();
        assert_eq!(struct_in_items(&items, "A"), Some(a));
    }

    /// A crate of the files `files` (path below `src`, text).
    fn crate_of(files: &[(&str, &str)]) -> (tempfile::TempDir, impl Drop + use<>) {
        let dir = tempfile::TempDir::new().unwrap();
        for (name, text) in files {
            let file = dir.path().join("src").join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, text).unwrap();
            crate::trust::test_support::backdate(&file);
        }
        let guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        bump_epoch();
        (dir, guard)
    }

    /// The field of `crate::models::A` as a lookup finds it.
    fn field_of_a() -> Option<String> {
        let a = module_struct(&path("crate::models"), "A")?;
        let a: syn::ItemStruct = syn::parse_str(&a).unwrap();
        let field = a.fields.iter().next().unwrap();
        Some(field.ident.as_ref().unwrap().to_string())
    }

    /// A struct depends on every file the walk to its module read or looked
    /// for, not only on the one that holds it: a stale definition would be a DTO of
    /// a struct the crate no longer has. `mod models;` is `models.rs`, else
    /// `models/mod.rs`: the first was looked for and found missing.
    #[test]
    fn a_file_the_walk_only_looked_for_is_an_input() {
        let files = [
            ("lib.rs", "pub mod models;"),
            ("models/mod.rs", "pub struct A { pub directory: u8 }"),
        ];
        let (dir, _guard) = crate_of(&files);
        assert_eq!(field_of_a().as_deref(), Some("directory"));
        let file = dir.path().join("src/models.rs");
        std::fs::write(file, "pub struct A { pub file: u8 }").unwrap();
        bump_epoch();
        assert_eq!(field_of_a().as_deref(), Some("file"));
    }

    /// The target of a `#[path]` is read like any module file.
    #[test]
    fn the_target_of_a_path_attribute_is_an_input() {
        let files = [
            ("lib.rs", "#[path = \"placed.rs\"] pub mod models;"),
            ("placed.rs", "pub struct A { pub before: u8 }"),
        ];
        let (dir, _guard) = crate_of(&files);
        assert_eq!(field_of_a().as_deref(), Some("before"));
        let file = dir.path().join("src/placed.rs");
        std::fs::write(file, "pub struct A { pub after: u8 }").unwrap();
        bump_epoch();
        assert_eq!(field_of_a().as_deref(), Some("after"));
    }

    /// The file that declares the module says where it lives: a `#[path]`
    /// (or an inline body) its `mod` declaration gains moves the module while
    /// the file that held it is unchanged.
    #[rstest::rstest]
    #[case::path("#[path = \"placed.rs\"] pub mod models;", Some("placed"))]
    #[case::inline("pub mod models { pub struct A { pub inline: u8 } }", Some("inline"))]
    #[case::inline_without_it("pub mod models { pub struct B; }", None)]
    fn the_declaring_file_is_an_input(#[case] declared: &str, #[case] expected: Option<&str>) {
        let files = [
            ("lib.rs", "pub mod models;"),
            ("models.rs", "pub struct A { pub plain: u8 }"),
            ("placed.rs", "pub struct A { pub placed: u8 }"),
        ];
        let (dir, _guard) = crate_of(&files);
        assert_eq!(field_of_a().as_deref(), Some("plain"));
        std::fs::write(dir.path().join("src/lib.rs"), declared).unwrap();
        bump_epoch();
        assert_eq!(field_of_a().as_deref(), expected);
    }

    /// One thread may expand for several crates (a long-lived host):
    /// `crate::models` is the one of the crate being expanded. The
    /// module is inline in the root, so it is read through the module tree,
    /// whose root is the layout's.
    #[test]
    fn a_module_belongs_to_its_crate() {
        let root = |field: &str| format!("pub mod models {{ pub struct A {{ pub {field}: u8 }} }}");
        let (first, guard) = crate_of(&[("lib.rs", &root("first"))]);
        assert_eq!(field_of_a().as_deref(), Some("first"));
        drop(guard);
        let (_second, guard) = crate_of(&[("lib.rs", &root("second"))]);
        assert_eq!(field_of_a().as_deref(), Some("second"));
        drop(guard);
        // Back in the first crate, whose files did not change: its own index.
        let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", first.path());
        bump_epoch();
        let before = module_walks();
        assert_eq!(field_of_a().as_deref(), Some("first"));
        assert_eq!(module_walks(), before, "kept per crate layout");
    }

    /// Every question of a module is answered from the one line-accurate parse
    /// of its file, in whatever order it is asked: the scope, the structs, and
    /// where its child modules are. (Round 10 parsed the module's files once for
    /// its structs and once for its scope; a module whose scope was asked for
    /// first was still parsed twice after round 11.)
    #[rstest::rstest]
    #[case::structs_first(true)]
    #[case::scope_first(false)]
    fn a_module_is_parsed_for_nothing_of_its_own(#[case] structs_first: bool) {
        use super::super::{Namespace, module_scope};
        use crate::schema_macro::file_cache::ast_parse_count;
        let models = "use std::fmt::Debug; pub struct A { pub a: u8 } fn f() {} pub mod inner;";
        let files = [
            ("lib.rs", "pub mod models;"),
            ("models.rs", models),
            ("models/inner.rs", "pub struct B;"),
        ];
        let (_dir, _guard) = crate_of(&files);
        let before = ast_parse_count();
        let structs = || {
            assert!(module_struct(&path("models"), "A").is_some());
            assert!(module_struct(&path("models::inner"), "B").is_some());
        };
        let scope = || {
            let scope = module_scope(&path("crate::models")).unwrap();
            assert!(scope.defines("A", Namespace::Type) && scope.defines("f", Namespace::Value));
            assert_eq!(scope.imports["Debug"], [path("std::fmt::Debug")]);
        };
        for _ in 0..2 {
            if structs_first {
                structs();
            }
            scope();
            structs();
            bump_epoch();
        }
        assert_eq!(ast_parse_count(), before, "no parse of its own");
        // The items themselves are one parse of the module's file.
        assert_eq!(module_items(&path("crate::models")).unwrap().len(), 4);
        assert_eq!(ast_parse_count() - before, 1);
    }

    /// The definition of every struct of a file is the text a walk of the
    /// parsed file gives, wherever it stands and whatever stands around it: the
    /// bytes its index has are the struct's own.
    #[rstest::rstest]
    #[case::plain("", "\n")]
    #[case::carriage_returns("", "\r\n")]
    #[case::byte_order_mark("\u{feff}", "\n")]
    #[case::two_marks("\u{feff}\u{feff}", "\n")]
    #[case::shebang("#!/usr/bin/env run-cargo-script é\n", "\n")]
    #[case::mark_and_shebang("\u{feff}#!/usr/bin/env 한글\r\n", "\r\n")]
    #[case::inner_attribute("#![allow(dead_code)]\n", "\n")]
    fn a_definition_is_what_a_parse_of_the_file_gives(#[case] head: &str, #[case] newline: &str) {
        let source = "//! Crate docs, 한글.
/* a comment */ pub struct Named { pub a: u8 } /* after */
/// Docs of é.
///
#[derive(Clone)] // why
#[serde(rename = \"ß\")]
pub(crate) struct Tuple(pub(in crate::inner) u8, String) where u8: Copy;
struct Unit;pub struct Next<'a, T: Default = u8>(&'a T);
/** block docs
    of two lines */
struct WithWhere<T> where T: Clone, { r#type: T, }
pub mod inner {
    #[cfg(any())] pub struct Dropped;
    #[doc = \"written out\"] struct r#Raw { b: [u8; { struct Local; 3 }] }
    pub mod deeper { pub(super) struct Deep {} }
}
fn body() { struct InBody; }
macro_rules! make { () => { struct Made; } }
pub struct Last;"
            .replace('\n', newline);
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("a.rs");
        let text = format!("{head}{source}");
        std::fs::write(&file, &text).unwrap();
        bump_epoch();
        let parsed = syn::parse_file(&text).unwrap();
        let named = ["Named", "Tuple", "Unit", "Next", "WithWhere", "Last"];
        for name in named {
            let expected = struct_in_items(&parsed.items, name).unwrap();
            assert_eq!(file_struct(&file, name), Some(expected));
        }
        for (name, chain) in [("Raw", vec!["inner"]), ("Deep", vec!["inner", "deeper"])] {
            let mut items = parsed.items.clone();
            for module in &chain {
                items = items
                    .into_iter()
                    .find_map(|item| match item {
                        syn::Item::Mod(found) if found.ident == module => Some(found.content?.1),
                        _ => None,
                    })
                    .unwrap();
            }
            let expected = struct_in_items(&items, name).unwrap();
            let chain: Vec<String> = chain.iter().map(ToString::to_string).collect();
            assert_eq!(unique_nested_struct(&file, name), Some((expected, chain)));
        }
        for none in ["Dropped", "Local", "InBody", "Made"] {
            assert_eq!(unique_nested_struct(&file, none), None, "{none}");
        }
    }

    /// A definition kept as text reads back as the struct the file holds:
    /// what a schema's description is made of (doc lines with quotes,
    /// backslashes, braces and non-ASCII text, a block comment of several
    /// lines) and what an attribute says (a raw string, a negative default,
    /// literal suffixes, a lifetime) are the same values.
    #[test]
    fn a_definition_reads_back_as_written() {
        let source = r#"
            /// A "quoted" line, a \ and a {brace}.
            ///   indented, then 한글 and é.
            /** a block
                of two lines */
            #[serde(rename = r"raw \name")]
            pub struct A<'a> {
                /// Field doc with `code` and a trailing \
                #[sea_orm(default_value = -1)]
                #[schema(example = 1.5f32, minimum = 0x10u8, pattern = r"^\d+$")]
                pub a: &'a str,
            }"#;
        let (_dir, _guard) = crate_of(&[("lib.rs", &format!("pub mod models {{ {source} }}"))]);
        let kept = module_struct(&path("crate::models"), "A").unwrap();
        let kept: syn::ItemStruct = syn::parse_str(&kept).unwrap();
        let written: syn::ItemStruct = syn::parse_str(source).unwrap();
        assert_eq!(kept, written);
        let docs = crate::parser::schema::extract_doc_comment(&kept.attrs).unwrap();
        assert!(
            docs.contains(r#"A "quoted" line, a \ and a {brace}."#),
            "{docs}"
        );
        assert!(
            docs.contains("한글 and é") && docs.contains("of two lines"),
            "{docs}"
        );
    }

    /// Of two structs of one name (`#[cfg]` twins) the index keeps the first
    /// the build does not drop, the one a walk of the items finds; a struct
    /// of an inline child module, an enum and a type alias are no struct of
    /// the module.
    #[test]
    fn the_first_struct_the_build_keeps_is_the_modules() {
        let models = "#[cfg(any())] pub struct A { pub dropped: u8 } \
                      #[cfg(feature = \"x\")] pub struct A { pub first: u8 } \
                      #[cfg(not(feature = \"x\"))] pub struct A { pub second: u8 } \
                      pub mod inner { pub struct Nested; } \
                      pub enum E { V } pub type T = u8; pub union U { a: u8 }";
        let (_dir, _guard) = crate_of(&[("lib.rs", &format!("pub mod models {{ {models} }}"))]);
        assert_eq!(field_of_a().as_deref(), Some("first"));
        let module = path("crate::models");
        for other in ["Nested", "E", "T", "U", "inner"] {
            assert_eq!(module_struct(&module, other), None, "{other}");
        }
        assert!(module_struct(&path("crate::models::inner"), "Nested").is_some());
    }
}
