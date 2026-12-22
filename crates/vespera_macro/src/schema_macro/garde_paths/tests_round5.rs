//! Round 5 of the cycle-2 audit: the rules the round-4 walker read wrong,
//! each on a source module of its own (`crate::models`).

use rstest::rstest;

use super::*;

/// A crate whose `crate::models` is `models`. Its neighbours: `kinds`
/// (an enum it globs publicly, one it globs privately, a lowercase constant),
/// `reexp` (re-exports of `kinds`) and `chain` (a cycle of glob imports).
fn crate_with(models: &str) -> (tempfile::TempDir, crate::env_access::test_env::EnvGuard) {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    let files = [
        (
            "lib.rs",
            "pub mod models; pub mod kinds; pub mod reexp; pub mod chain;",
        ),
        (
            "kinds.rs",
            "pub enum Shape { Round, Square } pub use self::Shape::*; pub const deep_lim: usize = 5; \
             mod hidden { pub enum Secret { Dark } } use self::hidden::Secret::*; pub fn helper() {}",
        ),
        (
            "reexp.rs",
            "pub use crate::kinds::Shape; pub use crate::kinds::deep_lim; pub use crate::kinds::ghost;",
        ),
        (
            "chain.rs",
            "pub use crate::chain::a::*; pub mod a { pub use crate::chain::*; }",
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

/// An identifier pattern is the constant, unit struct or variant the source
/// module names, and a binding over anything else it names (rustc's reading):
/// the round-4 rule read every uppercase name the module knows as the item,
/// so a binding named like a braced struct, a function, an alias, an enum or
/// a trait became a path pattern that does not compile. An imported item
/// whose kind cannot be read (another crate's, a module that is not found) is
/// imported around the rule, where rustc reads the pattern.
#[rstest]
#[case::braced_struct_name_binds(
    "#[garde(custom(|v: &usize| { let Pair = *v; Pair < 5 }))]",
    "# [garde (custom (| v : & usize | { let Pair = * v ; Pair < 5 }))]"
)]
#[case::function_name_binds(
    "#[garde(custom(|v: &usize| { let Limit = *v; Limit < 5 }))]",
    "# [garde (custom (| v : & usize | { let Limit = * v ; Limit < 5 }))]"
)]
#[case::static_name_binds(
    "#[garde(custom(|v: &usize| match *v { LIM => LIM }))]",
    "# [garde (custom (| v : & usize | match * v { LIM => LIM }))]"
)]
#[case::alias_name_binds(
    "#[garde(custom(|v: &usize| { let Alias = *v; Alias < 5 }))]",
    "# [garde (custom (| v : & usize | { let Alias = * v ; Alias < 5 }))]"
)]
#[case::enum_name_binds(
    "#[garde(custom(|v: &usize| match *v { Kind => Kind < 5 }))]",
    "# [garde (custom (| v : & usize | match * v { Kind => Kind < 5 }))]"
)]
#[case::trait_name_binds(
    "#[garde(custom(|v: &usize| { for Check in [*v] { Check; } }))]",
    "# [garde (custom (| v : & usize | { for Check in [* v] { Check ; } }))]"
)]
#[case::unit_struct_is_the_item(
    "#[garde(custom(|v: &usize| if let Unit = Unit { 1 } else { 0 }))]",
    "# [garde (custom (| v : & usize | if let crate :: models :: Unit = crate :: models :: Unit { 1 } else { 0 }))]"
)]
#[case::tuple_struct_is_the_item(
    "#[garde(custom(|v: &usize| match *v { Wire => 1 }))]",
    "# [garde (custom (| v : & usize | match * v { crate :: models :: Wire => 1 }))]"
)]
#[case::lowercase_const_is_the_item(
    "#[garde(custom(|v: &usize| match *v { low_max => 1, _ => 0 }))]",
    "# [garde (custom (| v : & usize | match * v { crate :: models :: low_max => 1 , _ => 0 }))]"
)]
#[case::variant_imported_by_name_is_the_item(
    "#[garde(custom(|v: &Kind| match v { Low => 1, High(n) => *n }))]",
    "# [garde (custom (| v : & crate :: models :: Kind | match v { crate :: models :: Kind :: Low => 1 , crate :: models :: Kind :: High (n) => * n }))]"
)]
#[case::const_imported_under_another_name_is_the_item(
    "#[garde(custom(|v: &usize| matches!(*v, CAP)))]",
    "# [garde (custom (| v : & usize | matches ! (* v , crate :: models :: inner :: LIMIT)))]"
)]
#[case::lowercase_const_re_exported_is_the_item(
    "#[garde(custom(|v: &usize| matches!(*v, deep_lim)))]",
    "# [garde (custom (| v : & usize | matches ! (* v , crate :: reexp :: deep_lim)))]"
)]
#[case::lowercase_name_nobody_defines_is_imported(
    "#[garde(custom(|v: &usize| match *v { ghost => ghost }))]",
    "# [garde (custom ({ # [allow (unused_imports)] use crate :: reexp :: ghost as ghost ; | v : & usize | match * v { ghost => ghost } }))]"
)]
#[case::uppercase_name_nobody_defines_is_imported(
    "#[garde(custom(|v: &usize| matches!(*v, Ghost | Thing)))]",
    "# [garde (custom ({ # [allow (unused_imports)] use crate :: kinds :: ghost as Ghost ; # [allow (unused_imports)] use crate :: nope :: Thing as Thing ; | v : & usize | matches ! (* v , Ghost | Thing) }))]"
)]
#[case::external_function_is_imported(
    "#[garde(custom(|v: &usize| match *v { max => max }))]",
    "# [garde (custom ({ # [allow (unused_imports)] use std :: cmp :: max as max ; | v : & usize | match * v { max => max } }))]"
)]
#[case::external_uppercase_import_is_imported(
    "#[garde(custom(|v: &u8| matches!(*v, TOP)))]",
    "# [garde (custom ({ # [allow (unused_imports)] use std :: u8 :: MAX as TOP ; | v : & u8 | matches ! (* v , TOP) }))]"
)]
#[case::constants_nested_in_patterns(
    "#[garde(custom(|v: &usize| matches!((*v, Pair { a: 1 }), (MAX | 1, Pair { a: MAX }) | (x @ 0..=MAX, _))))]",
    "# [garde (custom (| v : & usize | matches ! ((* v , crate :: models :: Pair { a : 1 }) , (crate :: models :: MAX | 1 , crate :: models :: Pair { a : crate :: models :: MAX }) | (x @ 0 ..= crate :: models :: MAX , _))))]"
)]
#[case::path_patterns(
    "#[garde(custom(|v: &Kind| match v { Kind::Low => inner::LIMIT, self::Kind::High(_) => 0 }))]",
    "# [garde (custom (| v : & crate :: models :: Kind | match v { crate :: models :: Kind :: Low => crate :: models :: inner :: LIMIT , crate :: models :: Kind :: High (_) => 0 }))]"
)]
#[case::value_named_like_a_type_stays(
    "#[garde(custom(check(Kind, Pair, Unit, Wire)))]",
    "# [garde (custom (check (Kind , Pair , crate :: models :: Unit , crate :: models :: Wire)))]"
)]
fn identifier_patterns_follow_the_kind_of_the_item(#[case] attr: &str, #[case] expected: &str) {
    let (_dir, _guard) = crate_with(
        "pub const MAX: usize = 5; pub const low_max: usize = 5; pub static LIM: usize = 5; pub fn Limit() -> usize { 5 } pub struct Pair { pub a: usize } pub struct Wire(pub usize); pub struct Unit; pub enum Kind { Low, High(usize) } pub type Alias = usize; pub trait Check {} pub mod inner { pub const LIMIT: usize = 5; } use self::Kind::{Low, High}; use crate::reexp::deep_lim; use crate::reexp::ghost; use crate::kinds::ghost as Ghost; use crate::nope::Thing; use std::cmp::max; use std::u8::MAX as TOP; use self::inner::LIMIT as CAP;",
    );
    assert_eq!(rerooted(attr), expected);
}

