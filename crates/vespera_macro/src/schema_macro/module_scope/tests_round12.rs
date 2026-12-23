//! Cycle 2 round 12: the scope the walk of a struct index gives as a
//! by-product (`scope_from` / `keep_scope`) is the scope [`module_scope`]
//! builds: the same names, and the same inputs, so an edit drops both. And an
//! attribute named like a derive helper on a `mod` is an attribute macro.

use rstest::rstest;

use super::struct_index::index_inputs;
use super::tests_round92::segs;
use super::*;
use crate::schema_macro::file_cache::{bump_epoch, tracked};

/// What every module of these tests holds: imports (plain, renamed, glob,
/// re-exported), items of both namespaces, an alias, child modules (a file,
/// a missing file, an inline one under a possible attribute macro) and a
/// struct the build drops.
const CONTENT: &str = "use std::fmt::Debug; use super::*; pub use self::child::Deep as Shallow; \
    pub struct A { pub a: u8 } pub(crate) fn f() {} pub enum E { V, W } \
    pub type Alias = std::vec::Vec<u8>; const C: u8 = 1; pub struct Unit; \
    pub mod child; pub mod gone; #[rewrite] pub mod wrapped {} #[cfg(any())] pub struct Dropped;";

/// A crate of the files `files` (path below `src`, text with `CONTENT`
/// standing for [`CONTENT`]), every file outside the racy window.
fn crate_of(files: &[(&str, &str)]) -> (tempfile::TempDir, impl Drop + use<>) {
    let dir = tempfile::TempDir::new().unwrap();
    for (name, text) in files {
        write(dir.path(), name, text);
    }
    let guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    bump_epoch();
    (dir, guard)
}

fn write(dir: &Path, name: &str, text: &str) {
    let file = dir.join("src").join(name);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, text.replace("CONTENT", CONTENT)).unwrap();
    crate::trust::test_support::backdate(&file);
}

fn key_of(module: &[String]) -> ScopeKey {
    (super::super::crate_layout::crate_layout(), module.to_vec())
}

/// The scope this thread keeps for `module` as stored (not validated), and
/// the inputs it was computed from.
fn kept(module: &[String]) -> Option<(Arc<ModuleScope>, Vec<String>)> {
    let key = key_of(module);
    SCOPES.with(|scopes| {
        let mut scopes = scopes.borrow_mut();
        let inputs = scopes.inputs_of(&key)?;
        Some((scopes.get(&key)??, inputs))
    })
}

fn forget_scopes() {
    SCOPES.with(|scopes| *scopes.borrow_mut() = file_cache::TrackedMemo::new());
}

/// The six places a module can live in, and the crate root. The scope the
/// index walk leaves behind equals the one built for the scope alone, field
/// for field, and both were computed from the same files (read, or looked
/// for and found missing): the two entries are dropped by the same edits.
#[rstest]
#[case::file(&[("lib.rs", "pub mod models;"), ("models.rs", "CONTENT")], "crate::models")]
#[case::directory(&[("lib.rs", "pub mod models;"), ("models/mod.rs", "CONTENT")], "crate::models")]
#[case::path_attribute(
    &[("lib.rs", "#[path = \"placed.rs\"] pub mod models;"), ("placed.rs", "CONTENT")],
    "crate::models"
)]
#[case::inline(&[("lib.rs", "pub mod models { CONTENT }")], "crate::models")]
#[case::nested_inline(
    &[("lib.rs", "pub mod outer;"), ("outer.rs", "pub mod mid { pub mod models { CONTENT } }")],
    "crate::outer::mid::models"
)]
#[case::with_child_files(
    &[
        ("lib.rs", "pub mod models;"),
        ("models.rs", "CONTENT"),
        ("models/child.rs", "pub struct Deep;"),
    ],
    "crate::models"
)]
#[case::the_root(&[("lib.rs", "CONTENT")], "crate")]
fn the_scope_of_an_index_walk_is_the_scope(#[case] files: &[(&str, &str)], #[case] module: &str) {
    let (_dir, _guard) = crate_of(files);
    let module = segs(module);
    assert!(kept(&module).is_none());
    // Asked without `crate::`, as a lookup of `models::A` does: the scope is
    // kept under the absolute path.
    assert!(module_struct(&module[1..], "A").is_some());
    let (by_product, walked) = kept(&module).expect("the walk keeps the scope");
    assert_eq!(index_inputs(&module[1..]), Some(walked.clone()));
    assert!(
        walked.iter().any(|input| input.ends_with(".rs true")),
        "{walked:?}"
    );

    forget_scopes();
    let direct = module_scope(&module).unwrap();
    assert!(!Arc::ptr_eq(&by_product, &direct), "built again");
    assert_eq!(*by_product, *direct);
    let (_, read) = kept(&module).unwrap();
    assert_eq!(walked, read, "the same inputs");
    // Not vacuous: the scope holds what the module declares.
    assert_eq!(direct.imports["Debug"], [segs("std::fmt::Debug")]);
    assert_eq!(direct.globs.len(), 1);
    assert!(direct.has_variant("E", "W") && direct.locals.contains("wrapped"));
    assert_eq!(direct.value_kind("Unit"), Some(ValueKind::UnitStruct));
    assert!(!direct.locals.contains("Dropped") && direct.type_aliases.contains_key("Alias"));
}

