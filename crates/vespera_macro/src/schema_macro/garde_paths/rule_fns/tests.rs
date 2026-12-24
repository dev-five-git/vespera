//! Which `custom(..)` rules get a hidden function, under which name and with
//! which signature, and that `#[derive(Schema)]` and `schema_type!` read the
//! same answer off one struct.

use proc_macro2::Group;
use rstest::rstest;

use super::*;

/// The struct `text` declares.
pub(super) fn item(text: &str) -> syn::ItemStruct {
    syn::parse_str(text).unwrap()
}

/// What the derive writes for `text`: `vis fn name(value, context)` per rule.
fn written(text: &str) -> Vec<String> {
    let item = item(text);
    rule_fns(&item.attrs, &item.fields)
        .iter()
        .map(|rule| {
            let RuleFn {
                name,
                vis,
                value,
                context,
                ..
            } = rule;
            format!("{vis} fn {name}({value}, {context})")
        })
        .collect()
}

/// The names of the functions the derive writes for `text`.
pub(super) fn names(text: &str) -> Vec<String> {
    let item = item(text);
    let rules = rule_fns(&item.attrs, &item.fields);
    rules.into_iter().map(|rule| rule.name).collect()
}

/// A struct with the one field `n: usize` carrying `attrs`, beside the
/// checked field `other` and the skipped field `skipped`.
pub(super) fn with_field(attrs: &str) -> String {
    format!(
        "struct S {{ {attrs} pub n: usize, #[garde(range(max = 5))] pub other: usize, #[garde(skip)] pub skipped: usize }}"
    )
}

/// The struct every shape of rule sits on: the derive and `schema_type!` are
/// fed this one text below.
const SHAPES: &str = r#"
#[derive(Clone, ::vespera::Schema, garde::Validate)]
#[garde(context(Limits as limits))]
pub struct Shapes<'a, T: Clone, const N: usize> {
    #[garde(custom(|v: &usize, c: &Limits| check(*v, c.max)))]
    pub annotated: usize,
    #[garde(custom(|v, _| check(*v, MAX)), length(max = MAX), custom(check_path))]
    #[garde(custom(checks::at_most(N)))]
    pub(crate) several: usize,
    #[garde(custom(|v: &usize, _: &Limits| check(*v, limits.max)), custom(|_, _| Ok(())))]
    pub reads_the_context: usize,
    #[garde(custom(|v: &usize, _: &Limits| check(*v, *annotated)))]
    pub(super) reads_a_field: usize,
    #[garde(inner(custom(|v: &T, _: &Limits| one(v)), custom(|v, _| one(v))), custom(|v: &Vec<T>, _| all(v)))]
    items: Vec<T>,
    #[garde(if(cond = N > 1, custom(|v: &&str, _: &Limits| named(v))), inner(inner(custom(|v: &char, _: &Limits| letter(v)))))]
    pub r#type: &'a str,
    #[cfg_attr(feature = "strict", garde(custom(strict)))]
    #[garde(custom(|v: &usize, _: &Limits| check(*v, 1)))]
    pub conditional: usize,
    #[garde(skip)]
    pub skipped: usize,
}
"#;

