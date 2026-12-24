//! Cycle 2 round 10: the scan held against the parse over a corpus (every
//! rule of the oracle files, and shapes written to break it), what the text
//! of a struct says of its derive, and the closures a forwarding DTO writes.

use std::collections::BTreeSet;

use proc_macro2::Group;
use rstest::rstest;

use super::tests::{item, names, with_field};
use super::*;

/// The arguments of every `custom(..)` in `tokens`, at any depth.
fn custom_rules(tokens: TokenStream, rules: &mut BTreeSet<String>) {
    let mut custom = false;
    for tree in tokens {
        if let TokenTree::Group(group) = &tree {
            if custom && group.delimiter() == Delimiter::Parenthesis {
                rules.insert(group.stream().to_string());
            }
            custom_rules(group.stream(), rules);
        }
        custom = matches!(&tree, TokenTree::Ident(ident) if ident == "custom");
    }
}

/// What the parse answers for the rule `args` on a field of type `ty`.
pub(super) fn value(args: &TokenStream, ty: &syn::Type, bound: &Bound) -> Option<String> {
    parsed(args, Some(ty), bound).map(|(value, _)| value.to_string())
}

/// Every identifier of `tokens`, at any depth.
fn idents(tokens: TokenStream, found: &mut BTreeSet<String>) {
    for tree in tokens {
        match tree {
            TokenTree::Ident(ident) => drop(found.insert(ident.to_string())),
            TokenTree::Group(group) => idents(group.stream(), found),
            _ => {}
        }
    }
}

/// Rules written to break the scan: every way a two-parameter closure can
/// be spelled, and every place a name garde binds (`other`, `n`, `self`,
/// the context) or a `return` can stand in one.
const ADVERSARIAL: &[&str] = &[
    "|&v, _| check(v, 1)",
    "|(a, b), _| check(a, b)",
    "|v: &Vec<u8>, _: &()| check(v.len(), 1)",
    "|v: &HashMap<u8, Vec<Vec<u8>>>, _| check(v.len(), 1)",
    "|v: &Wide<{ 1 << 2 }>, _| check(1, 1)",
    "|v: &dyn Fn(u8) -> Vec<u8>, _: &()| check(1, 1)",
    "|v: <Vec<u8> as IntoIterator>::Item, _| check(1, 1)",
    "|v, _| -> garde::Result { check(*v, 1) }",
    "|v, _| -> garde::Result { check(*v, 1) }.clone()",
    "move |v, _| check(*v, 1)",
    "|v, _| { let later = async { 1 }; check(*v, 1) }",
    "#[inline] |v, _| check(*v, 1)",
    "(|v, _| check(*v, 1))",
    "{ |v, _| check(*v, 1) }",
    "(|v, _| check(*v, 1)) as fn(&usize, &()) -> garde::Result",
    "|v, _| (|w: &usize| check(*w, 1))(v)",
    "|v, _| |w: usize| w",
    "|v, _| vec![check(*v, 1)].pop().unwrap()",
    "|v, _| { if *v > 3 { return Ok(()); } check(*v, 1) }",
    "|v, _| check(*v, 1)?",
    "|v, _| v == &1 || v != &2",
    "|v, _| a = b",
    "|v, _| 1..2",
    "|v, _| v < &3",
    "|v, _| v > &3",
    "|v, c: &&&Self::Context| check(*v, 1)",
    "|v, c: &&&<Self>::Context| check(*v, 1)",
    "|v, c: &&&<Self as garde::Validate>::Context| check(*v, 1)",
    "|v, _| <Self>::Context::check(v)",
    "|v, _| Self::LIMIT.check(v)",
    "|v, _| Self { n: 1 }.check(v)",
    "|v, _| Self::check(v)",
    "|v, _| <Self as Checked>::check(v)",
    "|v, _| { struct Unit; impl Trait for Unit { fn f() -> Self::Context {} } check(*v, 1) }",
    "|v, _| check(*v, self.other)",
    "|v, _| (|other: usize| check(*v, other))(3)",
    "|v, _| (|k: usize| check(*v, *other))(3)",
    "|v, _| Err(garde::Error::new(\"other\"))",
    "|v, _| { let _ = stringify!(other); Ok(()) }",
    "|v, _| check(*v, r#other)",
    "|v, _| check(v.other, 1)",
    "|v, _| check(v.other(), 1)",
    "|v, _| other::f(*v)",
    "|v, _| Pair { other }.check()",
    "|v, _| Pair { other: 1 }.check()",
    "|v, _| { 'other: loop { break 'other; } }",
    "|v: [u8; { return; 0 }], _| check(1, 1)",
    "|v: ty!(return), _| check(1, 1)",
    "|pat!(return), _| check(1, 1)",
    "|v, _| check(*v, become f(\"other\"))",
    "|v, _| check(*v, become f(m!(\"{other}\")))",
    "|v, _| { println!(\"{other}\"); Ok(()) }",
    "|v, _| { println!(\"{{other}}\"); Ok(()) }",
    "|v, _| { println!(\"{0:other$}\", 1); Ok(()) }",
    "|v, _| { println!(\"{other:?}\"); Ok(()) }",
    "|v, _| { println!(r#\"{other}\"#); Ok(()) }",
    "|v, _| { println!(\"{\\x6fther}\"); Ok(()) }",
    "|v, _| { println!(\"{\\u{6f}ther}\"); Ok(()) }",
    "|v, _| { println!(\"an\\\n        other\"); Ok(()) }",
    "|v, _| { check!(b\"other\"); Ok(()) }",
    "|v, _| { check!(c\"other\"); Ok(()) }",
    "|v, _| { println!(concat!(\"ot\", \"her\")); Ok(()) }",
    "|v, _| { println!(\"another mother\"); Ok(()) }",
    "|v, _| { fn early() { return; } check(*v, 1) }",
    "|v, _| { macro_rules! read { () => { *other } } check(*v, read!()) }",
    "|v, _| match *v { other => check(other, 3) }",
    "|v, _| { let other = 3; check(*v, other) }",
    "|v, _| check::<usize, usize>(*v, 1)",
    "|v, _| check(*v, 1), MAX",
    "|v, _| check(*v, 1);",
    "|| check(1, 1)",
    "|v| check(*v, 1)",
    "|v, _, _| check(*v, 1)",
    "|v, _,| check(*v, 1)",
    "|v, , _| check(*v, 1)",
    "|v: Vec<u8>>, _| check(1, 1)",
    "for<'x> |v: &'x usize, _: &()| check(*v, 1)",
    "static |v, _| check(*v, 1)",
    "async move |v, _| check(*v, 1)",
    "check",
    "checks::at_most(3)",
    "other",
    "",
];

