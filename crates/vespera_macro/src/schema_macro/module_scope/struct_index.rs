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

use super::super::crate_layout::{CrateLayout, crate_layout};
use super::super::file_cache::{Tracked, TrackedMemo};
use super::{ident_name, module_items};

/// The definitions of a module's structs by name (raw prefix stripped).
type Index = Rc<HashMap<String, String>>;

type Memo = TrackedMemo<(Option<CrateLayout>, Vec<String>), Option<Index>>;

thread_local! {
    static INDEXES: RefCell<Memo> = RefCell::new(TrackedMemo::new());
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
    let key = (crate_layout(), module_path.to_vec());
    let cached = INDEXES.with(|memo| memo.borrow_mut().get(&key));
    let index = cached.unwrap_or_else(|| {
        #[cfg(test)]
        BUILDS.with(|builds| builds.set(builds.get() + 1));
        let entry =
            Tracked::compute(|| module_items(module_path).map(|items| Rc::new(index_of(&items))));
        let index = entry.peek().clone();
        INDEXES.with(|memo| memo.borrow_mut().insert(key, entry));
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
}