/// The derive and `schema_type!` name the same rules: what one writes a
/// function for, the other marks, under the same name, whatever the rules
/// around it look like.
#[test]
fn the_derive_and_schema_type_agree_on_one_struct() {
    let source = item(SHAPES);
    let fns = rule_fns(&source.attrs, &source.fields);
    let written: Vec<String> = fns.iter().map(|rule| rule.name.clone()).collect();

    let mut marked = source.clone();
    assert!(mark_rule_fns(&mut marked, SHAPES, &[], &[], &|_| {
        Take::Named
    }));
    let attrs = marked.fields.iter().flat_map(|field| &field.attrs);
    let text = attrs
        .map(|attr| quote!(#attr).to_string())
        .collect::<Vec<_>>()
        .join("\n");
    let markers: Vec<String> = text
        .split('"')
        .filter(|part| part.starts_with(PREFIX))
        .map(String::from)
        .collect();
    assert_eq!(written, markers);

    // A derive that already ran recorded its functions: only those are named.
    let recorded = [written[0].clone(), "__vespera_garde_gone_0".to_string()];
    let mut partly = source.clone();
    assert!(mark_rule_fns(&mut partly, SHAPES, &recorded, &[], &|_| {
        Take::Named
    }));
    let attrs = partly.fields.iter().flat_map(|field| &field.attrs);
    let text: String = attrs.map(|attr| quote!(#attr).to_string()).collect();
    assert_eq!(text.matches(PREFIX).count(), 1, "{text}");

    // A field the caller refuses keeps its rules.
    let mut none = source.clone();
    assert!(!mark_rule_fns(&mut none, SHAPES, &[], &[], &|_| Take::No));
    assert_eq!(quote!(#none).to_string(), quote!(#source).to_string());

    let source_type: syn::Type = syn::parse_quote!(crate::models::Shapes<'static, User, 3>);
    for field in &mut marked.fields {
        let ident = field.ident.clone().unwrap();
        name_rule_fns(&mut field.attrs, &source_type, &ident);
    }
    let signatures: Vec<String> = fns
        .iter()
        .map(|rule| {
            let RuleFn {
                name,
                vis,
                value,
                context,
                rule,
                ..
            } = rule;
            format!("{vis} fn {name}({value}, {context}) = {rule}")
        })
        .collect();
    let file: syn::File = syn::parse_quote!(#marked);
    insta::assert_snapshot!(
        "rule_fns_of_one_struct",
        format!(
            "{}\n\n{}",
            signatures.join("\n"),
            prettyplease::unparse(&file)
        )
    );
}

/// The signature is garde's call: `&Field` and `&&&Context` (the default
/// context is `()`), whatever the closure annotates; under `inner(..)` the
/// element type of a field that does not show it (`usize` here) is the
/// closure's annotation. The visibility is the field's, `pub(crate)` for a
/// `pub` one.
#[rstest]
#[case::closure("#[garde(custom(|v: &str, _: &()| Ok(())))]", &["pub (crate) fn __vespera_garde_n_0(& usize, & & & ())"])]
#[case::no_annotation("#[garde(custom(|v, _| Ok(())))]", &["pub (crate) fn __vespera_garde_n_0(& usize, & & & ())"])]
#[case::path("#[garde(custom(check))]", &["pub (crate) fn __vespera_garde_n_0(& usize, & & & ())"])]
#[case::call("#[garde(custom(checks::at_most(3)))]", &["pub (crate) fn __vespera_garde_n_0(& usize, & & & ())"])]
#[case::parenthesized("#[garde(custom((|v, _| Ok(()))))]", &["pub (crate) fn __vespera_garde_n_0(& usize, & & & ())"])]
#[case::inner_annotated(
    "#[garde(inner(custom(|v: &u8, _| Ok(()))))]",
    &["pub (crate) fn __vespera_garde_n_0(& u8, & & & ())"]
)]
// The element's type is known to garde's `Inner` impls alone.
#[case::inner_without_annotation("#[garde(inner(custom(|v, _| Ok(()))))]", &[])]
#[case::inner_path("#[garde(inner(custom(check)))]", &[])]
#[case::inner_inferred("#[garde(inner(custom(|v: &Vec<_>, _| Ok(()))))]", &[])]
#[case::inner_impl_trait("#[garde(inner(custom(|v: &dyn Fn(impl Sized), _| Ok(()))))]", &[])]
// The annotation names a lifetime no function signature declares.
#[case::inner_higher_ranked("#[garde(inner(custom(for<'x> |v: &'x u8, _: &()| Ok(()))))]", &[])]
#[case::higher_ranked_at_the_top(
    "#[garde(custom(for<'x> |v: &'x usize, _: &()| Ok(())))]",
    &["pub (crate) fn __vespera_garde_n_0(& usize, & & & ())"]
)]
// garde calls a rule with two arguments.
#[case::one_parameter("#[garde(custom(|v| Ok(())))]", &[])]
#[case::not_an_expression("#[garde(custom(let))]", &[])]
// Every `custom` is counted, a function for it or not.
#[case::numbered_in_order(
    "#[garde(custom(|v| Ok(())), inner(custom(a), custom(|v: &u8, _| Ok(()))))] #[garde(if(cond = true, custom(b)), custom(c))]",
    &[
        "pub (crate) fn __vespera_garde_n_2(& u8, & & & ())",
        "pub (crate) fn __vespera_garde_n_3(& usize, & & & ())",
        "pub (crate) fn __vespera_garde_n_4(& usize, & & & ())",
    ]
)]
// The numbering under a `cfg_attr` depends on the build.
#[case::conditional("#[cfg_attr(test, garde(custom(a)))] #[garde(custom(b))]", &[])]
// Read off the tokens, so a `cfg_attr` that does not parse counts too.
#[case::conditional_unparsable("#[cfg_attr(garde)] #[garde(custom(b))]", &[])]
#[case::not_a_list("#[garde] #[garde(custom(b))]", &[])]
#[case::not_rules("#[garde(= 1)] #[garde(custom(b))]", &[])]
#[case::nested_not_rules("#[garde(inner(= 1), custom(b))]", &[])]
#[case::no_custom("#[garde(length(max = 3), custom)]", &[])]
fn signatures(#[case] attrs: &str, #[case] expected: &[&str]) {
    assert_eq!(written(&with_field(attrs)), expected);
}

/// Under `inner(..)` garde hands a rule the elements of the types it
/// implements `Inner` for, which the field's type shows: a path and an
/// unannotated closure have a function there too, and an annotation is not
/// asked. Any other type leaves it to the annotation.
#[rstest]
#[case::vec("Vec<String>", "inner(custom(check))", Some("& String"))]
#[case::option("Option<Vec<u8>>", "inner(custom(check))", Some("& Vec < u8 >"))]
#[case::twice(
    "Option<Vec<u8>>",
    "inner(inner(custom(|v, _| check(*v, 1))))",
    Some("& u8")
)]
#[case::array("[u8; N]", "inner(custom(check))", Some("& u8"))]
#[case::slice("&'static [(u8, u8)]", "inner(custom(check))", Some("& (u8 , u8)"))]
#[case::boxed_slice("Box<[u8]>", "inner(custom(check))", Some("& u8"))]
#[case::full_path(
    "std::option::Option<::alloc::vec::Vec<u8>>",
    "inner(inner(custom(check)))",
    Some("& u8")
)]
#[case::the_annotation_is_another(
    "Vec<String>",
    "inner(custom(|v: &str, _| ok(v)))",
    Some("& String")
)]
#[case::a_parameter("Vec<T>", "inner(custom(|v: &T, _| ok(v)))", Some("& T"))]
#[case::parenthesized(
    "(Vec<(u8)>)",
    "inner(inner(custom(|v: &u16, _| ok(v))))",
    Some("& u16")
)]
#[case::beyond_the_elements("Vec<u8>", "inner(inner(custom(check)))", None)]
#[case::a_reference_to_a_list("&'static Vec<u8>", "inner(custom(check))", None)]
#[case::boxed("Box<u8>", "inner(custom(check))", None)]
#[case::an_alias("Tags", "inner(custom(check))", None)]
#[case::an_alias_annotated("Tags", "inner(custom(|v: &Tag, _| ok(v)))", Some("& Tag"))]
#[case::another_list("heapless::Vec<u8>", "inner(custom(check))", None)]
#[case::two_arguments("Vec<u8, Global>", "inner(custom(check))", None)]
#[case::a_constant_argument("Vec<3>", "inner(custom(check))", None)]
#[case::a_map("BTreeMap<u8, u8>", "inner(custom(check))", None)]
#[case::projected("<S as List>::Vec<u8>", "inner(custom(check))", None)]
#[case::a_tuple("(u8, u8)", "inner(custom(check))", None)]
fn the_elements_a_type_shows(#[case] ty: &str, #[case] rule: &str, #[case] element: Option<&str>) {
    let text = format!("struct S {{ #[garde({rule})] n: {ty} }}");
    let expected = element.map(|ty| format!(" fn __vespera_garde_n_0({ty}, & & & ())"));
    assert_eq!(written(&text), Vec::from_iter(expected));
}