/// Where the scan answers, the parse answers the same: over every rule of
/// the oracle files and every rule of [`ADVERSARIAL`], with each identifier
/// of the rule in turn standing for a field of the struct (and the context,
/// and none). A rule that does not parse is counted apart: the scan trusts a
/// closure's body to be an expression (`the_scan_trusts_the_body`).
#[test]
fn the_scan_never_answers_what_the_parse_refuses() {
    let oracles = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../vespera/tests");
    let mut rules = BTreeSet::new();
    let mut files = 0;
    for entry in std::fs::read_dir(oracles).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name.starts_with("garde_") && name.contains("oracle") {
            let text = std::fs::read_to_string(&path).unwrap();
            custom_rules(text.parse().unwrap(), &mut rules);
            files += 1;
        }
    }
    let from_oracles = rules.len();
    rules.extend(ADVERSARIAL.iter().map(ToString::to_string));
    assert!(
        files >= 19 && from_oracles >= 200,
        "{files} files, {from_oracles} rules"
    );

    let ty: syn::Type = syn::parse_quote!(usize);
    let (mut checked, mut scanned, mut unparsable) = (0, 0, 0);
    for rule in &rules {
        let args: TokenStream = rule.parse().unwrap();
        if syn::parse2::<syn::Expr>(args.clone()).is_err() {
            unparsable += 1;
            continue;
        }
        let mut fields = BTreeSet::from(["other".to_string()]);
        idents(args.clone(), &mut fields);
        for field in &fields {
            // A keyword names no field; a context needs no field at all.
            let texts = [
                format!("struct S {{ n: usize, {field}: usize }}"),
                format!("#[garde(context(Ctx as {field}))] struct S {{ n: usize }}"),
            ];
            let items = texts.iter().filter_map(|text| syn::parse_str(text).ok());
            for item in items.collect::<Vec<syn::ItemStruct>>() {
                let Some(bound) = Bound::of(&item.attrs, &item.fields) else {
                    continue;
                };
                checked += 1;
                if plain_closure(&args, &bound) {
                    scanned += 1;
                    let value = value(&args, &ty, &bound);
                    assert_eq!(
                        value.as_deref(),
                        Some("& usize"),
                        "{rule} with `{field}` bound"
                    );
                }
            }
        }
    }
    // The corpus is not vacuous: the scan answers a good part of it.
    assert!(
        checked > 5000 && scanned > 300,
        "{checked} checked, {scanned} scanned"
    );
    assert!(unparsable < 20, "{unparsable} rules did not parse");
}