/// A `let` binds a value: the module or type of its name is still the source
/// module's. Generic parameters and `fn` parameters (of an item, an `impl`
/// method, a `trait` method) are in scope in their item only.
#[rstest]
#[case::binding_named_like_a_module(
    "#[garde(custom(|v: &usize| { let checks = checks::five(); *v < checks && checks::five() == 5 }))]",
    "# [garde (custom (| v : & usize | { let checks = crate :: models :: checks :: five () ; * v < checks && crate :: models :: checks :: five () == 5 }))]"
)]
#[case::binding_named_like_a_lowercase_struct(
    "#[garde(custom(|v: &usize| { let wire = wire { a: *v }; wire.a + wire { a: 1, ..wire }.a }))]",
    "# [garde (custom (| v : & usize | { let wire = crate :: models :: wire { a : * v } ; wire . a + crate :: models :: wire { a : 1 , .. wire } . a }))]"
)]
#[case::generic_parameters_of_a_block_fn(
    "#[garde(custom(|v: &usize| { fn top<'a, T: Check, const N: usize>(x: &'a T) -> usize { let _: Option<T> = None; N } top::<usize, MAX>(v) + N }))]",
    "# [garde (custom (| v : & usize | { fn top < 'a , T : crate :: models :: Check , const N : usize > (x : & 'a T) -> usize { let _ : Option < T > = None ; N } top :: < usize , { crate :: models :: MAX } > (v) + crate :: models :: N }))]"
)]
#[case::generic_parameters_of_block_items(
    "#[garde(custom(|v: &usize| { struct L<T>(T); enum E<T> { A(T) } union U<T: Copy> { a: T } type A<T> = Option<T>; trait Tr<T> { fn get(&self, limit: T) -> T { limit } } impl<T> Tr<T> for L<T> { fn get(&self, limit: T) -> T { limit } } T; limit() }))]",
    "# [garde (custom (| v : & usize | { struct L < T > (T) ; enum E < T > { A (T) } union U < T : Copy > { a : T } type A < T > = Option < T > ; trait Tr < T > { fn get (& self , limit : T) -> T { limit } } impl < T > Tr < T > for L < T > { fn get (& self , limit : T) -> T { limit } } crate :: models :: T ; crate :: models :: limit () }))]"
)]
#[case::method_parameters_bind_in_their_method(
    "#[garde(custom(|v: &usize| { struct Loc(usize); impl Loc { fn lt(&self, limit: usize) -> bool { self.0 < limit } fn top() -> usize { limit() } } Loc(*v).lt(limit()) }))]",
    "# [garde (custom (| v : & usize | { struct Loc (usize) ; impl Loc { fn lt (& self , limit : usize) -> bool { self . 0 < limit } fn top () -> usize { crate :: models :: limit () } } Loc (* v) . lt (crate :: models :: limit ()) }))]"
)]
#[case::trait_objects_and_bounds(
    "#[garde(custom(|v: &usize| { fn run(c: &dyn Check, d: impl Check) -> bool { c.ok() } let x: <Wire as HasOut>::Out = *v; let a: [u8; MAX] = [0; MAX]; <Wire as Into<T>>::into(Wire(1)); x < 5 }))]",
    "# [garde (custom (| v : & usize | { fn run (c : & dyn crate :: models :: Check , d : impl crate :: models :: Check) -> bool { c . ok () } let x : < crate :: models :: Wire as crate :: models :: HasOut > :: Out = * v ; let a : [u8 ; crate :: models :: MAX] = [0 ; crate :: models :: MAX] ; < crate :: models :: Wire as Into < crate :: models :: T > > :: into (crate :: models :: Wire (1)) ; x < 5 }))]"
)]
#[case::const_generic_arguments(
    "#[garde(custom(|v: &usize| *v < Buf::<MAX>::n() + Buf::<{ MAX }>::n() + Vec::<Wire>::new().len() + Vec::<u8>::new().len()))]",
    "# [garde (custom (| v : & usize | * v < crate :: models :: Buf :: < { crate :: models :: MAX } > :: n () + crate :: models :: Buf :: < { crate :: models :: MAX } > :: n () + Vec :: < crate :: models :: Wire > :: new () . len () + Vec :: < u8 > :: new () . len ()))]"
)]
#[case::attributes_and_visibility_are_no_paths(
    "#[garde(custom(|v: &usize| { #[inline] #[allow(dead_code)] pub(super) fn run() {} pub(in crate::allow) struct Loc; 1 }))]",
    "# [garde (custom (| v : & usize | { # [inline] # [allow (dead_code)] pub (super) fn run () { } pub (in crate :: allow) struct Loc ; 1 }))]"
)]
#[case::struct_literal_fields_and_rest(
    "#[garde(custom(check(wire { a: MAX, ..base() })))]",
    "# [garde (custom (check (crate :: models :: wire { a : crate :: models :: MAX , .. base () })))]"
)]
#[case::shorthand_fields_that_name_a_constant(
    "#[garde(custom(|v: &usize| match (wire { MAX }) { wire { MAX } => 1, wire { a } => wire { a }.a }))]",
    "# [garde (custom (| v : & usize | match (crate :: models :: wire { MAX : crate :: models :: MAX }) { crate :: models :: wire { MAX : crate :: models :: MAX } => 1 , crate :: models :: wire { a } => crate :: models :: wire { a } . a }))]"
)]
#[case::absolute_paths_stay(
    "#[garde(custom(::std::cmp::max(MAX, ::core::primitive::usize::MIN)))]",
    "# [garde (custom (:: std :: cmp :: max (crate :: models :: MAX , :: core :: primitive :: usize :: MIN)))]"
)]
#[case::inline_capture_of_a_local_stays(
    r#"#[garde(custom(|v: &usize| { let limit = *v; format!("{limit}{MAX}") }))]"#,
    r#"# [garde (custom (| v : & usize | { let limit = * v ; format ! ("{limit}{MAX}" , MAX = crate :: models :: MAX) }))]"#
)]
#[case::format_string_position(
    r#"#[garde(custom(|v: &usize| { assert!(*v < 9, "{MAX}"); assert_eq!("{MAX}", "{MAX}", "{MAX}"); write!(out, "{MAX}"); unreachable!("{MAX}") }))]"#,
    r#"# [garde (custom (| v : & usize | { assert ! (* v < 9 , "{MAX}" , MAX = crate :: models :: MAX) ; assert_eq ! ("{MAX}" , "{MAX}" , "{MAX}" , MAX = crate :: models :: MAX) ; write ! (out , "{MAX}" , MAX = crate :: models :: MAX) ; unreachable ! ("{MAX}" , MAX = crate :: models :: MAX) }))]"#
)]
fn scopes_are_per_namespace_and_per_item(#[case] attr: &str, #[case] expected: &str) {
    let (_dir, _guard) = crate_with(
        "pub const MAX: usize = 5; pub const N: usize = 9; pub fn limit() -> usize { 5 } pub struct T; pub struct wire { pub a: usize } pub struct Wire(pub usize); pub trait Check { fn ok(&self) -> bool; } pub trait HasOut { type Out; } pub mod checks { pub fn five() -> usize { 5 } } pub struct Buf<const K: usize>; pub mod allow {} pub mod inline {}",
    );
    assert_eq!(rerooted(attr), expected);
}

