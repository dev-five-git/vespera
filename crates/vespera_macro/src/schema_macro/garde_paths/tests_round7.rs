//! Round 7 of the cycle-2 audit: what the round-6 walker read wrong, each on
//! a crate of its own whose `crate::models` is the source module.

use rstest::rstest;

use super::*;

/// A crate of `files` (`lib.rs` declares the modules).
fn crate_of(files: &[(&str, &str)]) -> (tempfile::TempDir, crate::env_access::test_env::EnvGuard) {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("ring")).unwrap();
    for (name, text) in files {
        std::fs::write(src.join(name), text).unwrap();
    }
    let guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    super::super::file_cache::bump_epoch();
    (dir, guard)
}

/// A crate whose `crate::models` is `models`, beside `kinds` (a module of its
/// name, an enum, a constant).
fn crate_with(models: &str) -> (tempfile::TempDir, crate::env_access::test_env::EnvGuard) {
    crate_of(&[
        (
            "lib.rs",
            "pub mod models; pub mod kinds; pub const MAX: usize = 50;",
        ),
        (
            "kinds.rs",
            "pub mod limit { pub const TOP: usize = 5; } pub mod inner { pub const OTHER: usize = 9; } pub enum Shape { Round }",
        ),
        ("models.rs", models),
    ])
}

/// `attr` re-rooted at `crate::models`.
fn rerooted(attr: &str) -> String {
    let attr = syn::parse_str::<syn::DeriveInput>(&format!("{attr} struct S;"))
        .unwrap()
        .attrs
        .remove(0);
    let module = ["crate", "models"].map(String::from);
    let rerooted = reroot_garde_attr(&attr, (&module, &[]));
    quote!(#rerooted).to_string()
}

/// A name the crate does not name is not guessed to be the one external
/// glob's: round 6 wrote `std::cmp::Ordering::ctx` for the context garde
/// binds (E0599), `..::LIMIT` for a constant a macro generates and
/// `..::ExactSizeIterator` for a prelude trait this crate does not list. It
/// stays as written and the glob is imported around the rule, in a closure or
/// not, in an expression, a type, a format capture and a block's `use`.
#[rstest]
#[case::the_context_garde_binds(
    "#[garde(custom(|v: &usize, _: &Ctx| *v < ctx.max))]",
    "# [garde (custom ({ use std :: cmp :: Ordering :: * ; | v : & usize , _ : & crate :: models :: Ctx | * v < ctx . max }))]"
)]
#[case::an_item_a_macro_generates_and_a_prelude_trait(
    "#[garde(custom(|v: &usize| *v < LIMIT + ExactSizeIterator::len(&(0..*v))))]",
    "# [garde (custom ({ use std :: cmp :: Ordering :: * ; | v : & usize | * v < LIMIT + ExactSizeIterator :: len (& (0 .. * v)) }))]"
)]
#[case::not_a_closure(
    "#[garde(custom(check), length(max = helper::MAX), pattern(RE))]",
    "# [garde (custom ({ use std :: cmp :: Ordering :: * ; check }) , length (max = { use std :: cmp :: Ordering :: * ; helper :: MAX }) , pattern ({ use std :: cmp :: Ordering :: * ; RE }))]"
)]
#[case::a_type_a_capture_and_a_use(
    r#"#[garde(custom(|| { use helper::run; let w: Wire = format!("{LIMIT}{0}", 1); w }))]"#,
    r#"# [garde (custom ({ use std :: cmp :: Ordering :: * ; | | { use helper :: run ; let w : Wire = format ! ("{LIMIT}{0}" , 1) ; w } }))]"#
)]
#[case::rooted_paths_crates_and_the_validated_value_read_no_glob(
    "#[garde(custom(Self::check), length(max = ::std::usize::MAX, min = core::usize::MIN), custom(self.check), custom(|| { use std::cmp::max; std::fmt::format }))]",
    "# [garde (custom (Self :: check) , length (max = :: std :: usize :: MAX , min = core :: usize :: MIN) , custom (self . check) , custom (| | { use std :: cmp :: max ; std :: fmt :: format }))]"
)]
#[case::a_name_alone_is_no_crate(
    "#[garde(custom(std), custom(|| { use core; 1 }))]",
    "# [garde (custom ({ use std :: cmp :: Ordering :: * ; std }) , custom ({ use std :: cmp :: Ordering :: * ; | | { use core ; 1 } }))]"
)]
fn a_name_the_crate_does_not_name_is_read_through_the_globs(
    #[case] attr: &str,
    #[case] expected: &str,
) {
    let (_dir, _guard) = crate_with("use std::cmp::Ordering::*; pub struct Ctx { pub max: usize }");
    assert_eq!(rerooted(attr), expected);
}