/// A type a `macro_rules!` macro was handed is a group without delimiters.
#[test]
fn the_elements_of_a_macro_fragment() {
    let group = |tokens: TokenStream| Group::new(Delimiter::None, tokens);
    let element = group(quote!(u8));
    let list = group(quote!(Vec<#element>));
    let field: syn::Field = syn::parse_quote!(#[garde(inner(custom(check)))] n: #list);
    let bound = Bound::of(&[], &syn::Fields::Unit).unwrap();
    let (fns, _) = walk_field(&field, &bound, &|_| true, false).unwrap();
    assert_eq!(fns[0].value.to_string(), "& u8");
}

/// A rule that reads what garde binds around it (a field garde destructures
/// `self` into, the context, `self`, garde's own locals) gets no function: a
/// function has none of them. A name the rule binds itself is its own.
#[rstest]
#[case::a_field("|v, _| check(*v, *other)", false)]
#[case::the_field_itself("|v, _| check(*v, *n)", false)]
#[case::a_skipped_field("|v, _| check(*v, skipped)", false)]
#[case::self_value("|v, _| check(*v, self.other)", false)]
#[case::the_default_context("|v, _| check(*v, __garde_user_ctx)", false)]
#[case::a_garde_local("|v, _| check(*v, __garde_binding)", false)]
#[case::not_a_closure("other", false)]
#[case::a_call_argument("at_most(other)", false)]
#[case::a_shorthand_field("|v, _| Pair { other, v }.check()", false)]
// A field access, a method, a path and a type are no reads.
#[case::member("|v, _| v.other.n()", true)]
#[case::path("|v: &n::other, _| other::n(n::other)", true)]
#[case::struct_field("|v, _| Pair { other: 1, n: *v }.check()", true)]
#[case::qualified("|v, _| <other>::n(v)", true)]
// What the rule binds shadows the field: a parameter in the body, a `let`
// to the end of its block, a `for` pattern in its body.
#[case::parameter("|n, other| check(*n, other)", true)]
#[case::parameter_pattern("|&n, (other, _): &(u8, u8)| check(n, other)", true)]
#[case::inner_parameter("|v, _| v.iter().all(|other| *other < 5)", true)]
#[case::after_the_inner_closure("|v, _| v.iter().all(|other| true) && *other < 5", false)]
#[case::let_binding("|v, _| { let other = 3; check(*v, other) }", true)]
#[case::let_initializer("|v, _| { let other = *other; check(*v, other) }", false)]
#[case::let_ends_with_its_block("|v, _| { { let other = 3; } check(*v, *other) }", false)]
#[case::for_pattern("|v, _| { for other in 0..3 { check(*v, other); } Ok(()) }", true)]
#[case::for_iterated("|v, _| { for k in 0..*other { check(*v, k); } Ok(()) }", false)]
#[case::after_the_loop("|v, _| { for other in 0..3 {} check(*v, *other) }", false)]
// A pattern that may be refuted may name a constant instead.
#[case::match_arm("|v, _| match *v { other => check(other, 3) }", false)]
#[case::match_arm_other_name("|v, _| match *v { k if k > 2 => check(k, 3), _ => Ok(()) }", true)]
#[case::if_let(
    "|v, _| if let Some(other) = v.checked_sub(1) { Ok(()) } else { Ok(()) }",
    false
)]
#[case::if_let_scrutinee(
    "|v, _| if let Some(k) = other.checked_sub(1) { Ok(()) } else { Ok(()) }",
    false
)]
#[case::let_else(
    "|v, _| { let Some(other) = v.checked_sub(1) else { return Ok(()) }; Ok(()) }",
    false
)]
#[case::let_else_diverging(
    "|v, _| { let Some(k) = v.checked_sub(1) else { return check(*v, *other) }; Ok(()) }",
    false
)]
#[case::let_without_initializer("|v, _| { let other; other = 3; check(*v, other) }", true)]
// A macro's tokens are read whole, its string literals too.
#[case::macro_argument("|v, _| check(*v, vec![other].len())", false)]
#[case::macro_capture(r#"|v, _| { println!("{other}"); Ok(()) }"#, false)]
#[case::macro_shadowed(r#"|v, other| { println!("{other} {}", other); Ok(()) }"#, true)]
#[case::macro_other_names(r#"|v, _| { println!("{v} {}", MAX); Ok(()) }"#, true)]
#[case::statement_macro("|v, _| { assert!(*v < *other); Ok(()) }", false)]
// An item sees no local; a `macro_rules!` body is expanded in place.
#[case::item(
    "|v, _| { fn other(n: usize) -> usize { n } const K: usize = { let other = 1; other }; check(*v, K) }",
    true
)]
#[case::item_macro(
    "|v, _| { macro_rules! read { () => { *other } } check(*v, read!()) }",
    false
)]
#[case::item_macro_other_names(
    "|v, _| { macro_rules! read { () => { 3 } } check(*v, read!()) }",
    true
)]
// Tokens syn keeps unparsed are read like a macro's.
#[case::verbatim("|v, _| check(*v, become other())", false)]
fn rules_reading_what_garde_binds(#[case] rule: &str, #[case] has_fn: bool) {
    let names = names(&with_field(&format!("#[garde(custom({rule}))]")));
    assert_eq!(names == ["__vespera_garde_n_0"], has_fn, "{names:?}");
    assert!(names.len() <= 1);
}