/// A group without delimiters (what a `macro_rules!` fragment arrives as)
/// in each place of a rule: the scan reads through it or leaves the rule to
/// the parse, which reads through it.
#[rstest]
#[case::the_rule(&[], "|v, _| check(*v, 1)", &[], true)]
#[case::the_body(&["|v, _|"], "check(*v, 1)", &[], true)]
#[case::the_body_reads_a_field(&["|v, _|"], "check(*v, *other)", &[], false)]
#[case::a_parameter(&["|"], "v", &[", _| check(*v, 1)"], true)]
#[case::a_parameter_named_like_a_field(&["|"], "other", &[", _| check(*other, 1)"], true)]
#[case::a_type(&["|v: &"], "Vec<u8>", &[", _| check(1, 1)"], true)]
#[case::an_operand(&["|v, _| 1 +"], "2 * 3", &[], true)]
fn rules_from_macro_fragments(
    #[case] before: &[&str],
    #[case] fragment: &str,
    #[case] after: &[&str],
    #[case] has_fn: bool,
) {
    let stream = |text: &&str| text.parse::<TokenStream>().unwrap();
    let fragment = Group::new(Delimiter::None, stream(&fragment));
    let mut args: TokenStream = before.iter().map(stream).collect();
    args.extend([TokenTree::Group(fragment)]);
    args.extend(after.iter().map(stream));
    let item = item(&with_field(""));
    let bound = Bound::of(&item.attrs, &item.fields).unwrap();
    let ty: syn::Type = syn::parse_quote!(usize);
    let answer = value(&args, &ty, &bound).is_some();
    assert_eq!(answer, has_fn, "{args}");
    assert!(!plain_closure(&args, &bound) || answer, "{args}");
    let field: syn::Field = syn::parse_quote!(#[garde(custom(#args))] pub n: usize);
    let walked = walk_field(&field, &bound, &|_| true, false);
    assert_eq!(walked.is_some(), has_fn, "{args}");
}

/// The scan trusts a closure's body to be an expression (the parse of the
/// body was most of what a rule cost): for one that is not, it answers
/// where the parse refuses. The derive pastes each function through a macro
/// (`schema_impl::rule_fns::emit`), so the tokens are read as an expression
/// only there, and only that function is lost.
#[rstest]
#[case::a_statement("|v, _| let")]
#[case::two_expressions("|v, _| Ok(()) Ok(())")]
#[case::a_return_type_without_a_block("|v, _| -> garde::Result Ok(())")]
#[case::an_open_condition("|v, _| if")]
#[case::an_open_operator("|v, _| 1 +")]
fn the_scan_trusts_the_body(#[case] rule: &str) {
    let item = item(&with_field(""));
    let bound = Bound::of(&item.attrs, &item.fields).unwrap();
    let args: TokenStream = rule.parse().unwrap();
    assert!(plain_closure(&args, &bound), "{rule}");
    let ty: syn::Type = syn::parse_quote!(usize);
    assert!(value(&args, &ty, &bound).is_none(), "{rule}");
}

/// What only garde's function gives a rule, beyond the round 9 shapes:
/// `<Self>::Context` is `Self::Context` (E0223 in an inherent impl); a
/// `return` in a parameter is outside the closure's body.
#[rstest]
#[case::bare_qualified_context("|v, c: &&&<Self>::Context| c.check(v)", false)]
#[case::bare_qualified_context_value("|v, _| check(*v, <Self>::Context::MAX)", false)]
#[case::bare_qualified_context_pattern(
    "|v, _| match *v { <Self>::Context::MAX => Ok(()), _ => Ok(()) }",
    false
)]
#[case::any_bare_qualified_context("|v, _| check(*v, <Limits>::Context::MAX)", false)]
#[case::through_a_trait("|v, c: &&&<Self as garde::Validate>::Context| c.check(v)", true)]
#[case::another_bare_qualified_name("|v, _| check(*v, <Self>::MAX)", true)]
#[case::return_in_a_parameter_type("|v: [u8; { return; 0 }], _| check(1, 1)", false)]
#[case::return_in_a_parameter_macro("|v: ty!(return), _| check(1, 1)", false)]
#[case::return_in_the_body("|v: [u8; 0], _| { return check(1, 1); }", true)]
fn rules_reading_the_function_around_them(#[case] rule: &str, #[case] has_fn: bool) {
    let names = names(&with_field(&format!("#[garde(custom({rule}))]")));
    assert_eq!(names == ["__vespera_garde_n_0"], has_fn, "{rule}");
}