/// What a SeaORM model's rules become (`use sea_orm::entity::prelude::*;`): a
/// closure names what only rustc can read (its parameters, `String`), so the
/// prelude is imported around it; a rule of names the crate names is not
/// wrapped.
#[test]
fn a_rule_of_a_module_with_an_external_prelude() {
    let (_dir, _guard) = crate_with(
        "use sea_orm::entity::prelude::*; pub const MAX_NAME: usize = 8; pub struct Policy; pub fn check() {}",
    );
    assert_eq!(
        rerooted(
            "#[garde(custom(|v: &String, _: &Policy| v.len() <= MAX_NAME), custom(check), length(max = MAX_NAME))]"
        ),
        "# [garde (custom ({ use sea_orm :: entity :: prelude :: * ; | v : & String , _ : & crate :: models :: Policy | v . len () <= crate :: models :: MAX_NAME }) , custom (crate :: models :: check) , length (max = crate :: models :: MAX_NAME))]"
    );
}

/// Without a glob import that cannot be read nothing can supply the name: it
/// stays as written, and nothing is imported.
#[test]
fn a_module_without_unreadable_globs_imports_nothing() {
    let (_dir, _guard) = crate_with("use crate::kinds::*; pub const CAP: usize = 5;");
    assert_eq!(
        rerooted(
            r#"#[garde(custom(|v: &usize| { use helper::run; format!("{LIMIT}"); check(*v, CAP) }))]"#
        ),
        r#"# [garde (custom (| v : & usize | { use helper :: run ; format ! ("{LIMIT}") ; check (* v , crate :: models :: CAP) }))]"#
    );
}

/// Where nothing can be imported around the name (a `context(..)` type, an
/// `adapt(..)` module, a `value_type`), the one external glob still supplies
/// it.
#[test]
fn a_type_outside_an_expression_is_still_guessed() {
    let (_dir, _guard) = crate_with("use shared::*; pub struct Wire;");
    assert_eq!(
        rerooted("#[garde(context(Ctx as ctx), adapt(checks))]"),
        "# [garde (context (shared :: Ctx as ctx) , adapt (shared :: checks))]"
    );
    let module = ["crate", "models"].map(String::from);
    let mut ty: syn::Type = syn::parse_quote!(Vec<(Wire, Far<::std::string::String>)>);
    reroot_type(&mut ty, &module);
    assert_eq!(
        quote!(#ty).to_string(),
        "Vec < (crate :: models :: Wire , shared :: Far < :: std :: string :: String >) >"
    );
}

/// A name the source module reads as one item in the value namespace and as
/// another in the type namespace is imported twice under a block's glob: one
/// block cannot import a name twice (round 6: E0252), so the type's import
/// has a block of its own inside the value's, where it shadows that namespace
/// only.
#[rstest]
#[case::a_function_beside_a_module(
    "pub use crate::kinds::limit; pub fn limit() -> usize { 5 }",
    "#[garde(custom(|v: &usize| { use crate::kinds::inner::*; *v < limit() + limit::TOP }))]",
    "# [garde (custom ({ use crate :: models :: limit as limit ; { use crate :: kinds :: limit as limit ; | v : & usize | { use crate :: kinds :: inner :: * ; * v < limit () + limit :: TOP } } }))]"
)]
#[case::a_variant_beside_a_struct(
    "use self::Kind::*; pub struct User { pub a: usize } pub enum Kind { User, Admin }",
    "#[garde(custom(|v: &usize| { use crate::kinds::inner::*; let u = User { a: 1 }; match kind(*v) { User => u.a, Admin => 0 } }))]",
    "# [garde (custom ({ use crate :: models :: Kind :: User as User ; use crate :: models :: Kind :: Admin as Admin ; { use crate :: models :: User as User ; | v : & usize | { use crate :: kinds :: inner :: * ; let u = User { a : 1 } ; match kind (* v) { User => u . a , Admin => 0 } } } }))]"
)]
#[case::one_item_in_both_namespaces_is_imported_once(
    "pub struct Wire(pub usize);",
    "#[garde(custom(|v: &usize| { use crate::kinds::inner::*; let w: Wire = Wire(*v); w.0 }))]",
    "# [garde (custom ({ use crate :: models :: Wire as Wire ; | v : & usize | { use crate :: kinds :: inner :: * ; let w : Wire = Wire (* v) ; w . 0 } }))]"
)]
fn a_name_of_two_namespaces_is_imported_in_two_blocks(
    #[case] models: &str,
    #[case] attr: &str,
    #[case] expected: &str,
) {
    let (_dir, _guard) = crate_with(models);
    assert_eq!(rerooted(attr), expected);
}