/// The context of `context(Ctx as ctx)` is the second parameter's type and a
/// bound name; one the text does not show (a `cfg_attr`, a list that does
/// not parse) leaves no function.
#[rstest]
#[case::named("#[garde(context(Ctx as ctx))]", "|v, c| c.check(v)", &[" fn __vespera_garde_n_0(& usize, & & & Ctx)"])]
#[case::named_and_read("#[garde(context(Ctx as ctx))]", "|v, _| ctx.check(v)", &[])]
#[case::unnamed("#[garde(context(crate::Ctx<'static>), allow_unvalidated)]", "|v, ctx| ctx.check(v)", &[" fn __vespera_garde_n_0(& usize, & & & crate :: Ctx < 'static >)"])]
#[case::the_last_one("#[garde(context(A as a))] #[garde(context(B as b))]", "|v, _| a.check(v)", &[])]
#[case::conditional("#[cfg_attr(test, garde(context(Ctx)))]", "check", &[])]
#[case::not_a_list("#[garde]", "check", &[])]
#[case::not_a_type("#[garde(context(1 +))]", "check", &[])]
#[case::opted_out("#[schema(name = \"S\", __no_rule_fns)]", "check", &[])]
#[case::other_schema_keys("#[schema(name = \"S\")] #[schema] #[doc = \"__no_rule_fns\"]", "check", &[" fn __vespera_garde_n_0(& usize, & & & ())"])]
fn container(#[case] attrs: &str, #[case] rule: &str, #[case] expected: &[&str]) {
    let text = format!("{attrs} struct S {{ #[garde(custom({rule}))] n: usize }}");
    assert_eq!(written(&text), expected);
}

