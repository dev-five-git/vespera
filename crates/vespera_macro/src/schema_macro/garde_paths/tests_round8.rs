//! Round 8 of the cycle-2 audit: what the round-7 walker read wrong, each on
//! a crate of its own whose `crate::models` is the source module.

use rstest::rstest;

use super::*;

/// A crate of `files` (`lib.rs` declares the modules).
fn crate_of(files: &[(&str, &str)]) -> (tempfile::TempDir, crate::env_access::test_env::EnvGuard) {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    for (name, text) in files {
        std::fs::write(src.join(name), text).unwrap();
    }
    let guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    super::super::file_cache::bump_epoch();
    (dir, guard)
}

/// A crate whose `crate::models` is `models`, beside `kinds` and a `prelude`.
fn crate_with(models: &str) -> (tempfile::TempDir, crate::env_access::test_env::EnvGuard) {
    crate_of(&[
        ("lib.rs", "pub mod models; pub mod kinds; pub mod prelude;"),
        (
            "kinds.rs",
            "pub mod limit { pub const TOP: usize = 5; } pub mod inner { pub const OTHER: usize = 9; }",
        ),
        ("prelude.rs", "pub const CAP: usize = 50;"),
        ("models.rs", models),
    ])
}

/// `attr` re-rooted at `crate::models`, with `locals` bound by garde.
fn rerooted(attr: &str, locals: &[&str]) -> String {
    let attr = syn::parse_str::<syn::DeriveInput>(&format!("{attr} struct S;"))
        .unwrap()
        .attrs
        .remove(0);
    let module = ["crate", "models"].map(String::from);
    let locals: Vec<String> = locals.iter().map(ToString::to_string).collect();
    let rerooted = reroot_garde_attr(&attr, (&module, &locals));
    quote!(#rerooted).to_string()
}

/// What garde binds around a rule (the context of `context(Ctx as ctx)`, the
/// fields it checks) is read before anything the module names. Round 7 took
/// such a name for the module's (`limit`, a function beside a field of that
/// name), and wrote the module's glob imports around a rule that named
/// nothing else, where a glob import shadows the binding (`min`, with `use
/// std::cmp::*;`: the DTO called `std::cmp::min`, the source its context).
/// Where a rule needs the imports for another name, the bindings it reads are
/// bound again after them, and read through `(&*name)`: a closure then borrows
/// what the binding refers to, not the binding that ends with the block.
#[rstest]
#[case::a_function_of_the_module_and_one_of_a_glob(
    "#[garde(range(max = *limit - min(4, 9)), custom(check(ctx)))]",
    "# [garde (range (max = * limit - min (4 , 9)) , custom (crate :: models :: check (ctx)))]"
)]
#[case::bound_again_after_the_imports(
    "#[garde(custom(|v: &usize, _: &()| *v < *min && check(v, ctx)))]",
    "# [garde (custom ({ let __vespera_bound = (min , ctx ,) ; { use std :: cmp :: * ; use std :: mem :: * ; let (min , ctx ,) = __vespera_bound ; | v : & usize , _ : & () | * v < * (& * min) && crate :: models :: check (v , (& * ctx)) } }))]"
)]
#[case::a_capture_a_shorthand_field_and_a_keyword(
    r#"#[garde(custom(|v: &usize| { let p = Pair { min, v }; format!("{min}{0}{v}{min:?}", r#type.len()) }))]"#,
    r#"# [garde (custom ({ let __vespera_bound = (min , r#type ,) ; { use std :: cmp :: * ; use std :: mem :: * ; let (min , r#type ,) = __vespera_bound ; | v : & usize | { let p = Pair { min : (& * min) , v } ; format ! ("{min}{0}{v}{min:?}" , (& * r#type) . len () , min = (& * min)) } } }))]"#
)]
#[case::a_name_the_rule_binds_is_its_own(
    r#"#[garde(custom(|min: &usize| { let ctx = 1; let limit = |limit: usize| limit; format!("{ctx}"); *min + ctx + limit(1) }))]"#,
    r#"# [garde (custom ({ use std :: cmp :: * ; use std :: mem :: * ; | min : & usize | { let ctx = 1 ; let limit = | limit : usize | limit ; format ! ("{ctx}") ; * min + ctx + limit (1) } }))]"#
)]
#[case::under_a_glob_of_the_rule_the_name_stays(
    r#"#[garde(custom(|v: &usize| { use crate::kinds::inner::*; format!("{min}"); *v < *min }))]"#,
    r#"# [garde (custom ({ let __vespera_bound = (min ,) ; { use std :: cmp :: * ; use std :: mem :: * ; let (min ,) = __vespera_bound ; | v : & usize | { use crate :: kinds :: inner :: * ; format ! ("{min}") ; * v < * min } } }))]"#
)]
#[case::a_module_of_the_rule_sees_no_binding(
    "#[garde(custom(|v: &usize| { mod m { pub fn f() -> usize { limit() + min(1, 2) } } m::f() + *limit }))]",
    "# [garde (custom ({ let __vespera_bound = (limit ,) ; { use std :: cmp :: * ; use std :: mem :: * ; let (limit ,) = __vespera_bound ; | v : & usize | { mod m { pub fn f () -> usize { limit () + min (1 , 2) } } m :: f () + * (& * limit) } } }))]"
)]
#[case::a_path_a_type_and_a_pattern_are_not_the_binding(
    "#[garde(custom(|v: &limit::Top| match limit::TOP { min => min, } + <ctx>::N))]",
    "# [garde (custom ({ use std :: cmp :: * ; use std :: mem :: * ; | v : & crate :: kinds :: limit :: Top | match crate :: kinds :: limit :: TOP { min => min , } + < ctx > :: N }))]"
)]
fn what_garde_binds_is_read_as_the_binding(#[case] attr: &str, #[case] expected: &str) {
    let (_dir, _guard) = crate_with(
        "use std::cmp::*; use std::mem::*; use crate::kinds::limit; pub fn limit() -> usize { 5 } pub fn check() {}",
    );
    assert_eq!(rerooted(attr, &["ctx", "min", "limit", "type"]), expected);
}