/// A module reached twice through glob imports, under different conditions,
/// brings its names in under each: round 6 read it once, so a prelude globbed
/// under a `#[cfg]` and without one left its external glob under that `#[cfg]`
/// alone (a variant read as a catch-all binding where the compiler drops the
/// conditional import). The weakest conditions are the ones written out; a
/// cycle of glob imports still ends.
#[rstest]
#[case::conditional_first(
    r#"#[cfg(feature = "extra")] pub use crate::extra::*; pub use crate::base::*;"#,
    "# [garde (custom ({ use std :: cmp :: Ordering :: * ; | v : & usize | match v . cmp (& 1) { Less => 1 , _ => 0 } }))]"
)]
#[case::conditional_last(
    r#"pub use crate::base::*; #[cfg(feature = "extra")] pub use crate::extra::*;"#,
    "# [garde (custom ({ use std :: cmp :: Ordering :: * ; | v : & usize | match v . cmp (& 1) { Less => 1 , _ => 0 } }))]"
)]
#[case::two_conditions(
    "#[cfg(unix)] pub use crate::extra::*; #[cfg(windows)] pub use crate::base::*; #[cfg(unix)] #[cfg(windows)] pub use crate::base::*;",
    "# [garde (custom ({ # [cfg (unix)] use std :: cmp :: Ordering :: * ; # [cfg (windows)] use std :: cmp :: Ordering :: * ; | v : & usize | match v . cmp (& 1) { Less => 1 , _ => 0 } }))]"
)]
fn a_module_globbed_twice_is_read_under_each_condition(
    #[case] prelude: &str,
    #[case] expected: &str,
) {
    let (_dir, _guard) = crate_of(&[
        (
            "lib.rs",
            "pub mod models; pub mod prelude; pub mod base; pub mod extra;",
        ),
        (
            "base.rs",
            "pub use std::cmp::Ordering::*; pub use crate::prelude::*;",
        ),
        ("extra.rs", "pub use crate::base::*;"),
        ("prelude.rs", prelude),
        ("models.rs", "use crate::prelude::*;"),
    ]);
    assert_eq!(
        rerooted("#[garde(custom(|v: &usize| match v.cmp(&1) { Less => 1, _ => 0 }))]"),
        expected
    );
}

/// A `mod` a block declares sees nothing around it. Round 6 walked its body
/// as the source module's: `super::MAX` (the source module's `MAX`) became the
/// crate root's, and the module's own `MAX` the source module's.
#[rstest]
#[case::super_is_the_source_module(
    "#[garde(custom(|v: &usize| { mod m { use super::MAX; use super::{Wire, kinds::Shape}; pub fn under(x: usize) -> bool { x < MAX + super::MAX + super::super::MAX } } m::under(*v) }))]",
    "# [garde (custom (| v : & usize | { mod m { use crate :: models :: MAX ; use crate :: models :: { Wire , kinds :: Shape } ; pub fn under (x : usize) -> bool { x < MAX + crate :: models :: MAX + crate :: MAX } } m :: under (* v) }))]"
)]
#[case::its_own_names_stay(
    r#"#[garde(custom(|v: &usize| { mod m { pub const MAX: usize = 5; use std::cmp::max; pub fn under(x: usize) -> bool { match x { MAX => false, n => n < max(MAX, Buf::<MAX>::N) && format!("{MAX}") == "5" } } } m::under(*v) && *v < MAX }))]"#,
    r#"# [garde (custom (| v : & usize | { mod m { pub const MAX : usize = 5 ; use std :: cmp :: max ; pub fn under (x : usize) -> bool { match x { MAX => false , n => n < max (MAX , Buf :: < MAX > :: N) && format ! ("{MAX}") == "5" } } } m :: under (* v) && * v < crate :: models :: MAX }))]"#
)]
#[case::a_module_in_a_module(
    "#[garde(custom(|v: &usize| { mod a { pub mod b { pub use super::super::MAX; pub use super::LOW; pub use super::super::*; } pub const LOW: usize = 1; } *v < a::b::MAX }))]",
    "# [garde (custom (| v : & usize | { mod a { pub mod b { pub use crate :: models :: MAX ; pub use super :: LOW ; pub use crate :: models :: * ; } pub const LOW : usize = 1 ; } * v < a :: b :: MAX }))]"
)]
fn a_module_of_a_block_reads_its_own_names(#[case] attr: &str, #[case] expected: &str) {
    let (_dir, _guard) = crate_with("pub const MAX: usize = 5; pub struct Wire; use crate::kinds;");
    assert_eq!(rerooted(attr), expected);
}

