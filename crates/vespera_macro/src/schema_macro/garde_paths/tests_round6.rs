//! Round 6 of the cycle-2 audit: what the round-5 walker read wrong, each on
//! a source module of its own (`crate::models`).

use rstest::rstest;

use super::*;

/// A crate whose `crate::models` is `models`. Its neighbours: `kinds` (a
/// re-export of another crate's enum, an enum, a module that names what the
/// crate root and `models` name too), `hops` (an enum and a constant
/// re-exported through five modules) and `cyc` (re-exports that only name
/// each other) and `prelude` (glob imports of another crate's names, one of
/// them private, and of itself).
fn crate_with(models: &str) -> (tempfile::TempDir, crate::env_access::test_env::EnvGuard) {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    let files = [
        (
            "lib.rs",
            "pub mod models; pub mod kinds; pub mod hops; pub mod cyc; pub mod prelude; pub const TOP: usize = 9;",
        ),
        (
            "kinds.rs",
            "pub use std::cmp::Ordering; pub enum Shape { Round, Square } pub const MAX: usize = 7; \
             pub mod inner { pub const MAX: usize = 9; pub struct Buf<const N: usize>; }",
        ),
        (
            "hops.rs",
            "pub mod h1 { pub use super::h2::{Hk, hop}; } pub mod h2 { pub use super::h3::{Hk, hop}; } \
             pub mod h3 { pub use super::h4::{Hk, hop}; } pub mod h4 { pub use super::h5::{Hk, hop}; } \
             pub mod h5 { pub use super::h6::{Hk, hop}; } pub mod h6 { pub enum Hk { Ha, Hb } pub const hop: usize = 5; }",
        ),
        (
            "cyc.rs",
            "pub mod a { pub use super::b::Loop; pub use super::b::spin; pub use super::b::*; } \
             pub mod b { pub use super::a::Loop; pub use super::a::spin; pub use super::a::*; }",
        ),
        (
            "prelude.rs",
            "pub use std::cmp::Ordering::*; #[cfg(unix)] pub use std::os::unix::prelude::*; use std::fmt::*; \n             pub use crate::kinds::Ordering::*; pub use crate::kinds::Shape::*; pub use crate::prelude::*;",
        ),
        ("models.rs", models),
    ];
    for (name, text) in files {
        std::fs::write(src.join(name), text).unwrap();
    }
    let guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    super::super::file_cache::bump_epoch();
    (dir, guard)
}

/// `attr` re-rooted at `crate::models`.
fn rerooted(attr: &str) -> String {
    let attr = syn::parse_str::<syn::DeriveInput>(&format!("{attr} struct S;"))
        .unwrap()
        .attrs
        .remove(0);
    let module = ["crate", "models"].map(String::from);
    let rerooted = reroot_garde_attr(&attr, &module);
    quote!(#rerooted).to_string()
}

/// A type names no value: the variant a glob import brings in beside a
/// braced struct of its name is still what an identifier pattern and a
/// tuple-struct pattern name. Round 5 stopped at the struct: `User => ..` was
/// a catch-all binding in the DTO's module (the DTO accepted what the source
/// rejects), and `Circle(c)` the braced struct (E0532).
#[rstest]
#[case::variants_beside_structs_of_their_name(
    "#[garde(custom(|v: &usize| match kind() { User => 1, Admin => 2, Circle(c) => c.r }))]",
    "# [garde (custom (| v : & usize | match crate :: models :: kind () { crate :: models :: Kind :: User => 1 , crate :: models :: Kind :: Admin => 2 , crate :: models :: Kind :: Circle (c) => c . r }))]"
)]
#[case::in_matches(
    "#[garde(custom(|v: &usize| matches!(kind(), User | Circle(Circle { r: 1 }))))]",
    "# [garde (custom (| v : & usize | matches ! (crate :: models :: kind () , crate :: models :: Kind :: User | crate :: models :: Kind :: Circle (crate :: models :: Circle { r : 1 }))))]"
)]
fn a_type_does_not_hide_the_variant_of_its_name(#[case] attr: &str, #[case] expected: &str) {
    let (_dir, _guard) = crate_with(
        "pub struct User { pub a: usize } pub struct Circle { pub r: usize } pub enum Kind { User, Admin, Circle(Circle) } use self::Kind::*; pub fn kind() -> Kind { Admin }",
    );
    assert_eq!(rerooted(attr), expected);
}