/// The bindings are bound again inside the innermost block of imports (a name
/// of two namespaces has a block of its own), after every import.
#[test]
fn the_bindings_follow_the_imports_of_both_blocks() {
    let (_dir, _guard) =
        crate_with("use std::cmp::*; pub use crate::kinds::limit; pub fn limit() -> usize { 5 }");
    assert_eq!(
        rerooted(
            "#[garde(range(max = { use crate::kinds::inner::*; limit() + limit::TOP + OTHER + *min }))]",
            &["min"]
        ),
        "# [garde (range (max = { let __vespera_bound = (min ,) ; { use crate :: models :: limit as limit ; use std :: cmp :: * ; { use crate :: kinds :: limit as limit ; let (min ,) = __vespera_bound ; { use crate :: kinds :: inner :: * ; limit () + limit :: TOP + OTHER + * min } } } }))]"
    );
}

/// The names garde binds for a struct: the context's, and for a field's rules
/// each field it checks. A field it skips, one it reads no rule of, and one
/// it may skip under a `cfg_attr` are not bound, and neither is a context
/// without a name.
#[rstest]
#[case::a_context_and_the_checked_fields(
    "#[garde(allow_unvalidated, context(Ctx as ctx))] struct S { #[garde(length(max = skip), custom(skip))] a: u8, #[garde(skip)] b: u8, c: u8, #[garde(dive)] #[cfg_attr(unix, garde(skip))] d: u8, #[garde(code = skip)] #[garde] #[cfg_attr(unix, garde(dive), serde(skip))] r#type: u8, #[garde(ascii, skip)] e: u8 }",
    &["ctx"],
    &["ctx", "a", "type"]
)]
#[case::no_context_binding(
    "#[garde(context(Ctx), context(Ctx as))] #[garde = 1] struct S { #[garde(range(max = 1))] a: u8 }",
    &[],
    &["a"]
)]
#[case::a_tuple_struct("struct S(#[garde(range(max = 1))] u8);", &[], &[])]
fn the_names_garde_binds_for_a_struct(
    #[case] source: &str,
    #[case] container: &[&str],
    #[case] fields: &[&str],
) {
    let source: syn::ItemStruct = syn::parse_str(source).unwrap();
    let module = ["crate", "models"].map(String::from);
    let garde = GardeSource::of(&module, &source);
    let names = |names: &[&str]| names.iter().map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!(garde.container(), (&module[..], &names(container)[..]));
    assert_eq!(garde.field(), (&module[..], &names(fields)[..]));
}