/// A `use` in a block is written where the block is, so its path is the
/// source module's (it was copied as written: E0432 in the DTO's module).
#[rstest]
#[case::self_and_module_paths(
    "#[garde(custom(|v: &usize| { use self::inner::LIMIT; use inner::LIMIT as L; use super::kinds::helper; use Kind::{Low, High}; use self::{inner as i, Kind::*}; 1 }))]",
    "# [garde (custom (| v : & usize | { use crate :: models :: inner :: LIMIT ; use crate :: models :: inner :: LIMIT as L ; use crate :: kinds :: helper ; use crate :: models :: Kind :: { Low , High } ; use crate :: models :: { inner as i , Kind :: * } ; 1 }))]"
)]
#[case::single_names(
    "#[garde(custom(|v: &usize| { use limit as cap; use Wire; use {limit as other, std::cmp::max}; cap() }))]",
    "# [garde (custom (| v : & usize | { use crate :: models :: limit as cap ; use crate :: models :: Wire as Wire ; use { crate :: models :: limit as other , std :: cmp :: max } ; cap () }))]"
)]
#[case::unknown_and_absolute_paths_stay(
    "#[garde(custom(|v: &usize| { use std::cmp::{self, max}; use ::std::cmp::min; use nope; use *; 1 }))]",
    "# [garde (custom (| v : & usize | { use std :: cmp :: { self , max } ; use :: std :: cmp :: min ; use nope ; use * ; 1 }))]"
)]
#[case::names_of_the_block_shadow_the_module(
    "#[garde(custom(|v: &usize| { mod inner { pub const LIMIT: usize = 1; } use inner::LIMIT; fn limit() {} use limit as cap; struct Pair { a: usize } 1 }))]",
    "# [garde (custom (| v : & usize | { mod inner { pub const LIMIT : usize = 1 ; } use inner :: LIMIT ; fn limit () { } use limit as cap ; struct Pair { a : usize } 1 }))]"
)]
#[case::block_enum_glob_brings_its_variants(
    "#[garde(custom(|v: &usize| { enum Loc { Low, High } enum Other { A } use Loc::*; use std::cmp::*; match Loc::Low { Low => Low, High => High } }))]",
    "# [garde (custom (| v : & usize | { enum Loc { Low , High } enum Other { A } use Loc :: * ; use std :: cmp :: * ; match Loc :: Low { Low => Low , High => High } }))]"
)]
fn block_uses_resolve_in_the_source_module(#[case] attr: &str, #[case] expected: &str) {
    let (_dir, _guard) = crate_with(
        "pub fn limit() -> usize { 5 } pub struct Wire(pub usize); pub enum Kind { Low, High } use self::Kind::*; pub mod inner { pub const LIMIT: usize = 5; }",
    );
    assert_eq!(rerooted(attr), expected);
}