/// A glob import in a block shadows the names of the source module, and
/// nobody can list what it brings in: a name under it stays as written, and
/// what the source module names by it is imported around the rule, where the
/// block's glob shadows the import as it shadows the module's name. Round 5
/// re-rooted the name to the module's item: the DTO read `crate::models::MAX`
/// where the source reads the glob's `MAX`.
#[rstest]
#[case::a_value(
    "#[garde(custom(|v: &usize| { use self::inner::*; *v < MAX }))]",
    "# [garde (custom ({ # [allow (unused_imports)] use crate :: models :: MAX as MAX ; | v : & usize | { use crate :: kinds :: inner :: * ; * v < MAX } }))]"
)]
#[case::patterns_calls_and_path_heads(
    "#[garde(custom(|v: &usize| { use std::usize::*; match *v { MAX => limit(), Low => inner::MAX, other => other } }))]",
    "# [garde (custom ({ # [allow (unused_imports)] use crate :: models :: MAX as MAX ; # [allow (unused_imports)] use crate :: models :: limit as limit ; # [allow (unused_imports)] use crate :: models :: Kind :: Low as Low ; # [allow (unused_imports)] use crate :: kinds :: inner as inner ; | v : & usize | { use std :: usize :: * ; match * v { MAX => limit () , Low => inner :: MAX , other => other } } }))]"
)]
#[case::types_captures_and_generic_arguments(
    r#"#[garde(custom(|v: &usize| { use inner::*; let w: Wire = Wire(*v); format!("{MAX}{v}{}", Buf::<MAX>::n() + Buf::<Wire>::n() + self::limit() + crate::TOP + ::std::usize::MAX + Self::N) }))]"#,
    r#"# [garde (custom ({ # [allow (unused_imports)] use crate :: models :: Wire as Wire ; # [allow (unused_imports)] use crate :: kinds :: inner :: Buf as Buf ; # [allow (unused_imports)] use crate :: models :: MAX as MAX ; | v : & usize | { use crate :: kinds :: inner :: * ; let w : Wire = Wire (* v) ; format ! ("{MAX}{v}{}" , Buf :: < MAX > :: n () + Buf :: < Wire > :: n () + crate :: models :: limit () + crate :: TOP + :: std :: usize :: MAX + Self :: N) } }))]"#
)]
#[case::the_glob_ends_with_its_block(
    "#[garde(custom(|v: &usize| { { use inner::*; MAX }; MAX }))]",
    "# [garde (custom ({ # [allow (unused_imports)] use crate :: models :: MAX as MAX ; | v : & usize | { { use crate :: kinds :: inner :: * ; MAX } ; crate :: models :: MAX } }))]"
)]
#[case::a_glob_in_a_group(
    "#[garde(custom(|v: &usize| { use {inner::{self as i, *}, Kind::*}; unknown(MAX) }))]",
    "# [garde (custom ({ # [allow (unused_imports)] use crate :: models :: MAX as MAX ; | v : & usize | { use { crate :: kinds :: inner :: { self as i , * } , crate :: models :: Kind :: * } ; unknown (MAX) } }))]"
)]
fn a_block_glob_shadows_the_module(#[case] attr: &str, #[case] expected: &str) {
    let (_dir, _guard) = crate_with(
        "pub const MAX: usize = 5; pub fn limit() -> usize { 5 } pub enum Kind { Low, High } use self::Kind::*; pub struct Wire(pub usize); use crate::kinds::inner; use crate::kinds::inner::Buf;",
    );
    assert_eq!(rerooted(attr), expected);
}

/// Under a block's glob, a name only the module's external glob import can
/// supply (a guess anywhere else), and a binding, read that glob import too:
/// it is imported around the rule.
#[rstest]
#[case::a_supplied_name(
    "#[garde(custom(|_: &usize| { use std::usize::*; max(MAX, helper::run()) }))]",
    "# [garde (custom ({ # [allow (unused_imports)] use crate :: models :: MAX as MAX ; # [allow (unused_imports)] use std :: cmp :: * ; | _ : & usize | { use std :: usize :: * ; max (MAX , helper :: run ()) } }))]"
)]
#[case::a_binding(
    "#[garde(custom(|_: &usize| { use std::usize::*; match 1 { other => other } }))]",
    "# [garde (custom ({ # [allow (unused_imports)] use std :: cmp :: * ; | _ : & usize | { use std :: usize :: * ; match 1 { other => other } } }))]"
)]
fn a_block_glob_shadows_the_module_globs(#[case] attr: &str, #[case] expected: &str) {
    let (_dir, _guard) = crate_with("use std::cmp::*; pub const MAX: usize = 5;");
    assert_eq!(rerooted(attr), expected);
}

