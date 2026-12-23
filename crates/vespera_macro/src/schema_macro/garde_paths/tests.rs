use rstest::rstest;

use super::*;

/// `crate::models::user` defines `check_name` / `Ctx` and imports
/// `crate::util::{make_check, Check}`; `crate::models` defines `Limits`
/// (`super::Limits`); `std_fn` is unknown there.
fn garde_crate() -> (tempfile::TempDir, crate::env_access::test_env::EnvGuard) {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("models")).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod models; pub mod util;").unwrap();
    std::fs::write(src.join("models.rs"), "pub mod user; pub struct Limits;").unwrap();
    std::fs::write(
        src.join("util.rs"),
        "pub fn make_check() {} pub trait Check {}",
    )
    .unwrap();
    std::fs::write(
        src.join("models").join("user.rs"),
        "use crate::util::{make_check, Check}; fn check_name() {} pub struct Ctx; \
         struct Hidden; pub(crate) fn crate_check() {} \
         pub const MAX_NAME: usize = 50; static EMAIL_RE: u8 = 0; \
         pub mod checks { pub fn apply() {} } pub const max_len: usize = 5; pub struct Wire(pub usize); pub struct Unit; \
             pub enum Kind { Low, High(usize) } use self::Kind::*; pub fn helper() {}",
    )
    .unwrap();
    let guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    super::super::file_cache::bump_epoch();
    (dir, guard)
}