/// `alloc` is no crate unless it is linked by that name: with `use std::*;`
/// it is the module that glob import supplies, read through it like any name
/// the crate does not name (round 7 left it without the import: E0433).
#[test]
fn alloc_is_a_name_a_glob_import_may_supply() {
    let (_dir, _guard) = crate_with("use std::*;");
    assert_eq!(
        rerooted(
            "#[garde(length(max = alloc::LIMIT, min = std::usize::MIN + core::usize::MIN))]",
            &[]
        ),
        "# [garde (length (max = { use std :: * ; alloc :: LIMIT } , min = std :: usize :: MIN + core :: usize :: MIN))]"
    );
}

/// A module is read under its weakest conditions first, whatever the order
/// of the imports that reach it.
#[test]
fn the_fewest_conditions_are_read_first() {
    let (_dir, _guard) = crate_of(&[
        (
            "lib.rs",
            "pub mod models; pub mod prelude; pub mod base; pub mod extra;",
        ),
        ("base.rs", "pub use std::cmp::Ordering::*;"),
        ("extra.rs", "#[cfg(b)] pub use crate::base::*;"),
        (
            "prelude.rs",
            "#[cfg(a)] pub use crate::extra::*; #[cfg(c)] pub use crate::base::*;",
        ),
        ("models.rs", "use crate::prelude::*;"),
    ]);
    assert_eq!(
        rerooted(
            "#[garde(custom(|v: &usize| matches!(v.cmp(&1), Less)))]",
            &[]
        ),
        "# [garde (custom ({ # [cfg (c)] use std :: cmp :: Ordering :: * ; # [cfg (a)] # [cfg (b)] use std :: cmp :: Ordering :: * ; | v : & usize | matches ! (v . cmp (& 1) , Less) }))]"
    );
}

/// Modules that glob-import each other, each import under a condition of its
/// own: every way through them is another set of conditions the last one is
/// reached under (1957 among eight modules, which round 7 read in 14 s and
/// wrote as 1957 imports around every rule). A module is
/// read under a bounded number of them, the weakest first.
#[test]
fn conditional_glob_imports_among_each_other_are_read_a_bounded_number_of_times() {
    use std::fmt::Write;
    let modules = 8;
    let mut lib = String::from("pub mod models;");
    let mut files = Vec::new();
    for i in 0..modules {
        write!(lib, "pub mod m{i};").unwrap();
        let mut text = String::new();
        for j in (0..modules).filter(|j| *j != i) {
            write!(text, "#[cfg(k_{i}_{j})] pub use crate::m{j}::*; ").unwrap();
        }
        if i == modules - 1 {
            text.push_str("pub use std::cmp::Ordering::*;");
        }
        files.push((format!("m{i}.rs"), text));
    }
    files.push(("lib.rs".to_string(), lib));
    files.push(("models.rs".to_string(), "use crate::m0::*;".to_string()));
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(name, text)| (&**name, &**text))
        .collect();
    let (_dir, _guard) = crate_of(&files);
    let rule = rerooted(
        "#[garde(custom(|v: &usize| matches!(v.cmp(&1), Less)))]",
        &[],
    );
    assert!(
        rule.starts_with(
            "# [garde (custom ({ # [cfg (k_0_7)] use std :: cmp :: Ordering :: * ; # [cfg (k_0_6)] # [cfg (k_6_7)] use std :: cmp :: Ordering :: * ; "
        ),
        "{rule}"
    );
    assert_eq!(rule.matches("use std :: cmp :: Ordering :: *").count(), 8);
}