/// The names `crate::models` imports, as this thread's scope has them.
fn imports() -> Vec<String> {
    let scope = module_scope(&segs("crate::models")).unwrap();
    let mut names: Vec<String> = scope.imports.keys().cloned().collect();
    names.sort_unstable();
    names
}

/// An edit that changes only what the scope holds (an import: the struct is
/// the same) is seen through the scope the index walk kept, with no lookup
/// of a struct in between: the scope has the walk's inputs, not an empty
/// list. Each case is one input of another kind.
#[rstest]
// `models.rs` was looked for and found missing.
#[case::a_file_that_appears(
    "models/mod.rs",
    "models.rs",
    "use std::fmt::Display; pub struct A { pub a: u8 }"
)]
#[case::the_declaration(
    "models.rs",
    "lib.rs",
    "pub mod models { use std::fmt::Display; pub struct A { pub a: u8 } }"
)]
#[case::a_path_attribute("models.rs", "lib.rs", "#[path = \"models/mod.rs\"] pub mod models;")]
fn an_edit_drops_the_scope_of_an_index_walk(
    #[case] module: &str,
    #[case] edited: &str,
    #[case] text: &str,
) {
    let original = "use std::fmt::Debug; pub struct A { pub a: u8 }";
    let (dir, _guard) = crate_of(&[("lib.rs", "pub mod models;"), (module, original)]);
    if edited == "lib.rs" {
        let placed = "use std::fmt::Display; pub struct A { pub a: u8 }";
        write(dir.path(), "models/mod.rs", placed);
    }
    assert!(module_struct(&segs("crate::models"), "A").is_some());
    assert_eq!(imports(), ["Debug"]);
    write(dir.path(), edited, text);
    // Within the expansion nothing is read again.
    assert_eq!(imports(), ["Debug"]);
    bump_epoch();
    assert_eq!(imports(), ["Display"]);
}

/// The same file edited in place (the case above creates files).
#[test]
fn an_edit_of_the_module_file_drops_both_entries() {
    let files = [
        ("lib.rs", "pub mod models;"),
        (
            "models.rs",
            "use std::fmt::Debug; pub struct A { pub a: u8 }",
        ),
    ];
    let (dir, _guard) = crate_of(&files);
    let module = segs("crate::models");
    assert!(module_struct(&module, "A").unwrap().contains("pub a : u8"));
    assert_eq!(imports(), ["Debug"]);
    write(
        dir.path(),
        "models.rs",
        "use std::fmt::Display; pub struct A { pub b: u8 }",
    );
    bump_epoch();
    // The scope first: nothing else has confirmed the file in this epoch.
    assert_eq!(imports(), ["Display"]);
    assert!(module_struct(&module, "A").unwrap().contains("pub b : u8"));
}