/// The glob imports written around a rule: each under the `#[cfg(..)]` it is
/// written under in the source module (round 5 dropped it: E0432 where the
/// compiler drops the import), once however often it is written, an enum of
/// another crate the crate re-exports by that crate's path (its variants were
/// catch-all bindings), and the head of a glob the module names through
/// another glob read as the crate's (never written out). A rule that reads no
/// name through them is not wrapped.
#[rstest]
#[case::written_once_under_their_cfgs(
    "#[garde(custom(|v: &usize| match v.cmp(&MAX) { Less => 1, Round => 2, _ => TOP }))]",
    r#"# [garde (custom ({ # [allow (unused_imports)] use std :: cmp :: Ordering :: * ; # [cfg (unix)] # [allow (unused_imports)] use std :: os :: unix :: prelude :: * ; # [cfg (any (not (feature = "x") , windows))] # [allow (unused_imports)] use :: std :: fmt :: * ; | v : & usize | match v . cmp (& crate :: models :: MAX) { Less => 1 , crate :: kinds :: Shape :: Round => 2 , _ => crate :: TOP } }))]"#
)]
#[case::no_name_read_through_them(
    "#[garde(custom(check), length(max = MAX))]",
    "# [garde (custom (check) , length (max = crate :: models :: MAX))]"
)]
fn glob_imports_are_written_as_the_source_module_reads_them(
    #[case] attr: &str,
    #[case] expected: &str,
) {
    let (_dir, _guard) = crate_with(
        r#"use std::cmp::Ordering::*; #[cfg(unix)] use std::os::unix::prelude::*; #[cfg_attr(feature = "x", cfg(windows))] use ::std::fmt::*; use super::*; use kinds::Shape::*; use kinds::Ordering::*; use crate::nope::Gone::*; use *; pub const MAX: usize = 5;"#,
    );
    assert_eq!(rerooted(attr), expected);
}

/// A glob-imported module brings in what it glob-imports in turn and lets the
/// importer read: a crate prelude that globs another crate's names. Those
/// globs are written around the rule too, under the conditions of both
/// imports (the names were catch-all bindings); a private one is not read.
#[test]
fn the_glob_imports_of_a_glob_imported_module_are_read_too() {
    let (_dir, _guard) =
        crate_with(r#"#[cfg(feature = "p")] use crate::prelude::*; pub const MAX: usize = 5;"#);
    assert_eq!(
        rerooted(
            "#[garde(custom(|v: &usize| match v.cmp(&MAX) { Less => 1, Round => 2, _ => 0 }))]"
        ),
        r#"# [garde (custom ({ # [cfg (feature = "p")] # [allow (unused_imports)] use std :: cmp :: Ordering :: * ; # [cfg (feature = "p")] # [cfg (unix)] # [allow (unused_imports)] use std :: os :: unix :: prelude :: * ; | v : & usize | match v . cmp (& crate :: models :: MAX) { Less => 1 , crate :: kinds :: Shape :: Round => 2 , _ => 0 } }))]"#
    );
}

/// A re-export is followed to its item however long the chain (round 5
/// stopped after four: the variants of an enum re-exported five times were
/// catch-all bindings, a lowercase constant too), and a chain that only names
/// itself ends: its name is imported around the rule like any item whose kind
/// cannot be read.
#[test]
fn re_exports_are_followed_to_their_end() {
    let (_dir, _guard) = crate_with(
        "use crate::kinds::Ordering::*; use crate::hops::h1::{Hk, hop}; use crate::hops::h1::Hk::*; use crate::cyc::a::Loop::*; use crate::cyc::a::{spin, Loop};",
    );
    assert_eq!(
        rerooted(
            "#[garde(custom(|v: &usize| match v.cmp(&1) { Less => 1, Ha => 2, Hb => 3, hop => 4, spin => 5, Loop => 6, Turn => 7 }))]"
        ),
        "# [garde (custom ({ # [allow (unused_imports)] use crate :: cyc :: a :: spin as spin ; # [allow (unused_imports)] use crate :: cyc :: a :: Loop as Loop ; # [allow (unused_imports)] use std :: cmp :: Ordering :: * ; | v : & usize | match v . cmp (& 1) { Less => 1 , crate :: hops :: h1 :: Hk :: Ha => 2 , crate :: hops :: h1 :: Hk :: Hb => 3 , crate :: hops :: h1 :: hop => 4 , spin => 5 , Loop => 6 , Turn => 7 } }))]"
    );
}

/// Whitespace may follow a captured name in a format string.
#[test]
fn a_capture_followed_by_whitespace_is_a_capture() {
    let (_dir, _guard) = crate_with("pub const MAX: usize = 5;");
    assert_eq!(
        rerooted(r#"#[garde(custom(|v: &usize| format!("{MAX }{:>MAX$ }", 1)))]"#),
        r#"# [garde (custom (| v : & usize | format ! ("{MAX }{:>MAX$ }" , 1 , MAX = crate :: models :: MAX)))]"#
    );
}

/// A walk depends on every file it read, not only on the source module's: an
/// edit of a module the rule's names were followed through (a re-export, a
/// glob import) walks the rule again.
#[rstest]
#[case::a_re_export(
    "use crate::hops::h1::hop;",
    "hops.rs",
    "pub mod h1 { pub fn hop() {} }",
    "custom (| v : & usize | matches ! (* v , crate :: hops :: h1 :: hop))",
    "custom (| v : & usize | matches ! (* v , hop))"
)]
#[case::a_glob_import(
    "use crate::kinds::Shape::*;",
    "kinds.rs",
    "pub enum Shape { Square }",
    "custom (| v : & usize | matches ! (* v , crate :: kinds :: Shape :: Round))",
    "custom (| v : & usize | matches ! (* v , Round))"
)]
fn a_walk_is_repeated_when_a_file_it_followed_a_name_through_changes(
    #[case] models: &str,
    #[case] edited: &str,
    #[case] edit: &str,
    #[case] before: &str,
    #[case] after: &str,
) {
    let (dir, _guard) = crate_with(models);
    let name = if edited == "hops.rs" { "hop" } else { "Round" };
    let tokens: TokenStream = format!("custom(|v: &usize| matches!(*v, {name}))")
        .parse()
        .unwrap();
    let module = ["crate", "models"].map(String::from);
    let first = walked(&tokens, &module);
    assert_eq!(first.rules.as_deref(), Some(before));
    assert!(Rc::ptr_eq(&first, &walked(&tokens, &module)));
    std::fs::write(dir.path().join("src").join(edited), edit).unwrap();
    super::super::file_cache::bump_epoch();
    assert_eq!(walked(&tokens, &module).rules.as_deref(), Some(after));
}