/// A `mod` of a block that glob-imports the source module reads what that
/// module names, private items and imports included, which the same import
/// does not bring where the rule is emitted: round 7 left every name of such
/// a `mod` as written (E0425 for a private constant, and a catch-all binding
/// where it was a pattern). Its body is walked like the rule, its own names
/// in scope, and what the walk imports is imported into the `mod`.
#[rstest]
#[case::its_own_names_and_the_modules(
    r#"#[garde(custom(|| { mod m { use super::*; pub const OWN: usize = 1; pub fn under(x: usize) -> bool { match x { MAX => false, OWN => true, Less => true, n => larger(n, OWN) < CAP + Buf::<MAX>::N && format!("{HIDDEN}{OWN}") == "11" } } } m::under(1) }))]"#,
    r#"# [garde (custom (| | { mod m { use crate :: models :: * ; pub const OWN : usize = 1 ; pub fn under (x : usize) -> bool { match x { crate :: models :: MAX => false , OWN => true , Less => true , n => std :: cmp :: max (n , OWN) < crate :: prelude :: CAP + Buf :: < { crate :: models :: MAX } > :: N && format ! ("{HIDDEN}{OWN}" , HIDDEN = crate :: models :: HIDDEN) == "11" } } use std :: cmp :: Ordering :: * ; } m :: under (1) }))]"#
)]
#[case::two_levels_up_a_group_and_what_a_block_globs(
    "#[garde(custom(|| { mod a { pub mod b { use super::super::{self as up, *}; use Kind::Low; pub fn f() -> usize { { use self::k::*; MAX } } mod k {} } pub fn g() -> usize { MAX } } a::b::f() }))]",
    "# [garde (custom (| | { mod a { pub mod b { use crate :: models :: { self as up , * } ; use crate :: models :: Kind :: Low ; pub fn f () -> usize { { use self :: k :: * ; MAX } } mod k { } use crate :: models :: MAX as MAX ; use std :: cmp :: Ordering :: * ; } pub fn g () -> usize { MAX } } a :: b :: f () }))]"
)]
#[case::a_module_that_globs_another_reads_its_own(
    "#[garde(custom(|| { mod a { use super::*; pub mod b { use super::*; use ::std::cmp::*; mod file; pub fn f() -> usize { MAX } } } a::b::f() }))]",
    "# [garde (custom (| | { mod a { use crate :: models :: * ; pub mod b { use super :: * ; use :: std :: cmp :: * ; mod file ; pub fn f () -> usize { MAX } } use std :: cmp :: Ordering :: * ; } a :: b :: f () }))]"
)]
fn a_module_that_globs_the_source_module_reads_its_names(
    #[case] attr: &str,
    #[case] expected: &str,
) {
    let (_dir, _guard) = crate_with(
        "use crate::prelude::*; use std::cmp::Ordering::*; use std::cmp::max as larger; pub const MAX: usize = 5; const HIDDEN: usize = 1; pub enum Kind { Low }",
    );
    assert_eq!(rerooted(attr, &["under", "f"]), expected);
}

