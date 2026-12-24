//! A module's scope and its structs are read off one index, found by one walk
//! of the module tree: both depend on every file that walk read or looked for,
//! so an edit is seen by both. And an attribute named like a derive helper on a
//! `mod` is an attribute macro (cycle 2 round 12).

use rstest::rstest;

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

/// What `compute` read: the inputs an enclosing computation has of it.
fn inputs<T>(compute: impl FnOnce() -> T) -> Vec<String> {
    tracked(compute).1.describe()
}

/// The six places a module can live in, and the crate root. Its scope and its
/// structs have the inputs of the walk to it, each file it read or looked for
/// and found missing, whichever is asked first, built, served in the same
/// expansion or confirmed in the next one.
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
fn the_scope_and_the_structs_have_the_inputs_of_the_walk(
    #[case] files: &[(&str, &str)],
    #[case] module: &str,
    #[values(true, false)] scope_first: bool,
) {
    let (_dir, _guard) = crate_of(files);
    let module = segs(module);
    let scope = || inputs(|| assert!(module_scope(&module).is_some()));
    // Asked without `crate::`, as a lookup of `models::A` does: one module is
    // one entry.
    let structs = || inputs(|| assert!(module_struct(&module[1..], "A").is_some()));
    let walks = module_walks();
    let first = if scope_first { scope() } else { structs() };
    let walked = module_inputs(&module).expect("the place is kept");
    assert!(
        walked.iter().any(|input| input.ends_with(".rs true")),
        "{walked:?}"
    );
    let holds_all = |read: &[String]| walked.iter().all(|input| read.contains(input));
    assert!(holds_all(&first), "{first:?}");
    for _ in 0..2 {
        assert_eq!(scope(), first);
        assert_eq!(structs(), first);
        bump_epoch();
    }
    assert_eq!(module_walks() - walks, 1);

    let scope = module_scope(&module).unwrap();
    assert_eq!(scope.imports["Debug"], [segs("std::fmt::Debug")]);
    assert_eq!(scope.globs.len(), 1);
    assert!(scope.has_variant("E", "W") && scope.defines("wrapped", Namespace::Type));
    assert_eq!(scope.value_kind("Unit"), Some(ValueKind::UnitStruct));
    assert!(!scope.defines("Dropped", Namespace::Type));
    assert!(type_alias(&module, "Alias").is_some());
}

/// The names `crate::models` imports, as this thread's scope has them.
fn imports() -> Vec<String> {
    let scope = module_scope(&segs("crate::models")).unwrap();
    let mut names: Vec<String> = scope.imports.keys().cloned().collect();
    names.sort_unstable();
    names
}

/// Whether the struct `crate::models::A` has the field `field`.
fn has_field(field: &str) -> bool {
    let definition = module_struct(&segs("crate::models"), "A").unwrap();
    definition.contains(&format!("pub {field} : u8"))
}

/// An edit is seen through the scope and through the structs, whichever is
/// asked first after it, and not within the expansion that read the files.
/// Each case is one input of another kind.
#[rstest]
// `models.rs` was looked for and found missing.
#[case::a_file_that_appears("models/mod.rs", "models.rs", "AFTER")]
#[case::the_declaration("models.rs", "lib.rs", "pub mod models { AFTER }")]
#[case::a_path_attribute("models.rs", "lib.rs", "#[path = \"placed.rs\"] pub mod models;")]
#[case::the_file_itself("models.rs", "models.rs", "AFTER")]
fn an_edit_is_seen_by_the_scope_and_the_structs(
    #[case] module: &str,
    #[case] edited: &str,
    #[case] text: &str,
    #[values(true, false)] scope_first: bool,
) {
    const AFTER: &str = "use std::fmt::Display; pub struct A { pub b: u8 }";
    let before = "use std::fmt::Debug; pub struct A { pub a: u8 }";
    let files = [
        ("lib.rs", "pub mod models;"),
        (module, before),
        ("placed.rs", AFTER),
    ];
    let (dir, _guard) = crate_of(&files);
    assert!(has_field("a"));
    assert_eq!(imports(), ["Debug"]);
    write(dir.path(), edited, &text.replace("AFTER", AFTER));
    assert!(has_field("a"));
    assert_eq!(imports(), ["Debug"]);
    bump_epoch();
    if scope_first {
        assert_eq!(imports(), ["Display"]);
    }
    assert!(has_field("b"));
    assert_eq!(imports(), ["Display"]);
}

/// A module whose file does not parse has no scope and no structs, and the
/// absence has the files it was read from: the next expansion finds both once
/// the file parses.
#[test]
fn a_module_that_does_not_parse_is_found_once_it_does() {
    let files = [
        ("lib.rs", "pub mod models;"),
        ("models.rs", "pub struct A {"),
    ];
    let (dir, _guard) = crate_of(&files);
    let module = segs("crate::models");
    assert_eq!(module_struct(&module, "A"), None);
    assert!(module_scope(&module).is_none() && module_items(&module).is_none());
    assert!(module_inputs(&module).is_some_and(|inputs| !inputs.is_empty()));

    write(dir.path(), "models.rs", "pub struct A { pub a: u8 }");
    bump_epoch();
    assert!(module_struct(&module, "A").is_some() && module_items(&module).is_some());
    assert!(module_scope(&module).is_some_and(|scope| scope.defines("A", Namespace::Type)));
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
/// index of the files around it: no file is parsed for the answer.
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
}