/// Only a macro reads a name out of a string, and a macro is written with a
/// `!`: tokens syn keeps unparsed read a string only when they hold one. The
/// rules are parenthesized, so the parse answers (the scan, which asks the
/// same of a whole rule, answers the first one written bare).
#[rstest]
#[case::no_macro(r#"(|v, _| check(*v, become f("other")))"#, true)]
#[case::a_macro(r#"(|v, _| check(*v, become f(m!("{other}"))))"#, false)]
#[case::a_name(r#"(|v, _| check(*v, become f("x", other)))"#, false)]
#[case::scanned(r#"|v, _| check(*v, become f("other"))"#, true)]
fn strings_of_unparsed_tokens(#[case] rule: &str, #[case] has_fn: bool) {
    let names = names(&with_field(&format!("#[garde(custom({rule}))]")));
    assert_eq!(names == ["__vespera_garde_n_0"], has_fn, "{rule}");
}

/// A name garde binds that is not one word of letters, digits and `_`
/// (`l·l`: U+00B7 continues an identifier, and `"{l·l}"` reads it) is found
/// wherever the string holds it. Round 9 cut the string into such words and
/// looked each up: `l` and `l` were no name, the rule got a function, and
/// the function had no `l·l` (E0425).
#[rstest]
#[case::read(r#"|v, _| { println!("{l·l}"); Ok(()) }"#, false)]
#[case::read_escaped(r#"|v, _| { println!("{l\u{b7}l}"); Ok(()) }"#, false)]
#[case::inside_a_longer_word(r#"|v, _| { println!("al·lot"); Ok(()) }"#, false)]
#[case::not_read(r#"|v, _| { println!("l l {v}"); Ok(()) }"#, true)]
#[case::outside_a_macro(r#"|v, _| Err(garde::Error::new("l·l"))"#, true)]
fn names_that_are_not_one_word(#[case] rule: &str, #[case] has_fn: bool) {
    let text = format!(
        "#[garde(context(Limits as l·l))] struct S {{ #[garde(custom({rule}))] n: String }}"
    );
    assert_eq!(names(&text) == ["__vespera_garde_n_0"], has_fn, "{rule}");
}

/// The derive receives the struct as its file shows it unless an attribute
/// macro stands above it: that macro is expanded first and may rewrite the
/// rules, the fields or the derive. rustc's own attributes, tool attributes
/// and the helper attributes of the derives are no macros; an attribute
/// below the derive is expanded after it.
#[rstest]
#[case::nothing_above("#[derive(vespera::Schema)] #[serde(deny_unknown_fields)]", true)]
#[case::docs_and_lints_above(
    "/// A source.\n#[allow(dead_code)] #[non_exhaustive] #[repr(C)] #[derive(vespera::Schema)]",
    true
)]
#[case::helpers_above(
    "#[serde(default)] #[garde(allow_unvalidated)] #[schema(name = \"S\")] #[derive(vespera::Schema)]",
    true
)]
#[case::another_derive_above("#[derive(Clone)] #[cfg(all())] #[derive(vespera::Schema)]", true)]
#[case::a_tool_above(
    "#[rustfmt::skip] #[clippy::has_significant_drop] #[derive(vespera::Schema)]",
    true
)]
#[case::a_conditional_derive_above(
    "#[cfg_attr(test, derive(Debug), allow(dead_code))] #[derive(vespera::Schema)]",
    true
)]
#[case::an_attribute_macro_above("#[sea_orm::model] #[derive(vespera::Schema)]", false)]
#[case::a_bare_attribute_macro_above("#[rewrite] #[derive(vespera::Schema)]", false)]
#[case::a_rooted_tool_path_above("#[::rustfmt::skip] #[derive(vespera::Schema)]", false)]
#[case::a_conditional_attribute_macro_above(
    "#[cfg_attr(test, derive(Debug), rewrite)] #[derive(vespera::Schema)]",
    false
)]
#[case::an_unreadable_conditional_above("#[cfg_attr] #[derive(vespera::Schema)]", false)]
#[case::between_two_derives(
    "#[derive(garde::Validate)] #[rewrite] #[derive(vespera::Schema)]",
    false
)]
#[case::an_attribute_macro_below("#[derive(vespera::Schema)] #[sea_orm::model] #[rewrite]", true)]
fn the_derive_sees_what_the_text_shows(#[case] attrs: &str, #[case] expected: bool) {
    let text = format!("{attrs} struct S {{ #[garde(custom(check))] n: usize }}");
    let mut item = item(&text);
    let marked = mark_rule_fns(&mut item, &text, &[], &[], &|_| Take::Named);
    assert_eq!(marked, expected, "{attrs}");
    // A derive that already ran recorded what it wrote, whatever stood above it.
    let recorded = ["__vespera_garde_n_0".to_string()];
    let mut stored = super::tests::item(&text);
    assert!(mark_rule_fns(&mut stored, &text, &recorded, &[], &|_| {
        Take::Named
    }));
}

