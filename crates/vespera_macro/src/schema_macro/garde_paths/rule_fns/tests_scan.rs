//! What a rule may not take from the function garde pastes it into, the
//! names a macro reads out of a string, and the token scans that answer
//! without a parse: each of them must answer what the parse answers.

use proc_macro2::Group;
use rstest::rstest;

use super::tests::{crate_with, item, names, with_field};
use super::tests_round10::value;
use super::*;

/// What only the function garde pastes a rule into gives it. A `return`
/// outside a closure leaves garde's `validate_into`, which returns `()`
/// (E0069 in a function returning `garde::Result`); `Self::Context` is the
/// associated type of garde's impl (E0223 in an inherent impl). Both
/// compiled before the functions existed.
#[rstest]
#[case::return_in_the_closure("|v, _| { if *v > 3 { return Ok(()); } check(*v, 1) }", true)]
#[case::return_in_a_parsed_closure("(|v, _| { if *v > 3 { return Ok(()); } check(*v, 1) })", true)]
#[case::return_before_the_closure("{ if MAX == 0 { return; } |v, _| check(*v, 1) }", false)]
#[case::return_in_a_macro("{ skip!(return); check }", false)]
#[case::return_in_a_macro_of_the_closure("(|v, _| { bail!(return Ok(())); })", true)]
#[case::return_in_a_nested_function("{ fn early() { return; } check }", true)]
#[case::own_context("|v, c: &&&Self::Context| c.check(v)", false)]
#[case::own_context_value("(|v, _| check(*v, Self::Context::MAX))", false)]
#[case::own_context_in_a_macro("|v, _| { assert!(size_of::<Self::Context>() > 0); Ok(()) }", false)]
#[case::qualified_context("|v, c: &&&<Self as garde::Validate>::Context| c.check(v)", true)]
#[case::a_type_named_context("|v, c: &&&Context| c.check(v)", true)]
#[case::a_module_named_context("|v, _| Context::check(v)", true)]
fn rules_reading_the_function_around_them(#[case] rule: &str, #[case] has_fn: bool) {
    let names = names(&with_field(&format!("#[garde(custom({rule}))]")));
    assert_eq!(names == ["__vespera_garde_n_0"], has_fn, "{rule}");
}

/// A macro reads a name out of a string as a whole word (`{other}`,
/// `{:other$}`), in the string's value (`\u{6f}` is `o`). A word that only
/// holds the name (`another`) is no read: a message naming a field with a
/// short name used to cost its rule the function.
#[rstest]
#[case::capture(r#"|v, _| { println!("{other}"); Ok(()) }"#, false)]
#[case::width(r#"|v, _| { println!("{:other$}", v); Ok(()) }"#, false)]
#[case::escaped(r#"|v, _| { println!("{\u{6f}ther}"); Ok(()) }"#, false)]
#[case::raw(r##"|v, _| { println!(r#"{other}"#); Ok(()) }"##, false)]
#[case::a_garde_local(r#"|v, _| { println!("{__garde_binding}"); Ok(()) }"#, false)]
#[case::inside_a_word(r#"|v, _| { println!("another {v} mother_in_law"); Ok(()) }"#, true)]
#[case::an_escape_that_spells_none(r#"|v, _| { println!("\t{v}\n"); Ok(()) }"#, true)]
#[case::a_byte_string(r#"|v, _| { check!(b"other", 'n', 3); Ok(()) }"#, false)]
#[case::outside_a_macro(r#"|v, _| Err(garde::Error::new("other is not n"))"#, true)]
#[case::negation_is_no_macro(
    r#"|v, _| if !v.is_empty() { Ok(()) } else { Err(garde::Error::new("other")) }"#,
    true
)]
fn names_in_literals(#[case] rule: &str, #[case] has_fn: bool) {
    let text = format!("struct S {{ #[garde(custom({rule}))] n: String, other: u8 }}");
    assert_eq!(names(&text) == ["__vespera_garde_n_0"], has_fn, "{rule}");
}