/// The function is as visible as its field (`pub(crate)` for `pub`), and
/// named after the field without its `r#`.
#[rstest]
#[case::public("pub", "pub (crate) fn __vespera_garde_n_0(& usize, & & & ())")]
#[case::crate_visible("pub(crate)", "pub (crate) fn __vespera_garde_n_0(& usize, & & & ())")]
#[case::restricted(
    "pub(in crate::models)",
    "pub (in crate :: models) fn __vespera_garde_n_0(& usize, & & & ())"
)]
#[case::private("", " fn __vespera_garde_n_0(& usize, & & & ())")]
fn visibility(#[case] vis: &str, #[case] expected: &str) {
    let text = format!("struct S {{ #[garde(custom(check))] {vis} n: usize }}");
    assert_eq!(written(&text), [expected]);
}

#[test]
fn names_follow_the_field() {
    let text =
        "struct S { #[garde(custom(a), custom(b))] r#type: u8, #[garde(custom(c))] type_0: u8 }";
    assert_eq!(
        names(text),
        [
            "__vespera_garde_type_0",
            "__vespera_garde_type_1",
            "__vespera_garde_type_0_0"
        ]
    );
    assert_eq!(
        rule_fn_name(&syn::parse_quote!(r#fn), 7),
        "__vespera_garde_fn_7"
    );
    // A tuple struct has no field name (and `schema_type!` no use for one).
    assert_eq!(names("struct S(#[garde(custom(a))] u8);"), [""; 0]);
}

/// The cheap gate: a `custom` in a `#[garde(..)]`, or in one a `cfg_attr`
/// may add.
#[rstest]
#[case::custom("#[garde(length(max = 3), inner(custom(check)))]", true)]
#[case::conditional("#[cfg_attr(test, garde(custom(check)))]", true)]
#[case::other_rules("#[garde(length(max = 3))] #[serde(custom)]", false)]
#[case::conditional_other(
    "#[cfg_attr(test, serde(custom))] #[cfg_attr(test, garde(skip))]",
    false
)]
#[case::not_lists("#[garde] #[cfg_attr]", false)]
fn custom_rule_gate(#[case] attrs: &str, #[case] expected: bool) {
    let item = item(&with_field(attrs));
    assert_eq!(has_custom_rule(&item.fields), expected);
}