/// The garde attributes of `text`'s first field once `take` named its rules.
pub(super) fn marked_as(text: &str, take: Take) -> String {
    let mut item = item(text);
    assert!(mark_rule_fns(&mut item, text, &[], &[], &|_| take));
    let field = item.fields.iter().next().unwrap();
    let garde = field.attrs.iter().map(|attr| quote!(#attr).to_string());
    garde.collect::<Vec<_>>().join(" ")
}

/// A DTO that forwards (its derive writes functions a DTO of this DTO names)
/// names the source's functions by their paths like any other: its derive
/// writes a function for a path wherever the field shows what the rule takes.
/// Only where the closure of the source alone says so (a field of an alias'
/// type) does its marker carry that annotation, for a closure the derive can
/// read it off again.
#[test]
fn a_forwarding_dto_repeats_an_annotation_only() {
    let text = r#"#[derive(vespera::Schema)] struct S {
        #[garde(custom(check), length(max = 3), pattern("__vespera_garde_n_9"))]
        #[garde(inner(custom(|v: &Vec<u8>, _: &()| check(v)), inner(custom(each))))]
        pub n: Vec<Vec<u8>>,
    }"#;
    let named = concat!(
        r#"# [garde (custom ("__vespera_garde_n_0") , length (max = 3) , pattern ("__vespera_garde_n_9"))] "#,
        r#"# [garde (inner (custom ("__vespera_garde_n_1") , inner (custom ("__vespera_garde_n_2"))))]"#
    );
    assert_eq!(marked_as(text, Take::Named), named);
    assert_eq!(marked_as(text, Take::Forwarded), named);

    let alias = r"#[derive(vespera::Schema)] struct S<T> {
        #[garde(inner(custom(|v: &u8, _: &()| check(*v, 1)), custom(each)), custom(all))]
        #[garde(inner(custom(|v: &T, _: &()| check(v))))]
        pub n: Bytes<T>,
    }";
    let marked = |value: &str| {
        format!(
            "# [garde (inner (custom (\"__vespera_garde_n_0{value}\") , custom (each)) , custom (\"__vespera_garde_n_2\"))] \
             # [garde (inner (custom (\"__vespera_garde_n_3\")))]"
        )
    };
    assert_eq!(marked_as(alias, Take::Named), marked(""));
    assert_eq!(marked_as(alias, Take::Forwarded), marked(" & u8"));
}

/// Both rules a forwarding DTO writes are ones its own derive writes a
/// function for, where `partial` moves them too: the path of the source's
/// function, and the closure over an annotation.
#[rstest]
#[case::a_path(
    "custom(check)",
    "String",
    "inner(RULE)",
    "Option<String>",
    "& String",
    false
)]
#[case::a_closure(
    "inner(custom(|v: &u8, _: &()| check(v)))",
    "Bytes",
    "RULE",
    "crate::Bytes",
    "& u8",
    true
)]
fn the_rules_of_a_forwarding_dto_have_functions(
    #[case] rule: &str,
    #[case] ty: &str,
    #[case] around: &str,
    #[case] dto_ty: &str,
    #[case] value: &str,
    #[case] annotated: bool,
) {
    let text = format!("#[derive(vespera::Schema)] struct S {{ #[garde({rule})] pub n: {ty} }}");
    let mut source = item(&text);
    assert!(mark_rule_fns(&mut source, &text, &[], &[], &|_| {
        Take::Forwarded
    }));
    let field = source.fields.iter_mut().next().unwrap();
    let (hidden, n): (syn::Type, syn::Ident) = (syn::parse_quote!(hidden::S), syn::parse_quote!(n));
    name_rule_fns(&mut field.attrs, &hidden, &n);
    let rules = &field.attrs[0].meta.require_list().unwrap().tokens;
    let rules = around.replace("RULE", &rules.to_string());
    let dto = format!("struct Dto {{ #[garde({rules})] pub n: {dto_ty} }}");
    assert!(
        dto.contains("< hidden :: S > :: __vespera_garde_n_0"),
        "{dto}"
    );
    let item = item(&dto);
    let fns = rule_fns(&item.attrs, &item.fields);
    assert_eq!(fns.len(), 1, "{dto}");
    assert_eq!(
        (&*fns[0].value.to_string(), fns[0].annotated),
        (value, annotated)
    );
}