/// Where the scan answers without parsing, the parse answers the same: the
/// scan only ever skips work. Everything else is left to the parse.
#[rstest]
// Answered by the scan.
#[case::closure("|v, _| check(*v, 1)", true)]
#[case::annotated("|v: &usize, _: &()| check(*v, 1)", true)]
#[case::moved("move |v, _| check(*v, MAX)", true)]
#[case::trailing_comma("|v, _,| check(*v, 1)", true)]
#[case::generic_arguments("|v: &HashMap<String, Vec<u8>>, _: &()| check(v.len(), 1)", true)]
#[case::nested_generics("|v: &Vec<Vec<u8>>, _| check(v.len(), 1)", true)]
#[case::function_type("|v: &Box<dyn Fn(u8, u8) -> Option<u8>>, _: &()| check(1, 1)", true)]
#[case::tuple_patterns("|&v, (a, b): &(u8, u8)| check(v, a + b)", true)]
#[case::return_type("|v: &usize, _: &()| -> garde::Result { check(*v, 1) }", true)]
#[case::a_macro("|v, _| { assert!(*v < 3); Ok(()) }", true)]
#[case::a_literal(r#"|v, _| Err(garde::Error::new("other"))"#, true)]
// Left to the parse.
#[case::no_parameter("|| check(1, 1)", false)]
#[case::one_parameter("|v| check(*v, 1)", false)]
#[case::three_parameters("|v, _, _| check(*v, 1)", false)]
#[case::unclosed("|v, _", false)]
#[case::an_angle_too_many("|v: Vec<u8>>, _| check(1, 1)", false)]
#[case::no_body("|v, _|", false)]
#[case::a_path("check", false)]
#[case::a_call("checks::at_most(3)", false)]
#[case::parenthesized("(|v, _| check(*v, 1))", false)]
#[case::higher_ranked("for<'x> |v: &'x usize, _: &()| check(*v, 1)", false)]
#[case::a_turbofish("|v, _| check::<usize, usize>(*v, 1)", false)]
#[case::a_second_argument("|v, _| check(*v, 1), MAX", false)]
#[case::a_statement("|v, _| check(*v, 1);", false)]
#[case::only_move("move", false)]
#[case::empty("", false)]
#[case::a_bound_name("|v, _| check(*v, *other)", false)]
#[case::a_field_named_like_one("|v, _| v.other.len()", false)]
#[case::a_bound_name_in_a_parameter("|v, other| check(*v, *other)", false)]
#[case::a_bound_name_in_a_group("|v, _| check(*v, [other])", false)]
#[case::a_lifetime_named_like_one("|v: &'other usize, _| check(*v, 1)", false)]
#[case::the_context_type("|v, c: &&&Self::Context| check(*v, 1)", false)]
#[case::a_macro_and_a_name(r#"|v, _| { println!("{other}"); Ok(()) }"#, false)]
#[case::a_macro_and_an_escape(r#"|v, _| { println!("\u{6f}ther"); Ok(()) }"#, false)]
fn the_scan_answers_what_the_parse_answers(#[case] rule: &str, #[case] scanned: bool) {
    let item = item(&with_field(""));
    let bound = Bound::of(&item.attrs, &item.fields).unwrap();
    let args: TokenStream = rule.parse().unwrap();
    assert_eq!(plain_closure(&args, &bound), scanned, "{rule}");
    if scanned {
        let ty: syn::Type = syn::parse_quote!(usize);
        let value = value(&args, &ty, &bound);
        assert_eq!(value.as_deref(), Some("& usize"), "{rule}");
    }
}

/// A list of `name` / `name(..)` rules is read off its token trees, and the
/// result is the parser's; any other list is the parser's by construction.
#[rstest]
#[case::empty("", Some(""))]
#[case::bare("skip", Some("skip"))]
#[case::lists(
    "length(max = 3), custom(|v, _| Ok(())), inner(ascii),",
    Some("length custom inner")
)]
#[case::keywords("if(cond = true, ascii), r#type, _", Some("if r#type _"))]
#[case::a_value("ascii, cond = a < b, custom(check)", Some("ascii cond custom"))]
#[case::a_value_with_commas("cond = |a, b| a, ascii", Some("cond ascii"))]
#[case::no_name("= 1", None)]
#[case::no_comma("custom(a) custom(b)", None)]
#[case::two_commas("ascii,, alphanumeric", None)]
#[case::brackets("custom[a]", None)]
#[case::a_path("garde::ascii", None)]
fn rule_lists(#[case] list: &str, #[case] expected: Option<&str>) {
    let names = |rules: Vec<Rule>| -> String {
        let names: Vec<String> = rules.iter().map(Rule::name).collect();
        names.join(" ")
    };
    let tokens: TokenStream = list.parse().unwrap();
    let parsed = syn::parse::Parser::parse2(Rules::parse_terminated, tokens.clone()).ok();
    let parsed = parsed.map(|rules| names(rules.into_iter().collect()));
    assert_eq!(list_rules(tokens).map(names), parsed, "{list}");
    assert_eq!(parsed.as_deref(), expected, "{list}");
}