/// The variants an enum glob brings in: the enum re-exported under another
/// path, a module that globs its own enum, a private glob the module cannot
/// read, a glob cycle.
#[rstest]
#[case::re_exported_enum(
    "#[garde(custom(|v: &usize| match shape() { Round => 1, Square => 2 }))]",
    "# [garde (custom (| v : & usize | match crate :: models :: shape () { crate :: reexp :: Shape :: Round => 1 , crate :: reexp :: Shape :: Square => 2 }))]"
)]
#[case::unknown_names_in_a_glob_cycle_bind(
    "#[garde(custom(|v: &usize| match shape() { Dark => 1, Far => 2 }))]",
    "# [garde (custom (| v : & usize | match crate :: models :: shape () { Dark => 1 , Far => 2 }))]"
)]
fn glob_imported_variants(#[case] attr: &str, #[case] expected: &str) {
    let (_dir, _guard) = crate_with(
        "use crate::reexp::Shape::*; use crate::kinds::Missing::*; use crate::chain::*; pub fn shape() {}",
    );
    assert_eq!(rerooted(attr), expected);
}

/// `use crate::kinds::*;` where `kinds` globs its own enum publicly and a
/// hidden one privately.
#[rstest]
#[case::nested_glob(
    "#[garde(custom(|v: &usize| match shape() { Round => 1, Square => 2, Dark => 3 }))]",
    "# [garde (custom (| v : & usize | match crate :: models :: shape () { crate :: kinds :: Shape :: Round => 1 , crate :: kinds :: Shape :: Square => 2 , Dark => 3 }))]"
)]
fn module_glob_of_an_enum_glob(#[case] attr: &str, #[case] expected: &str) {
    let (_dir, _guard) = crate_with("use crate::kinds::*; pub fn shape() {}");
    assert_eq!(rerooted(attr), expected);
}

