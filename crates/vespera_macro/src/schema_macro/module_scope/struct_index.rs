//! The struct definitions of one module as text, kept across expansions.
//!
//! [`module_items`] parses every file on a module's path in full, and its
//! `syn` items cannot outlive the expansion that parsed them (they hold
//! compiler-bridge handles, see `file_cache`). A struct lookup that goes
//! through the module tree read them once per `schema_type!` call: a source
//! in an inline `mod` or behind `#[path]`, a bare name the call site imports
//! (`use crate::models::User;` then `schema_type!(Dto from User)`), a
//! re-export. 300 DTOs of one 517 KB file were 300 parses of that file, 52 s
//! of the 55 s the crate took to check.
//!
//! A definition is a string, so one walk per module is kept instead, like a
//! module's scope ([`super::module_scope`]): while every file the walk
//! opened, or probed and found missing, is unchanged (`file_cache::Tracked`,
//! confirmed once per expansion outside rustc), swept like every path-keyed
//! cache. The text is what [`struct_in_items`] gives for the same items, so a
//! hit and a miss hand `schema_type!` the same definition.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use quote::quote;

use super::super::crate_layout::crate_layout;
use super::super::file_cache::{PerLayout, Tracked, tracked};
use super::{from_crate_root, ident_name, module_items};

/// The definitions of a module's structs by name (raw prefix stripped).
type Index = Rc<HashMap<String, String>>;

/// Module path (`crate::..`) -> its index, per crate layout.
type Memo = PerLayout<Vec<String>, Option<Index>>;