/// What is imported around a rule must be readable where the rule is emitted
/// like a re-rooted path: an import of a private item is refused by name.
#[test]
fn an_import_around_the_rule_is_checked_for_readability() {
    let (_dir, _guard) =
        crate_with("const MAX: usize = 5; pub mod inner { pub const MAX: usize = 9; }");
    let attrs = syn::parse_str::<syn::DeriveInput>(
        "#[garde(custom(|v: &usize| { use inner::*; *v < MAX }))] struct S;",
    )
    .unwrap()
    .attrs;
    let module = ["crate", "models"].map(String::from);
    let call_site = ["crate", "kinds"].map(String::from);
    // Asked once per DTO of a module: the answer is kept per call site.
    for _ in 0..2 {
        let error = unreadable_garde_path(&attrs, &module, Some(&call_site), true);
        assert_eq!(
            error.map(|error| error.to_string()).as_deref(),
            Some(
                "garde path `MAX` names an item private to its module: make it `pub(crate)`, or declare the DTO in that module"
            )
        );
        assert!(unreadable_garde_path(&attrs, &module, Some(&module), true).is_none());
    }
}

/// The answer kept per call site depends on the modules that decide it: an
/// edit of one of them (here the module that makes the item private to the
/// call site) asks again.
#[test]
fn readability_is_asked_again_when_a_module_that_decides_it_changes() {
    let (dir, _guard) = crate_with("pub use crate::kinds::inner::MAX as CAP;");
    let attrs = syn::parse_str::<syn::DeriveInput>("#[garde(length(max = CAP))] struct S;")
        .unwrap()
        .attrs;
    let module = ["crate", "models"].map(String::from);
    let call_site = ["crate", "hops"].map(String::from);
    let unreadable = || unreadable_garde_path(&attrs, &module, Some(&call_site), true).is_some();
    assert!(!unreadable());
    let kinds = dir.path().join("src").join("kinds.rs");
    std::fs::write(kinds, "mod inner { pub const MAX: usize = 9; }").unwrap();
    super::super::file_cache::bump_epoch();
    assert!(unreadable());
}