/// The imports around a rule are part of what is kept for its rule list, and
/// are written again when a file that decided one of them changes: the module
/// that globs another crate, and the `#[cfg]` that glob is under.
#[test]
fn the_imports_around_a_rule_follow_the_files_that_decide_them() {
    let (dir, _guard) = crate_of(&[
        ("lib.rs", "pub mod models; pub mod prelude;"),
        ("prelude.rs", "pub use std::cmp::Ordering::*;"),
        (
            "models.rs",
            "use crate::prelude::*; pub const MAX: usize = 5;",
        ),
    ]);
    let module = ["crate", "models"].map(String::from);
    let rule: TokenStream = "custom(|v: &usize| matches!(v.cmp(&MAX), Less))"
        .parse()
        .unwrap();
    let plain: TokenStream = "length(max = MAX)".parse().unwrap();
    let wrapped = |imports: &str| {
        format!(
            "custom ({{ {imports}| v : & usize | matches ! (v . cmp (& crate :: models :: MAX) , Less) }})"
        )
    };
    let first = walked(&rule, &module, &[]);
    assert_eq!(
        first.rules,
        Some(wrapped("use std :: cmp :: Ordering :: * ; "))
    );
    assert!(Rc::ptr_eq(&first, &walked(&rule, &module, &[])));
    // Another rule list of the module shares its glob imports, not its imports.
    assert_eq!(
        walked(&plain, &module, &[]).rules.as_deref(),
        Some("length (max = crate :: models :: MAX)")
    );

    let prelude = dir.path().join("src").join("prelude.rs");
    std::fs::write(&prelude, "#[cfg(unix)] pub use std::cmp::Ordering::*;").unwrap();
    super::super::file_cache::bump_epoch();
    assert_eq!(
        walked(&rule, &module, &[]).rules,
        Some(wrapped("# [cfg (unix)] use std :: cmp :: Ordering :: * ; "))
    );

    std::fs::write(
        &prelude,
        "pub enum Ordering { Less } pub use self::Ordering::*;",
    )
    .unwrap();
    super::super::file_cache::bump_epoch();
    assert_eq!(
        walked(&rule, &module, &[]).rules.as_deref(),
        Some(
            "custom (| v : & usize | matches ! (v . cmp (& crate :: models :: MAX) , crate :: prelude :: Ordering :: Less))"
        )
    );
}

/// Re-exports and glob imports are followed however many there are: a
/// constant and an enum re-exported through 50 modules, and a variant behind
/// 2000 modules that glob-import each other in a ring. This locks the result,
/// not the stack: the round-6 reader, one stack frame per module, passes it
/// too (round 8 ran it), and a ring of 20000 overflows the 2 MiB stack of a
/// test with either reader (the lookup of a name through glob imports,
/// `module_scope::glob_lookup_through`, recurses as well).
#[test]
fn long_chains_of_re_exports_and_glob_imports_end() {
    use std::fmt::Write;
    let (hops, ring) = (50, 2000);
    let mut hop = String::new();
    for i in 0..hops {
        let next = i + 1;
        write!(
            hop,
            "pub mod h{i} {{ pub use super::h{next}::{{HOP, Hk}}; }} "
        )
        .unwrap();
    }
    write!(
        hop,
        "pub mod h{hops} {{ pub const HOP: usize = 5; pub enum Hk {{ Ha }} }}"
    )
    .unwrap();
    let mut files = vec![
        (
            "lib.rs".to_string(),
            "pub mod models; pub mod hops; pub mod ring;".to_string(),
        ),
        ("hops.rs".to_string(), hop),
        (
            "ring/last.rs".to_string(),
            "pub enum Far { Away } pub use self::Far::*;".to_string(),
        ),
        (
            "models.rs".to_string(),
            "use crate::hops::h0::{HOP, Hk}; use crate::hops::h0::Hk::*; use crate::ring::r0::*;"
                .to_string(),
        ),
    ];
    let mut declared = String::from("pub mod last;");
    for i in 0..ring {
        write!(declared, "pub mod r{i};").unwrap();
        let next = (i + 1) % ring;
        let last = if i == 0 {
            "pub use super::last::*;"
        } else {
            ""
        };
        files.push((
            format!("ring/r{i}.rs"),
            format!("pub use super::r{next}::*; {last}"),
        ));
    }
    files.push(("ring.rs".to_string(), declared));
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(name, text)| (&**name, &**text))
        .collect();
    let (_dir, _guard) = crate_of(&files);
    assert_eq!(
        rerooted(
            "#[garde(custom(|v: &usize| match *v { HOP => 1, Ha => 2, Away => 3, other => other }))]"
        ),
        "# [garde (custom (| v : & usize | match * v { crate :: hops :: h0 :: HOP => 1 , crate :: hops :: h0 :: Hk :: Ha => 2 , crate :: ring :: last :: Far :: Away => 3 , other => other }))]"
    );
}