thread_local! {
    static INDEXES: RefCell<Memo> = const { RefCell::new(PerLayout::new()) };
    /// How many indexes this thread built (each is one walk of the module
    /// tree, a full parse of every file on the way).
    #[cfg(test)]
    static BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many indexes this thread has built so far.
#[cfg(test)]
pub fn index_builds() -> usize {
    BUILDS.with(std::cell::Cell::get)
}

/// The inputs the index of `module_path` (`crate::..`) was computed from.
#[cfg(test)]
pub fn index_inputs(module_path: &[String]) -> Option<Vec<String>> {
    let layout = crate_layout();
    INDEXES.with(|memo| {
        let memo = memo.borrow();
        memo.inputs_of(layout.as_ref(), &module_path.to_vec())
    })
}

/// Token-string definition of the top-level struct `name` in `items` (one
/// the compiler drops by `#[cfg]` is skipped; of twins the first wins).
#[cfg(test)]
pub fn struct_in_items(items: &[syn::Item], name: &str) -> Option<String> {
    index_of(items).remove(name)
}

/// Every struct of `items` the build keeps, the first of a name.
fn index_of(items: &[syn::Item]) -> HashMap<String, String> {
    let mut index = HashMap::new();
    for item in items {
        if let syn::Item::Struct(item) = item
            && !super::super::cfg_eval::compiled_out(&item.attrs)
        {
            index
                .entry(ident_name(&item.ident))
                .or_insert_with(|| quote!(#item).to_string());
        }
    }
    index
}

/// Token-string definition of the struct `name` the module at `module_path`
/// defines (`crate::a::b` or `a::b`, as [`module_items`] reads it). `None`
/// when the module is not found or defines no such struct.
pub fn module_struct(module_path: &[String], name: &str) -> Option<String> {
    // One module is one entry, however its path is written: a lookup of a
    // qualified source asks for `a::b`, one of an import for `crate::a::b`.
    let module_path = &*from_crate_root(module_path)?;
    let layout = crate_layout();
    let layout = layout.as_ref();
    let cached = INDEXES.with(|memo| memo.borrow_mut().get(layout, module_path));
    let index = cached.unwrap_or_else(|| {
        #[cfg(test)]
        BUILDS.with(|builds| builds.set(builds.get() + 1));
        // The lookup that asks for a struct of the module asks for the
        // module's scope next: both come from this one parse of its files
        // (cycle 2 round 11; round 10 parsed them once for each).
        let ((index, scope), deps) = tracked(|| {
            let items = module_items(module_path);
            let index = items.as_deref().map(|items| Rc::new(index_of(items)));
            let scope = items.and_then(|items| super::scope_from(module_path, &items));
            (index, scope)
        });
        if let Some(scope) = scope {
            super::keep_scope(module_path, scope, deps.clone());
        }
        let entry = Tracked::of(index.clone(), deps);
        INDEXES.with(|memo| {
            let mut memo = memo.borrow_mut();
            memo.insert(layout, module_path.to_vec(), entry);
        });
        index
    });
    index?.get(name).cloned()
}

/// What this thread's indexes keep alive: modules, and bytes of definition
/// text (the profile report).
pub fn retained() -> (usize, usize) {
    INDEXES.with(|memo| {
        let memo = memo.borrow();
        let indexes = memo.values().flatten();
        let bytes = indexes.flat_map(|index| index.values()).map(String::len);
        (memo.count(), bytes.sum())
    })
}

#[cfg(test)]
mod tests {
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

    /// The module is walked once however many structs are asked of it, in
    /// one expansion or in the next ones: 300 `schema_type!` calls of one
    /// source file used to parse that file 300 times.
    #[test]
    fn a_module_is_walked_once_while_its_files_are_unchanged() {
        let models = "pub struct A { pub a: u8 } pub struct B { pub b: u8 } \
                      #[cfg(any())] pub struct Gone; pub struct r#Raw;";
        let (_dir, _guard) = crate_with(models);
        let module = path("crate::models");
        let before = index_builds();
        let a = module_struct(&module, "A").unwrap();
        assert!(a.contains("pub a : u8"), "{a}");
        assert_eq!(index_builds() - before, 1);
        for _ in 0..3 {
            bump_epoch();
            assert_eq!(module_struct(&module, "A").as_deref(), Some(a.as_str()));
            assert!(module_struct(&module, "B").unwrap().contains("pub b : u8"));
            // One the build drops is no definition; a raw name is its name.
            assert_eq!(module_struct(&module, "Gone"), None);
            assert!(module_struct(&module, "Raw").is_some());
            assert_eq!(module_struct(&module, "Missing"), None);
        }
        assert_eq!(index_builds() - before, 1, "the same content is one walk");
        // A module that is not there is remembered too.
        assert_eq!(module_struct(&path("crate::nowhere"), "A"), None);
        assert_eq!(module_struct(&path("crate::nowhere"), "A"), None);
        assert_eq!(index_builds() - before, 2);
        let (modules, bytes) = retained();
        assert!(
            modules >= 2 && bytes >= a.len(),
            "{modules} modules, {bytes} bytes"
        );
    }

    /// An edit of a file the walk read is seen by the next expansion (which
    /// starts with an epoch bump), and the definition a hit hands out is the
    /// one the items give: a hit and a miss expand to the same tokens.
    #[test]
    fn an_edit_is_a_new_walk() {
        let (dir, _guard) = crate_with("pub struct A { pub a: u8 }");
        let module = path("crate::models");
        let before = index_builds();
        assert!(module_struct(&module, "A").unwrap().contains("pub a : u8"));
        assert_eq!(module_struct(&module, "B"), None);

        let lib = dir.path().join("src/lib.rs");
        let edited = "pub mod models { pub struct A { pub renamed: u16 } pub struct B; }\n";
        std::fs::write(&lib, edited).unwrap();
        // Within the expansion that read the file nothing is read again.
        assert!(module_struct(&module, "A").unwrap().contains("pub a : u8"));
        assert_eq!(index_builds() - before, 1);
        bump_epoch();
        let a = module_struct(&module, "A").unwrap();
        assert!(a.contains("pub renamed : u16"), "{a}");
        assert!(module_struct(&module, "B").is_some());
        assert_eq!(index_builds() - before, 2);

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

    /// The field of `crate::models::A` as the index has it.
    fn field_of_a() -> Option<String> {
        let a = module_struct(&path("crate::models"), "A")?;
        let a: syn::ItemStruct = syn::parse_str(&a).unwrap();
        let field = a.fields.iter().next().unwrap();
        Some(field.ident.as_ref().unwrap().to_string())
    }

    /// The index depends on every file its walk read or looked for, not only
    /// on the one that holds the struct: a stale definition would be a DTO of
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

    /// One thread may expand for several crates (a long-lived host): the
    /// index of `crate::models` is the one of the crate being expanded. The
    /// module is inline in the root, so it is read through the module tree,
    /// whose root is the layout's.
    #[test]
    fn an_index_belongs_to_its_crate() {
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
        let before = index_builds();
        assert_eq!(field_of_a().as_deref(), Some("first"));
        assert_eq!(index_builds(), before, "kept per crate layout");
    }

    /// The parse that gives a module's struct index gives its scope too: the
    /// lookup that found a struct there resolves the names of its fields in
    /// that scope next (round 10 parsed the module's files once for each).
    /// A scope the thread already has is kept.
    #[test]
    fn the_walk_of_an_index_gives_the_scope() {
        use crate::schema_macro::file_cache::ast_parse_count;
        use crate::schema_macro::module_scope::module_scope;
        let root = "pub mod models { use std::fmt::Debug; pub struct A { pub a: u8 } fn f() {} } \
                    pub mod scoped { pub struct B; }";
        let (_dir, _guard) = crate_of(&[("lib.rs", root)]);
        let before = ast_parse_count();
        assert!(module_struct(&path("models"), "A").is_some());
        assert_eq!(ast_parse_count() - before, 1);
        let scope = module_scope(&path("crate::models")).unwrap();
        assert!(scope.locals.contains("A") && scope.locals.contains("f"));
        assert_eq!(scope.imports["Debug"], [path("std::fmt::Debug")]);
        assert_eq!(ast_parse_count() - before, 1, "one parse for both");
        // The next expansion confirms both against the same file.
        bump_epoch();
        assert!(module_struct(&path("models"), "A").is_some());
        assert!(module_scope(&path("crate::models")).is_some());
        assert_eq!(ast_parse_count() - before, 1);

        // Asked the other way round, the scope is the one the thread has.
        let scoped = module_scope(&path("crate::scoped")).unwrap();
        assert!(module_struct(&path("crate::scoped"), "B").is_some());
        let kept = module_scope(&path("crate::scoped")).unwrap();
        assert!(std::sync::Arc::ptr_eq(&scoped, &kept));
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