/// The other order: a scope asked for first is the thread's, the index walk
/// leaves it alone while it is valid, and an edit drops the index and the
/// scope alike.
#[test]
fn a_scope_asked_first_and_the_index_see_the_same_edit() {
    let files = [
        ("lib.rs", "pub mod models;"),
        (
            "models.rs",
            "use std::fmt::Debug; pub struct A { pub a: u8 }",
        ),
    ];
    let (dir, _guard) = crate_of(&files);
    let module = segs("crate::models");
    let first = module_scope(&module).unwrap();
    assert!(module_struct(&module, "A").unwrap().contains("pub a : u8"));
    assert!(Arc::ptr_eq(&first, &kept(&module).unwrap().0), "kept");
    assert_eq!(index_inputs(&module), Some(kept(&module).unwrap().1));

    write(
        dir.path(),
        "models.rs",
        "use std::fmt::Display; pub struct A { pub b: u8 }",
    );
    bump_epoch();
    assert!(module_struct(&module, "A").unwrap().contains("pub b : u8"));
    assert_eq!(imports(), ["Display"]);
}

/// "When the thread keeps none" asks the memo, which confirms an entry of an
/// earlier expansion against its files: a scope that is there but stale is
/// built again by the walk, not kept. Read off the stored entry (no
/// `module_scope` call in between, which would notice by itself).
#[test]
fn a_stale_scope_is_built_again_by_the_index_walk() {
    let files = [
        ("lib.rs", "pub mod models;"),
        (
            "models.rs",
            "use std::fmt::Debug; pub struct A { pub a: u8 }",
        ),
    ];
    let (dir, _guard) = crate_of(&files);
    let module = segs("crate::models");
    let stale = module_scope(&module).unwrap();
    write(
        dir.path(),
        "models.rs",
        "use std::fmt::Display; pub struct A { pub a: u8 }",
    );
    bump_epoch();
    assert!(module_struct(&module, "A").is_some());
    let stored = SCOPES.with(|scopes| {
        let scopes = scopes.borrow();
        let stored: Vec<_> = scopes.values().flatten().cloned().collect();
        stored
    });
    assert_eq!(stored.len(), 1, "one scope is kept");
    let stored = &stored[0];
    assert!(!Arc::ptr_eq(stored, &stale));
    assert!(stored.imports.contains_key("Display") && !stored.imports.contains_key("Debug"));
}

/// Inside another tracked computation the walk's inputs reach the frame
/// around it once (a list without duplicates, the walk's own), whichever of
/// the two entries is read and whether it is built, served in the same
/// expansion or confirmed in the next one: what is built on the by-product
/// scope depends on the module's files like what is built on the index.
#[test]
fn both_entries_hand_the_walks_inputs_to_the_computation_around_them() {
    let files = [
        ("lib.rs", "pub mod models;"),
        (
            "models/mod.rs",
            "use std::fmt::Debug; pub struct A { pub a: u8 }",
        ),
    ];
    let (_dir, _guard) = crate_of(&files);
    let module = segs("crate::models");
    let ((), building) = tracked(|| assert!(module_struct(&module, "A").is_some()));
    let (_, walked) = kept(&module).unwrap();
    // `models.rs` (looked for), `models/mod.rs`, and the root that declares it.
    assert!(walked.len() >= 3, "{walked:?}");
    assert_eq!(building.describe(), walked);

    let ((), scope_only) = tracked(|| assert!(module_scope(&module).is_some()));
    assert_eq!(scope_only.describe(), walked);
    let ((), index_only) = tracked(|| assert!(module_struct(&module, "A").is_some()));
    assert_eq!(index_only.describe(), walked);
    let ((), both) = tracked(|| {
        for _ in 0..3 {
            assert!(module_struct(&module, "A").is_some());
            assert!(module_scope(&module).is_some());
        }
    });
    assert_eq!(both.describe(), walked);

    bump_epoch();
    let ((), confirmed) = tracked(|| assert!(module_scope(&module).is_some()));
    assert_eq!(confirmed.describe(), walked);
}

/// A walk that finds no module (here: its file does not parse) keeps no
/// scope, and the index it keeps is the absence, with the files it read: the
/// next expansion finds both once the file parses.
#[test]
fn a_walk_that_fails_keeps_no_scope() {
    let files = [
        ("lib.rs", "pub mod models;"),
        ("models.rs", "pub struct A {"),
    ];
    let (dir, _guard) = crate_of(&files);
    let module = segs("crate::models");
    assert_eq!(module_struct(&module, "A"), None);
    assert!(
        kept(&module).is_none(),
        "no scope of a module that was not read"
    );
    assert!(index_inputs(&module).is_some_and(|inputs| !inputs.is_empty()));
    assert!(module_scope(&module).is_none());

    write(dir.path(), "models.rs", "pub struct A { pub a: u8 }");
    bump_epoch();
    assert!(module_struct(&module, "A").is_some());
    assert!(module_scope(&module).is_some_and(|scope| scope.locals.contains("A")));
}