#[rstest]
#[case::custom_fn(
    "#[garde(length(min = 1), custom(check_name))]",
    "# [garde (length (min = 1) , custom (crate :: models :: user :: check_name))]"
)]
#[case::custom_call(
    "#[garde(custom(make_check(&self.other)))]",
    "# [garde (custom (crate :: util :: make_check (& self . other)))]"
)]
#[case::nested_inner(
    "#[garde(inner(custom(check_name)))]",
    "# [garde (inner (custom (crate :: models :: user :: check_name)))]"
)]
#[case::context(
    "#[garde(context(Ctx))]",
    "# [garde (context (crate :: models :: user :: Ctx))]"
)]
#[case::context_binding(
    "#[garde(context(Ctx as ctx))]",
    "# [garde (context (crate :: models :: user :: Ctx as ctx))]"
)]
#[case::adapt_module(
    "#[garde(adapt(checks), length(min = 1))]",
    "# [garde (adapt (crate :: models :: user :: checks) , length (min = 1))]"
)]
#[case::unknown_kept("#[garde(custom(std_fn))]", "# [garde (custom (std_fn))]")]
#[case::closure_kept(
    "#[garde(custom(|v: &str, _| Ok(())))]",
    "# [garde (custom (| v : & str , _ | Ok (())))]"
)]
#[case::generic_context(
    "#[garde(context(Ctx<u8>))]",
    "# [garde (context (crate :: models :: user :: Ctx < u8 >))]"
)]
#[case::cast(
    "#[garde(length(max = MAX_NAME as usize))]",
    "# [garde (length (max = crate :: models :: user :: MAX_NAME as usize))]"
)]
#[case::index_array_tuple(
    "#[garde(custom(make_check([MAX_NAME][0], (MAX_NAME, 1), MAX_NAME..)))]",
    "# [garde (custom (crate :: util :: make_check ([crate :: models :: user :: MAX_NAME] [0] , (crate :: models :: user :: MAX_NAME , 1) , crate :: models :: user :: MAX_NAME ..)))]"
)]
#[case::block(
    "#[garde(range(max = { MAX_NAME }))]",
    "# [garde (range (max = { crate :: models :: user :: MAX_NAME }))]"
)]
#[case::generic_fn(
    "#[garde(custom(Ctx::<u8>::check))]",
    "# [garde (custom (crate :: models :: user :: Ctx :: < u8 > :: check))]"
)]
#[case::qself_trait(
    "#[garde(custom(<super::Limits as Check>::check))]",
    "# [garde (custom (< crate :: models :: Limits as crate :: util :: Check > :: check))]"
)]
#[case::qself_bare_type(
    "#[garde(custom(<super::Limits>::check))]",
    "# [garde (custom (< crate :: models :: Limits > :: check))]"
)]
#[case::qself_unknown_kept(
    "#[garde(custom(<std_ty as std_tr>::f))]",
    "# [garde (custom (< std_ty as std_tr > :: f))]"
)]
#[case::non_meta_list_kept(
    r#"#[garde(pattern(r"^a"), skip)]"#,
    "# [garde (pattern (r\"^a\") , skip)]"
)]
#[case::unparseable_kept("#[garde(= 1)]", "# [garde (= 1)]")]
#[case::bad_custom_kept("#[garde(custom(,))]", "# [garde (custom (,))]")]
#[case::bad_context_kept("#[garde(context(Ctx as))]", "# [garde (context (Ctx as))]")]
#[case::path_attr_kept("#[garde]", "# [garde]")]
#[case::length_const(
    "#[garde(length(min = 1, max = MAX_NAME))]",
    "# [garde (length (min = 1 , max = crate :: models :: user :: MAX_NAME))]"
)]
#[case::range_expr(
    "#[garde(range(max = MAX_NAME * 2 + (-MAX_NAME)))]",
    "# [garde (range (max = crate :: models :: user :: MAX_NAME * 2 + (- crate :: models :: user :: MAX_NAME)))]"
)]
#[case::pattern_static(
    "#[garde(pattern(EMAIL_RE))]",
    "# [garde (pattern (crate :: models :: user :: EMAIL_RE))]"
)]
#[case::pattern_deref(
    "#[garde(pattern(&*EMAIL_RE))]",
    "# [garde (pattern (& * crate :: models :: user :: EMAIL_RE))]"
)]
#[case::contains_method(
    "#[garde(contains(EMAIL_RE.to_string()), prefix(\"a\"), suffix(Ctx::x()))]",
    "# [garde (contains (crate :: models :: user :: EMAIL_RE . to_string ()) , prefix (\"a\") , suffix (crate :: models :: user :: Ctx :: x ()))]"
)]
#[case::if_cond(
    "#[garde(if(cond = self.n > MAX_NAME, length(max = MAX_NAME)))]",
    "# [garde (if (cond = self . n > crate :: models :: user :: MAX_NAME , length (max = crate :: models :: user :: MAX_NAME)))]"
)]
#[case::custom_const_arg(
    "#[garde(custom(make_check(MAX_NAME, Self::X, self)))]",
    "# [garde (custom (crate :: util :: make_check (crate :: models :: user :: MAX_NAME , Self :: X , self)))]"
)]
#[case::vec_macro_const(
    "#[garde(custom(make_check(vec![MAX_NAME])))]",
    "# [garde (custom (crate :: util :: make_check (vec ! [crate :: models :: user :: MAX_NAME])))]"
)]
#[case::format_macro_const(
    r#"#[garde(custom(make_check(format!("{}", MAX_NAME))))]"#,
    r#"# [garde (custom (crate :: util :: make_check (format ! ("{}" , crate :: models :: user :: MAX_NAME))))]"#
)]
// R89-SM2-L1: an implicit `{NAME}` capture is an argument of the source
// module too; it becomes an explicit `NAME = path` argument.
#[case::format_inline_capture(
    r#"#[garde(custom(make_check(format!("{MAX_NAME}"))))]"#,
    r#"# [garde (custom (crate :: util :: make_check (format ! ("{MAX_NAME}" , MAX_NAME = crate :: models :: user :: MAX_NAME))))]"#
)]
#[case::format_escaped_braces_kept(
    r#"#[garde(custom(make_check(format!("{{MAX_NAME}}"))))]"#,
    r#"# [garde (custom (crate :: util :: make_check (format ! ("{{MAX_NAME}}"))))]"#
)]
#[case::format_explicit_named_kept(
    r#"#[garde(custom(make_check(format!("{check_name}", check_name = MAX_NAME))))]"#,
    r#"# [garde (custom (crate :: util :: make_check (format ! ("{check_name}" , check_name = crate :: models :: user :: MAX_NAME))))]"#
)]
#[case::format_spec_width_capture(
    r#"#[garde(custom(make_check(format!("{}{:>MAX_NAME$}", MAX_NAME, 1))))]"#,
    r#"# [garde (custom (crate :: util :: make_check (format ! ("{}{:>MAX_NAME$}" , crate :: models :: user :: MAX_NAME , 1 , MAX_NAME = crate :: models :: user :: MAX_NAME))))]"#
)]
#[case::format_unknown_capture_kept(
    r#"#[garde(custom(make_check(format!("{nope}"))))]"#,
    r#"# [garde (custom (crate :: util :: make_check (format ! ("{nope}"))))]"#
)]
#[case::format_unclosed_brace_kept(
    r#"#[garde(custom(make_check(format!("{MAX_NAME"))))]"#,
    r#"# [garde (custom (crate :: util :: make_check (format ! ("{MAX_NAME"))))]"#
)]
#[case::format_non_path_named_arg_kept(
    r#"#[garde(custom(make_check(format!("{}", self.n = MAX_NAME))))]"#,
    r#"# [garde (custom (crate :: util :: make_check (format ! ("{}" , self . n = crate :: models :: user :: MAX_NAME))))]"#
)]
#[case::non_format_literal_kept(
    r#"#[garde(custom(make_check(vec!["{MAX_NAME}"])))]"#,
    r#"# [garde (custom (crate :: util :: make_check (vec ! ["{MAX_NAME}"])))]"#
)]
#[case::vec_repeat_const(
    "#[garde(custom(make_check(vec![MAX_NAME; 3])))]",
    "# [garde (custom (crate :: util :: make_check (vec ! [crate :: models :: user :: MAX_NAME ; 3])))]"
)]
#[case::closure_body_rerooted(
    "#[garde(custom(|v: &String, _: &()| v.len() <= MAX_NAME))]",
    "# [garde (custom (| v : & String , _ : & () | v . len () <= crate :: models :: user :: MAX_NAME))]"
)]
#[case::struct_literal_path_rerooted(
    "#[garde(custom(check(&Hidden {})))]",
    "# [garde (custom (check (& crate :: models :: user :: Hidden { })))]"
)]
#[case::cast_type_rerooted(
    "#[garde(custom(check(x as Hidden)))]",
    "# [garde (custom (check (x as crate :: models :: user :: Hidden)))]"
)]
#[case::closure_tuple_and_reference_parameters_shadow(
    "#[garde(custom(|(check_name, _): (usize, u8), &_: &u8| check_name > 0))]",
    "# [garde (custom (| (check_name , _) : (usize , u8) , & _ : & u8 | check_name > 0))]"
)]
// A name a closure body binds with `let` / a tuple-struct parameter pattern
// is a local, not the source module's `check_name` (round 2, R2-GARDE-1).
#[case::closure_let_binding_shadows(
    "#[garde(custom(|v: &String, _: &()| { let check_name = 3usize; check_name > v.len() }))]",
    "# [garde (custom (| v : & String , _ : & () | { let check_name = 3usize ; check_name > v . len () }))]"
)]
#[case::closure_tuple_struct_parameter_shadows(
    "#[garde(custom(|Wrapper(check_name): &Wrapper| check_name > 0))]",
    "# [garde (custom (| Wrapper (check_name) : & Wrapper | check_name > 0))]"
)]
// Scope, not the whole closure: a name is a local only where Rust sees its
// binding (round 2 bound closure-wide, so a use outside the scope was
// left bare and broke the generated validator: round 3, R3-GARDE-1).
#[case::let_scope_ends_with_its_block(
    "#[garde(custom(|v: &String| { let x = { let check_name = 3usize; check_name }; check_name() > v.len() + x }))]",
    "# [garde (custom (| v : & String | { let x = { let check_name = 3usize ; check_name } ; crate :: models :: user :: check_name () > v . len () + x }))]"
)]
#[case::let_initialiser_sees_the_outer_name(
    "#[garde(custom(|v: &usize| { let check_name = check_name() + *v; check_name }))]",
    "# [garde (custom (| v : & usize | { let check_name = crate :: models :: user :: check_name () + * v ; check_name }))]"
)]
#[case::if_let_binding_scopes_the_then_branch(
    "#[garde(custom(|v: &usize| { if let Some(check_name) = Some(*v) { 1 } else { check_name() } }))]",
    "# [garde (custom (| v : & usize | { if let Some (check_name) = Some (* v) { 1 } else { crate :: models :: user :: check_name () } }))]"
)]
#[case::match_arm_binding_scopes_the_arm(
    "#[garde(custom(|v: &usize| { match *v { check_name => 1, _ => check_name() } }))]",
    "# [garde (custom (| v : & usize | { match * v { check_name => 1 , _ => crate :: models :: user :: check_name () } }))]"
)]
#[case::match_guard_sees_the_arm_binding(
    "#[garde(custom(|v: &usize| { match *v { n if n > MAX_NAME => n, _ => MAX_NAME } }))]",
    "# [garde (custom (| v : & usize | { match * v { n if n > crate :: models :: user :: MAX_NAME => n , _ => crate :: models :: user :: MAX_NAME } }))]"
)]
#[case::for_binding_scopes_the_body(
    "#[garde(custom(|v: &Vec<usize>| { let mut t = 0; for check_name in v.iter() { t += check_name; } t + check_name() }))]",
    "# [garde (custom (| v : & Vec < usize > | { let mut t = 0 ; for check_name in v . iter () { t += check_name ; } t + crate :: models :: user :: check_name () }))]"
)]
#[case::while_let_binding_scopes_the_body(
    "#[garde(custom(|v: &Vec<usize>| { let mut it = v.iter(); while let Some(check_name) = it.next() { } check_name() }))]",
    "# [garde (custom (| v : & Vec < usize > | { let mut it = v . iter () ; while let Some (check_name) = it . next () { } crate :: models :: user :: check_name () }))]"
)]
#[case::if_condition_path_rerooted(
    "#[garde(custom(|v: &usize| if MAX_NAME > 0 { MAX_NAME } else { 0 }))]",
    "# [garde (custom (| v : & usize | if crate :: models :: user :: MAX_NAME > 0 { crate :: models :: user :: MAX_NAME } else { 0 }))]"
)]
#[case::inner_closure_parameter_shadows_only_its_body(
    "#[garde(custom(|v: &usize| { let w = |check_name: usize| check_name; w(1) + check_name() }))]",
    "# [garde (custom (| v : & usize | { let w = | check_name : usize | check_name ; w (1) + crate :: models :: user :: check_name () }))]"
)]
// A constant is a constant pattern (rustc's reading of an uppercase
// identifier the module names): re-rooted, never a catch-all binding.
#[case::const_arm_pattern_rerooted(
    "#[garde(custom(|v: &usize| { match *v { MAX_NAME => 1, _ => MAX_NAME } }))]",
    "# [garde (custom (| v : & usize | { match * v { crate :: models :: user :: MAX_NAME => 1 , _ => crate :: models :: user :: MAX_NAME } }))]"
)]
#[case::const_subpattern_rerooted(
    "#[garde(custom(|v: &usize| { match *v { x @ MAX_NAME => x, _ => 0 } }))]",
    "# [garde (custom (| v : & usize | { match * v { x @ crate :: models :: user :: MAX_NAME => x , _ => 0 } }))]"
)]
#[case::block_struct_literal_is_local(
    "#[garde(custom(|v: &usize| { struct Hidden { a: usize } let h = Hidden { a: *v }; h.a > 0 }))]",
    "# [garde (custom (| v : & usize | { struct Hidden { a : usize } let h = Hidden { a : * v } ; h . a > 0 }))]"
)]
#[case::matches_with_a_malformed_guard_kept(
    "#[garde(custom(|v: &usize| matches!(*v, Some(k) if)))]",
    "# [garde (custom (| v : & usize | matches ! (* v , Some (k) if)))]"
)]
#[case::if_without_else_walked(
    "#[garde(custom(|v: &usize| { if *v > MAX_NAME { } *v > 0 }))]",
    "# [garde (custom (| v : & usize | { if * v > crate :: models :: user :: MAX_NAME { } * v > 0 }))]"
)]
#[case::nested_fn_without_typed_parameters_walked(
    "#[garde(custom(|v: &usize| { fn helper(self) -> usize { MAX_NAME } helper(*v) > 0 }))]",
    "# [garde (custom (| v : & usize | { fn helper (self) -> usize { crate :: models :: user :: MAX_NAME } helper (* v) > 0 }))]"
)]
#[case::block_const_shadows_a_module_const_pattern(
    "#[garde(custom(|v: &usize| { const MAX_NAME: usize = 1; match *v { MAX_NAME => 1, _ => 0 } }))]",
    "# [garde (custom (| v : & usize | { const MAX_NAME : usize = 1 ; match * v { MAX_NAME => 1 , _ => 0 } }))]"
)]
#[case::lowercase_module_const_pattern_rerooted(
    "#[garde(custom(|v: &usize| match *v { max_len => 1, _ => 0 }))]",
    "# [garde (custom (| v : & usize | match * v { crate :: models :: user :: max_len => 1 , _ => 0 }))]"
)]
#[case::const_if_let_pattern_rerooted(
    "#[garde(custom(|v: &usize| if let MAX_NAME = *v { 1 } else { 0 }))]",
    "# [garde (custom (| v : & usize | if let crate :: models :: user :: MAX_NAME = * v { 1 } else { 0 }))]"
)]
#[case::unit_and_tuple_struct_values_rerooted(
    "#[garde(custom(check(Unit, Wire(1))))]",
    "# [garde (custom (check (crate :: models :: user :: Unit , crate :: models :: user :: Wire (1))))]"
)]
#[case::glob_imported_variant_value_rerooted(
    "#[garde(custom(check(Low)))]",
    "# [garde (custom (check (crate :: models :: user :: Kind :: Low)))]"
)]
#[case::glob_imported_variants_in_a_match_rerooted(
    "#[garde(custom(|v: &Kind| match v { Low => 1, High(n) => *n }))]",
    "# [garde (custom (| v : & crate :: models :: user :: Kind | match v { crate :: models :: user :: Kind :: Low => 1 , crate :: models :: user :: Kind :: High (n) => * n }))]"
)]
// Items a block declares are local for the whole block (`helper` is also
// a function of the source module here, and a `use` brings `max` in).
#[case::block_items_are_local(
    "#[garde(custom(|v: &usize| { fn helper(x: usize) -> usize { x } helper(*v) > 0 }))]",
    "# [garde (custom (| v : & usize | { fn helper (x : usize) -> usize { x } helper (* v) > 0 }))]"
)]
#[case::block_struct_and_use_are_local(
    "#[garde(custom(|v: &usize| { struct Hidden(usize); use std::cmp::max; let h = Hidden(*v); max(h.0, 1) > 0 }))]",
    "# [garde (custom (| v : & usize | { struct Hidden (usize) ; use std :: cmp :: max ; let h = Hidden (* v) ; max (h . 0 , 1) > 0 }))]"
)]
#[case::block_struct_shadows_a_path_head(
    "#[garde(custom(|v: &usize| { struct Hidden(usize); Hidden::make(*v) > 0 }))]",
    "# [garde (custom (| v : & usize | { struct Hidden (usize) ; Hidden :: make (* v) > 0 }))]"
)]
#[case::block_declares_every_kind_of_item(
    "#[garde(custom(|v: &usize| { const C: usize = 1; enum E { A } mod m {} static S: usize = 1; trait T {} type Alias = usize; union U { a: u8 } struct Q; impl Q {} use std::cmp::max as biggest; use std::cmp::*; use std::{mem, ptr}; C + S + *v > 0 }))]",
    "# [garde (custom (| v : & usize | { const C : usize = 1 ; enum E { A } mod m { } static S : usize = 1 ; trait T { } type Alias = usize ; union U { a : u8 } struct Q ; impl Q { } use std :: cmp :: max as biggest ; use std :: cmp :: * ; use std :: { mem , ptr } ; C + S + * v > 0 }))]"
)]
#[case::unknown_uppercase_pattern_is_a_binding(
    "#[garde(custom(|v: &usize| match *v { Unknown => 1, _ => 0 }))]",
    "# [garde (custom (| v : & usize | match * v { Unknown => 1 , _ => 0 }))]"
)]
#[case::glob_name_that_is_no_variant_kept(
    "#[garde(custom(check(Missing)))]",
    "# [garde (custom (check (Missing)))]"
)]
#[case::generic_argument_type_rerooted(
    "#[garde(custom(check(Vec::<Hidden>::new())))]",
    "# [garde (custom (check (Vec :: < crate :: models :: user :: Hidden > :: new ())))]"
)]
#[case::matches_guard_walked(
    "#[garde(custom(|v: &Option<usize>| matches!(*v, Some(k) if k < MAX_NAME)))]",
    "# [garde (custom (| v : & Option < usize > | matches ! (* v , Some (k) if k < crate :: models :: user :: MAX_NAME)))]"
)]
#[case::matches_constant_pattern_rerooted(
    "#[garde(custom(|v: &usize| matches!(*v, MAX_NAME)))]",
    "# [garde (custom (| v : & usize | matches ! (* v , crate :: models :: user :: MAX_NAME)))]"
)]
#[case::matches_unparseable_kept(
    "#[garde(custom(|v: &usize| matches!(v)))]",
    "# [garde (custom (| v : & usize | matches ! (v)))]"
)]
#[case::stringify_kept(
    "#[garde(custom(make_check(stringify!(MAX_NAME))))]",
    "# [garde (custom (crate :: util :: make_check (stringify ! (MAX_NAME))))]"
)]
#[case::unparseable_macro_kept(
    "#[garde(custom(make_check(vec![MAX_NAME 1])))]",
    "# [garde (custom (crate :: util :: make_check (vec ! [MAX_NAME 1])))]"
)]
#[case::bad_pattern_kept("#[garde(pattern(,))]", "# [garde (pattern (,))]")]
#[case::bad_list_kept("#[garde(length(min 1))]", "# [garde (length (min 1))]")]
#[case::literal_kept(
    "#[garde(length(max = 5), dive, matches(other))]",
    "# [garde (length (max = 5) , dive , matches (other))]"
)]
fn reroots_custom_and_context(#[case] attr: &str, #[case] expected: &str) {
    let (_dir, _guard) = garde_crate();
    let attr = syn::parse_str::<syn::DeriveInput>(&format!("{attr} struct S;"))
        .unwrap()
        .attrs
        .remove(0);
    let module = ["crate", "models", "user"].map(String::from);
    let rerooted = reroot_garde_attr(&attr, (&module, &[]));
    assert_eq!(quote!(#rerooted).to_string(), expected);
}

/// SM2-2-M1: `custom(check_name)` names the private `check_name` of
/// `crate::models::user`: a DTO emitted in another module is refused (its
/// `impl Validate` would be E0603), one in the source module is not. A
/// `pub(crate)` item, an unknown name and a closure are never refused.
#[rstest]
#[case::private_fn_elsewhere(
    "#[garde(custom(check_name))]",
    Some("crate::routes"),
    Some("check_name")
)]
#[case::private_fn_same_module("#[garde(custom(check_name))]", Some("crate::models::user"), None)]
#[case::pub_crate_fn_elsewhere("#[garde(custom(crate_check))]", Some("crate::routes"), None)]
#[case::private_static_pattern(
    "#[garde(pattern(EMAIL_RE))]",
    Some("crate::routes"),
    Some("EMAIL_RE")
)]
#[case::private_struct_context("#[garde(context(Hidden))]", Some("crate::routes"), Some("Hidden"))]
#[case::private_path_in_macro(
    r#"#[garde(custom(make_check(format!("{}", EMAIL_RE))))]"#,
    Some("crate::routes"),
    Some("EMAIL_RE")
)]
#[case::public_const_elsewhere("#[garde(length(max = MAX_NAME))]", Some("crate::routes"), None)]
#[case::unknown_kept("#[garde(custom(std_fn))]", Some("crate::routes"), None)]
#[case::closure_kept("#[garde(custom(|v: &str, _| Ok(())))]", Some("crate::routes"), None)]
#[case::unknown_call_site("#[garde(custom(check_name))]", None, None)]
fn refuses_private_garde_paths(
    #[case] attr: &str,
    #[case] call_site: Option<&str>,
    #[case] refused: Option<&str>,
) {
    let (_dir, _guard) = garde_crate();
    let attrs = syn::parse_str::<syn::DeriveInput>(&format!("{attr} struct S;"))
        .unwrap()
        .attrs;
    let module = ["crate", "models", "user"].map(String::from);
    let call_site: Option<Vec<String>> =
        call_site.map(|site| site.split("::").map(String::from).collect());
    let error = unreadable_garde_path(&attrs, (&module, &[]), call_site.as_deref(), true);
    assert_eq!(
        error.map(|error| error.to_string()),
        refused.map(|name| format!(
            "garde path `{name}` names an item private to its module: make it `pub(crate)`, or declare the DTO in that module"
        ))
    );
}

/// A `cfg_attr` garde rule counts only when `conditional` (the container
/// emits no `cfg_attr` garde item) and its predicate is not statically false.
#[rstest]
#[case::plain_only(false, false)]
#[case::conditional_refused(true, true)]
fn cfg_attr_garde_path_follows_the_conditional_flag(
    #[case] conditional: bool,
    #[case] refused: bool,
) {
    let (_dir, _guard) = garde_crate();
    let attrs = syn::parse_str::<syn::DeriveInput>(
        "#[cfg_attr(unix, garde(custom(check_name)))] struct S;",
    )
    .unwrap()
    .attrs;
    let module = ["crate", "models", "user"].map(String::from);
    let call_site = ["crate", "routes"].map(String::from);
    let error = unreadable_garde_path(&attrs, (&module, &[]), Some(&call_site), conditional);
    assert_eq!(error.is_some(), refused);
}