/// A group without delimiters (a `macro_rules!` fragment) is read through,
/// as the parser does.
#[test]
fn a_rule_in_a_transparent_group() {
    let fragment = Group::new(Delimiter::None, quote!(custom(check)));
    let list: TokenStream = quote!(ascii, #fragment);
    let attr: syn::Attribute = syn::parse_quote!(#[garde(#list)]);
    assert!(custom_garde(&attr));
    let rules = list_rules(list).unwrap();
    let names: Vec<String> = rules.iter().map(Rule::name).collect();
    assert_eq!(names, ["ascii", "custom"]);
}

/// The gate looks where a rule stands (the list, an `inner(..)`, an
/// `if(..)`), not into a rule's arguments.
#[rstest]
#[case::top_level("#[garde(ascii, custom(check))]", true)]
#[case::inner("#[garde(inner(inner(custom(check))))]", true)]
#[case::conditional_rule("#[garde(if(cond = true, custom(check)))]", true)]
#[case::an_argument("#[garde(length(max = custom))]", false)]
#[case::a_closure_argument("#[garde(pattern(|custom| custom))]", false)]
#[case::after_another_list("#[garde(inner(ascii), length(custom(1)))]", false)]
#[case::another_attribute("#[serde(custom(check))]", false)]
#[case::a_name_value("#[garde = \"custom\"]", false)]
fn custom_rule_positions(#[case] attr: &str, #[case] expected: bool) {
    let item = item(&with_field(attr));
    assert_eq!(has_custom_rule(&item.fields), expected, "{attr}");
    // Where the gate says no, the walk finds no rule either.
    assert!(expected || names(&with_field(attr)).is_empty());
}

/// The derive asks for the functions only: no marked list is built for it.
#[test]
fn the_derive_builds_no_marked_list() {
    let item = item(&with_field(
        "#[garde(custom(check), inner(custom(|v: &u8, _| Ok(()))))]",
    ));
    let bound = Bound::of(&item.attrs, &item.fields).unwrap();
    let field = item.fields.iter().next().unwrap();
    let (taken, lists) = walk_field(field, &bound, &|_| true, false).unwrap();
    assert_eq!(taken.len(), 2);
    assert!(lists.iter().all(TokenStream::is_empty));
    let (marked, lists) = walk_field(field, &bound, &|_| true, true).unwrap();
    assert_eq!(marked.len(), 2);
    assert_eq!(
        lists[0].to_string(),
        r#"custom ("__vespera_garde_n_0") , inner (custom ("__vespera_garde_n_1"))"#
    );
}

/// The marks of a struct read from its file follow the file: the derive's
/// name is resolved in the module's scope, a tracked input, so an edit of
/// the imports (the struct's text unchanged) is seen at the next expansion.
#[test]
fn the_memo_follows_the_source_file() {
    let (dir, _guard) = crate_with("use vespera::Schema;");
    let module = ["crate", "models"].map(String::from);
    let text = "#[derive(Schema)] struct Memo { #[garde(custom(check))] n: usize }";
    let marked = |expected: bool| {
        let mut item = item(text);
        let marked = mark_rule_fns(&mut item, text, &[], &module, &|_| Take::Named);
        assert_eq!(marked, expected);
    };
    marked(true);
    marked(true);
    let models = dir.path().join("src/models.rs");
    for (imports, expected) in [
        ("use utoipa::Schema;", false),
        ("use vespera::Schema;", true),
    ] {
        std::fs::write(&models, imports).unwrap();
        super::super::super::file_cache::bump_epoch();
        marked(expected);
    }
}