/// A crate whose `crate::models` is `models`.
pub(super) fn crate_with(
    models: &str,
) -> (tempfile::TempDir, crate::env_access::test_env::EnvGuard) {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod models; pub mod prelude;").unwrap();
    std::fs::write(src.join("prelude.rs"), "pub use vespera::Schema;").unwrap();
    std::fs::write(src.join("models.rs"), models).unwrap();
    let guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    super::super::super::file_cache::bump_epoch();
    (dir, guard)
}

/// A struct read from its file has functions when the text shows an
/// unconditional derive of vespera's `Schema`. Anything else (another
/// `Schema`, one that reaches the module through a glob or a re-export, one
/// under a `cfg_attr`) copies the rule: a function that does not exist would
/// be E0599 in the DTO.
#[rstest]
#[case::qualified("", "#[derive(Clone, vespera::Schema)]", true)]
#[case::rooted("", "#[derive(::vespera::Schema)]", true)]
#[case::imported("use vespera::Schema;", "#[derive(Schema)]", true)]
#[case::imported_rooted(
    "use ::vespera::{Schema, Validated};",
    "#[derive(Clone)] #[derive(Schema)]",
    true
)]
#[case::renamed("use vespera::Schema as Described;", "#[derive(Described)]", true)]
#[case::not_imported("", "#[derive(Schema)]", false)]
#[case::another_crate("use utoipa::Schema;", "#[derive(Schema)]", false)]
#[case::another_path("", "#[derive(utoipa::Schema, ::vespera::Multipart)]", false)]
#[case::a_module_of_that_name(
    "mod vespera { pub use utoipa::ToSchema as Schema; }",
    "#[derive(vespera::Schema)]",
    false
)]
#[case::through_a_glob("use vespera::*;", "#[derive(Schema)]", false)]
#[case::through_a_re_export("use crate::prelude::Schema;", "#[derive(Schema)]", false)]
#[case::conditional("", "#[cfg_attr(feature = \"docs\", derive(vespera::Schema))]", false)]
#[case::no_derive("", "#[derive(garde::Validate)]", false)]
#[case::not_paths("", "#[derive(1 + 1)] #[derive]", false)]
#[case::opted_out("", "#[derive(vespera::Schema)] #[schema(__no_rule_fns)]", false)]
fn a_struct_of_a_file_is_asked_for_its_derive(
    #[case] imports: &str,
    #[case] derive: &str,
    #[case] expected: bool,
) {
    let (_dir, _guard) = crate_with(imports);
    let module = ["crate", "models"].map(String::from);
    let text = format!("{derive} struct S {{ #[garde(custom(check))] n: usize }}");
    let mut item = item(&text);
    assert_eq!(
        mark_rule_fns(&mut item, &text, &[], &module, &|_| Take::Named),
        expected
    );
}