/// A private item such a `mod` reads is refused like one the rule reads.
#[test]
fn a_private_item_read_through_a_modules_glob_is_refused() {
    let (_dir, _guard) = crate_with("const HIDDEN: usize = 1;");
    let attrs: Vec<syn::Attribute> = syn::parse_quote!(
        #[garde(custom(|| { mod m { use super::*; pub fn f(x: usize) -> bool { matches!(x, HIDDEN) } } m::f(1) }))]
    );
    let (module, call_site) = (
        ["crate", "models"].map(String::from),
        ["crate", "routes"].map(String::from),
    );
    let error = unreadable_garde_path(&attrs, (&module, &[]), Some(&call_site), true).unwrap();
    assert!(error.to_string().contains("`HIDDEN`"), "{error}");
}

/// The variants a glob import brings in are read again when the enum, two
/// re-exports away, gains one, and the imports around a rule when the source
/// module's own file puts its glob import under a `#[cfg]`.
#[test]
fn the_globs_of_a_module_follow_the_files_behind_them() {
    let (dir, _guard) = crate_of(&[
        (
            "lib.rs",
            "pub mod models; pub mod near; pub mod far; pub mod kinds;",
        ),
        ("near.rs", "pub use crate::far::Kind;"),
        ("far.rs", "pub use crate::kinds::Kind;"),
        ("kinds.rs", "pub enum Kind { Low }"),
        (
            "models.rs",
            "use crate::near::Kind::*; use std::cmp::Ordering::*;",
        ),
    ]);
    let rule = "#[garde(custom(|v: &usize| match v { Low => 1, High => 2, Less => 3 }))]";
    let walked = |imports: &str, high: &str| {
        format!(
            "# [garde (custom ({{ {imports}use std :: cmp :: Ordering :: * ; | v : & usize | match v {{ crate :: near :: Kind :: Low => 1 , {high} => 2 , Less => 3 }} }}))]"
        )
    };
    assert_eq!(rerooted(rule, &[]), walked("", "High"));

    let src = dir.path().join("src");
    std::fs::write(src.join("kinds.rs"), "pub enum Kind { Low, High }").unwrap();
    super::super::file_cache::bump_epoch();
    let high = "crate :: near :: Kind :: High";
    assert_eq!(rerooted(rule, &[]), walked("", high));

    std::fs::write(
        src.join("models.rs"),
        "use crate::near::Kind::*; #[cfg(unix)] use std::cmp::Ordering::*;",
    )
    .unwrap();
    super::super::file_cache::bump_epoch();
    assert_eq!(rerooted(rule, &[]), walked("# [cfg (unix)] ", high));
}

/// The names a format string captures (round 7 read the forms below without a
/// test): a valid placeholder that names a constant is captured once, however
/// often and in whatever form the string names it; a string rustc rejects
/// (`{ MAX}`, `{MAX$}`) gets no argument and stays the error it is; a
/// position is no name.
#[rstest]
#[case::a_space_before_the_name(r#""{ MAX}""#, "")]
#[case::a_space_after_the_name(r#""{MAX }""#, " , MAX = crate :: models :: MAX")]
#[case::a_dollar_after_the_name(r#""{MAX$}""#, "")]
#[case::a_space_before_the_spec(r#""{MAX :?}""#, " , MAX = crate :: models :: MAX")]
#[case::a_spec(r#""{MAX:>8}""#, " , MAX = crate :: models :: MAX")]
#[case::positions(r#""{0}{}" , 1"#, "")]
#[case::named_often(
    r#""{:MAX$}{MAX}{MAX:?}{0:>MAX$.MAX$}{{MAX}}" , 1.5"#,
    " , MAX = crate :: models :: MAX"
)]
#[case::named_by_an_argument(r#""{MAX :?}" , MAX = 1"#, "")]
fn the_captures_of_a_format_string(#[case] arguments: &str, #[case] captured: &str) {
    let (_dir, _guard) = crate_with("pub const MAX: usize = 5;");
    assert_eq!(
        rerooted(&format!("#[garde(custom(|| format!({arguments})))]"), &[]),
        format!("# [garde (custom (| | format ! ({arguments}{captured})))]")
    );
}