/// An identifier pattern the crate does not name, in a module with external
/// glob imports, is whatever those globs make it: they are imported around
/// the rule (the pattern was a silent catch-all binding in the DTO's module),
/// in a block the rule's expression is the value of.
#[rstest]
#[case::closure(
    "#[garde(custom(|v: &usize, _: &()| match v.cmp(&MAX) { Less => 1, _ => 0 }))]",
    "# [garde (custom ({ # [allow (unused_imports)] use std :: cmp :: Ordering :: * ; # [allow (unused_imports)] use :: std :: fmt :: * ; | v : & usize , _ : & () | match v . cmp (& crate :: models :: MAX) { Less => 1 , _ => 0 } }))]"
)]
#[case::closure_parameters_read_the_imports(
    "#[garde(custom(|mut a: usize, ref b: usize, (c, Wire(d)): (usize, Wire), _: u8| match a.cmp(b) { Less => 1, _ => 0 }))]",
    "# [garde (custom ({ # [allow (unused_imports)] use std :: cmp :: Ordering :: * ; # [allow (unused_imports)] use :: std :: fmt :: * ; | mut a : usize , ref b : usize , (c , crate :: models :: Wire (d)) : (usize , crate :: models :: Wire) , _ : u8 | match a . cmp (b) { Less => 1 , _ => 0 } }))]"
)]
#[case::closure_without_parameters(
    "#[garde(custom(|| match 1.cmp(&2) { Less => 1, _ => 0 }))]",
    "# [garde (custom ({ # [allow (unused_imports)] use std :: cmp :: Ordering :: * ; # [allow (unused_imports)] use :: std :: fmt :: * ; | | match 1 . cmp (& 2) { Less => 1 , _ => 0 } }))]"
)]
#[case::expression(
    "#[garde(custom(check(match 1.cmp(&2) { Less => 1, _ => 0 })), length(max = match 1.cmp(&2) { Less => 1, less => 0 }))]",
    "# [garde (custom ({ # [allow (unused_imports)] use std :: cmp :: Ordering :: * ; # [allow (unused_imports)] use :: std :: fmt :: * ; check (match 1 . cmp (& 2) { Less => 1 , _ => 0 }) }) , length (max = { # [allow (unused_imports)] use std :: cmp :: Ordering :: * ; # [allow (unused_imports)] use :: std :: fmt :: * ; match 1 . cmp (& 2) { Less => 1 , less => 0 } }))]"
)]
#[case::lowercase_patterns_read_the_imports_too(
    "#[garde(custom(|v: &usize| match *v { MAX => 1, Round => 2, other => other }))]",
    "# [garde (custom ({ # [allow (unused_imports)] use std :: cmp :: Ordering :: * ; # [allow (unused_imports)] use :: std :: fmt :: * ; | v : & usize | match * v { crate :: models :: MAX => 1 , crate :: kinds :: Shape :: Round => 2 , other => other } }))]"
)]
#[case::resolved_patterns_import_nothing(
    "#[garde(custom(|_: &usize| match 1 { MAX => 1, Round => 2, _ => 3 }), custom(check))]",
    "# [garde (custom (| _ : & usize | match 1 { crate :: models :: MAX => 1 , crate :: kinds :: Shape :: Round => 2 , _ => 3 }) , custom (check))]"
)]
fn external_globs_are_imported_for_unresolved_patterns(#[case] attr: &str, #[case] expected: &str) {
    let (_dir, _guard) = crate_with(
        "use std::cmp::Ordering::*; use ::std::fmt::*; use crate::kinds::*; pub struct Wire(pub usize); pub const MAX: usize = 5;",
    );
    assert_eq!(rerooted(attr), expected);
}