/// No rule, no context the text shows, or no function for any rule: nothing
/// is marked and the struct is left as it was.
#[rstest]
#[case::no_custom_rule(
    "#[derive(::vespera::Schema)] struct S { #[garde(length(max = 3))] n: String }"
)]
#[case::conditional_context(
    "#[derive(::vespera::Schema)] #[cfg_attr(test, garde(context(Ctx)))] struct S { #[garde(custom(check))] n: u8 }"
)]
#[case::rule_reads_a_field(
    "#[derive(::vespera::Schema)] struct S { #[garde(custom(|v, _| check(v, m)))] n: u8, #[garde(skip)] m: u8 }"
)]
fn nothing_to_mark(#[case] text: &str) {
    let mut marked = item(text);
    assert!(!mark_rule_fns(&mut marked, text, &[], &[], &|_| {
        Take::Named
    }));
    assert_eq!(quote!(#marked).to_string(), {
        let item = item(text);
        quote!(#item).to_string()
    });
}

/// Markers become paths wherever a rule stands: in the list, under an
/// `inner(..)` or an `if(..)`. What stands anywhere else is the user's.
#[test]
fn markers_are_named_as_functions_of_the_source() {
    let item = item(
        r#"struct S {
            #[garde(custom("__vespera_garde_n_0"), inner(custom("__vespera_garde_n_1"), length(max = 3)))]
            #[garde(if(cond = custom("__vespera_garde_n_2"), custom("__vespera_garde_n_3")))]
            #[garde(custom("other"), custom["__vespera_garde_n_4"], pattern("__vespera_garde_n_5"), custom(a, "b"))]
            #[garde(custom({ use limits::MAX; ("__vespera_garde_n_6") }), custom(b"__vespera_garde_n_7"))]
            #[doc = "__vespera_garde_n_8"]
            #[other(custom("__vespera_garde_n_9"))]
            #[garde]
            n: usize,
        }"#,
    );
    let mut attrs = item.fields.iter().next().unwrap().attrs.clone();
    let (source, n): (syn::Type, syn::Ident) =
        (syn::parse_quote!(Page<User>), syn::parse_quote!(n));
    name_rule_fns(&mut attrs, &source, &n);
    let named: Vec<String> = attrs.iter().map(|attr| quote!(#attr).to_string()).collect();
    assert_eq!(
        named,
        [
            "# [garde (custom (< Page < User > > :: __vespera_garde_n_0) , inner (custom (< Page < User > > :: __vespera_garde_n_1) , length (max = 3)))]",
            "# [garde (if (cond = custom (\"__vespera_garde_n_2\") , custom (< Page < User > > :: __vespera_garde_n_3)))]",
            "# [garde (custom (\"other\") , custom [\"__vespera_garde_n_4\"] , pattern (\"__vespera_garde_n_5\") , custom (a , \"b\"))]",
            "# [garde (custom ({ use limits :: MAX ; (\"__vespera_garde_n_6\") }) , custom (b\"__vespera_garde_n_7\"))]",
            "# [doc = \"__vespera_garde_n_8\"]",
            "# [other (custom (\"__vespera_garde_n_9\"))]",
            "# [garde]",
        ]
    );
}

#[test]
fn the_opt_out_attribute() {
    assert_eq!(no_rule_fns().to_string(), "# [schema (__no_rule_fns)]");
}