/// A walk that panics leaves neither entry: both are stored after the walk
/// returned, and its frame is popped by the unwind (the next computation
/// records into its own).
#[test]
fn a_walk_that_panics_keeps_nothing() {
    let (_dir, _guard) = crate_of(&[("lib.rs", "pub mod models { pub struct A; }")]);
    let module = segs("crate::models");
    let walk = std::panic::catch_unwind(|| {
        tracked(|| {
            let items = module_items(&segs("crate::models")).unwrap();
            let _scope = scope_from(&segs("crate::models"), &items).unwrap();
            panic!("the walk dies before anything is kept");
        })
    });
    assert!(walk.is_err());
    assert!(kept(&module).is_none() && index_inputs(&module).is_none());
    let ((), after) = tracked(|| assert!(module_struct(&module, "A").is_some()));
    assert_eq!(Some(after.describe()), index_inputs(&module));
    assert_eq!(kept(&module).unwrap().1, after.describe());
}

/// `serde`, `garde`, `schema` and `sea_orm` are helper attributes of a
/// derive, and a `mod` has no derive: such a name on a module is an
/// attribute macro someone imported under it (`use tools::rewrite as schema;`
/// compiles and runs the macro, cycle 2 round 12), or it does not compile.
/// Round 11 read it as the helper it is on a struct.
#[rstest]
#[case::schema("#[schema] pub mod outer { pub mod models {} }", true)]
#[case::serde("#[serde(x)] pub mod outer { pub mod models {} }", true)]
#[case::garde("pub mod outer { #[garde] pub mod models {} }", true)]
#[case::sea_orm("pub mod outer { #![sea_orm] pub mod models {} }", true)]
#[case::conditional(
    "#[cfg_attr(all(), allow(dead_code), schema)] pub mod outer { pub mod models {} }",
    true
)]
#[case::built_in(
    "#[cfg_attr(all(), allow(dead_code), doc = \"d\")] pub mod outer { pub mod models {} }",
    false
)]
fn a_helper_attribute_on_a_module_is_a_macro(#[case] root: &str, #[case] expected: bool) {
    let (_dir, _guard) = crate_of(&[("lib.rs", root)]);
    assert_eq!(
        under_attribute_macro(&segs("crate::outer::models")),
        expected
    );
    // On a struct the same names are its derives' helpers.
    for helper in ["serde", "garde", "schema"] {
        let helper = syn::Ident::new(helper, proc_macro2::Span::call_site());
        let attr: syn::Attribute = syn::parse_quote!(#[#helper(x)]);
        assert!(inert(&attr.meta) && !attribute_macros::inert_on_module(&attr.meta));
    }
}

/// Whether a module stands under an attribute macro is read off the `mod`
/// index of the files around it: no file is parsed and no scope is built
/// for the answer (round 11 built the scope of every module on the way, the
/// crate root's among them, which nothing else asks for: a full parse of the
/// root file).
#[test]
fn the_modules_around_a_source_are_not_parsed_for_their_attributes() {
    let outer = "#[rewrite] pub mod mid { pub mod models {} } pub mod plain { pub mod models {} } \
                 #[cfg(any())] #[rewrite] pub mod twin {} pub mod twin { pub mod models {} }";
    let (_dir, _guard) = crate_of(&[("lib.rs", "pub mod outer;"), ("outer.rs", outer)]);
    let before = file_cache::ast_parse_count();
    assert!(under_attribute_macro(&segs("crate::outer::mid::models")));
    assert!(!under_attribute_macro(&segs("crate::outer::plain::models")));
    assert!(!under_attribute_macro(&segs("crate::outer::twin::models")));
    assert!(
        !under_attribute_macro(&segs("outer::mid::models")),
        "not located"
    );
    assert!(!under_attribute_macro(&segs("crate::outer::super::mid")));
    // A module its own file does not declare is looked for from the root.
    assert!(!under_attribute_macro(&segs(
        "crate::outer::nowhere::models"
    )));
    assert_eq!(file_cache::ast_parse_count(), before);
    assert!(kept(&segs("crate")).is_none() && kept(&segs("crate::outer")).is_none());
}