/// One external glob supplies the names the module does not know, but never
/// a name the crate does name (a tuple struct's constructor, a variant), and
/// never an identifier pattern (an uppercase binding stays a binding).
#[rstest]
#[case::crate_names_win(
    "#[garde(custom(|v: &usize| { let k = if Wire(*v).0 < 5 { Low } else { High(max(*v, 1)) }; (Unit, k) }))]",
    "# [garde (custom ({ # [allow (unused_imports)] use std :: cmp :: * ; | v : & usize | { let k = if crate :: models :: Wire (* v) . 0 < 5 { crate :: models :: Kind :: Low } else { crate :: models :: Kind :: High (std :: cmp :: max (* v , 1)) } ; (crate :: models :: Unit , k) } }))]"
)]
#[case::uppercase_binding_stays(
    "#[garde(custom(|v: &usize| { let N = max(*v, 1); N < 5 }))]",
    "# [garde (custom ({ # [allow (unused_imports)] use std :: cmp :: * ; | v : & usize | { let N = std :: cmp :: max (* v , 1) ; N < 5 } }))]"
)]
#[case::supplied_use_and_type(
    "#[garde(custom(|v: &usize| { use helper::run; let o: Ordering = Ordering::Less; 1 }))]",
    "# [garde (custom ({ # [allow (unused_imports)] use std :: cmp :: * ; | v : & usize | { use std :: cmp :: helper :: run ; let o : std :: cmp :: Ordering = std :: cmp :: Ordering :: Less ; 1 } }))]"
)]
fn one_external_glob_supplies_values_not_bindings(#[case] attr: &str, #[case] expected: &str) {
    let (_dir, _guard) = crate_with(
        "use std::cmp::*; pub struct Wire(pub usize); pub struct Unit; pub enum Kind { Low, High(usize) } use self::Kind::*;",
    );
    assert_eq!(rerooted(attr), expected);
}

/// A source module that is not found names nothing: every name stays.
#[test]
fn a_module_that_is_not_found_keeps_every_name() {
    let (_dir, _guard) = crate_with("");
    let attr: syn::Attribute =
        syn::parse_quote!(#[garde(custom(|v: &usize| match check(*v) { Low => MAX, _ => 0 }))]);
    let module = ["crate", "nope"].map(String::from);
    let rerooted = reroot_garde_attr(&attr, &module);
    assert_eq!(quote!(#rerooted).to_string(), quote!(#attr).to_string());
}

/// One rule list is walked once per source module (the readability check and
/// the emitted attribute share the walk, as do the DTOs of one source), until
/// a file the walk read changes.
#[test]
fn a_rule_list_is_walked_once_until_its_module_changes() {
    let (dir, _guard) = crate_with("pub const MAX: usize = 5;");
    let tokens = quote!(length(max = MAX));
    let module = ["crate", "models"].map(String::from);
    let first = walked(&tokens, &module);
    assert!(Rc::ptr_eq(&first, &walked(&tokens, &module)));
    assert_eq!(
        first.rules.as_deref(),
        Some("length (max = crate :: models :: MAX)")
    );
    let models = dir.path().join("src").join("models.rs");
    std::fs::write(models, "pub const ANOTHER_NAME: usize = 5;").unwrap();
    super::super::file_cache::bump_epoch();
    let second = walked(&tokens, &module);
    assert_eq!(second.rules.as_deref(), Some("length (max = MAX)"));
}

/// A variant is readable where its enum is: a glob-imported variant of a
/// private enum is refused under the name the source wrote. A meta that is no
/// list names nothing.
#[rstest]
#[case::variant_of_a_private_enum(
    "#[garde(custom(|v: &usize| match kind() { Low => 1, High => 2 }))]",
    Some("Low")
)]
#[case::path_meta("#[garde]", None)]
fn unreadable_variants_are_refused(#[case] attr: &str, #[case] refused: Option<&str>) {
    let (_dir, _guard) = crate_with("enum Kind { Low, High } use self::Kind::*; pub fn kind() {}");
    let attrs = syn::parse_str::<syn::DeriveInput>(&format!("{attr} struct S;"))
        .unwrap()
        .attrs;
    let module = ["crate", "models"].map(String::from);
    let call_site = ["crate", "kinds"].map(String::from);
    let error = unreadable_garde_path(&attrs, &module, Some(&call_site), true);
    assert_eq!(
        error.map(|error| error.to_string()),
        refused.map(|name| format!(
            "garde path `{name}` names an item private to its module: make it `pub(crate)`, or declare the DTO in that module"
        ))
    );
}
