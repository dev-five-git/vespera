//! Cycle 2 round 11: an attribute macro on a module around the source, and
//! the scan held against the parse over generated rules.

use rstest::rstest;

use super::tests::item;
use super::*;
use crate::schema_macro::file_cache::bump_epoch;

/// An attribute macro on a `mod` receives every item of the module before
/// any derive in it runs, so the text of a struct in it does not show what
/// its derive will write: the rule is copied, as before the functions
/// existed (`#[rewrite] mod models { .. }` with the DTO expanded first named
/// a function the derive never wrote, E0599). A derive that already ran
/// recorded what it wrote, wherever it stands.
#[rstest]
#[case::plain("pub mod models { SRC }", "crate::models", true)]
#[case::on_the_module("#[rewrite] pub mod models { SRC }", "crate::models", false)]
#[case::further_up(
    "#[tools::rewrite] pub mod outer { pub mod models { SRC } }",
    "crate::outer::models",
    false
)]
#[case::built_in(
    "#[cfg(all())] #[allow(dead_code)] pub mod outer { #[macro_use] pub mod models { SRC } }",
    "crate::outer::models",
    true
)]
fn a_struct_under_an_attribute_macro_on_its_module(
    #[case] root: &str,
    #[case] module: &str,
    #[case] expected: bool,
) {
    let text = "#[derive(vespera::Schema)] pub struct S { #[garde(custom(check))] pub n: usize }";
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("lib.rs"), root.replace("SRC", text)).unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    bump_epoch();
    let module: Vec<String> = module.split("::").map(String::from).collect();
    let mut read = item(text);
    let marked = mark_rule_fns(&mut read, text, &[], &module, &|_| Take::Named);
    assert_eq!(marked, expected, "{root}");
    let recorded = ["__vespera_garde_n_0".to_string()];
    let mut stored = item(text);
    assert!(mark_rule_fns(
        &mut stored,
        text,
        &recorded,
        &module,
        &|_| { Take::Named }
    ));
}

/// The annotations a forwarding DTO repeats are written when one asks, once
/// per field of a source: every source with a rule is marked, by every DTO of
/// it, and nearly none forwards (round 10 built and printed a closure per
/// rule of every source: 300 sources of 12 rules, 1297 ms of `schema_type!`
/// against 1220 ms). A field without one shares its text with every DTO.
#[test]
fn annotations_are_written_for_a_forwarding_dto_only() {
    let text = "#[derive(vespera::Schema)] struct AnnotationsOnDemand { \
                #[garde(inner(custom(|v: &u8, _| check(v))))] pub n: Bytes, \
                #[garde(inner(custom(|v: &u8, _| check(v))))] pub m: Vec<u8> }";
    let written = || CLOSURE_TEXTS.with(std::cell::Cell::get);
    let mark = |take: Take| {
        let mut source = item(text);
        assert!(mark_rule_fns(&mut source, text, &[], &[], &|_| take));
        let field = source.fields.iter().next().unwrap();
        field.attrs[0]
            .meta
            .require_list()
            .unwrap()
            .tokens
            .to_string()
    };
    let before = written();
    assert_eq!(
        mark(Take::Named),
        "inner (custom (\"__vespera_garde_n_0\"))"
    );
    assert_eq!(written(), before);
    let carried = "inner (custom (\"__vespera_garde_n_0 & u8\"))";
    assert_eq!(mark(Take::Forwarded), carried);
    assert_eq!(written() - before, 1, "one text per field that needs one");
    assert_eq!(mark(Take::Forwarded), carried);
    assert_eq!(written() - before, 1, "kept with the marks");
}

/// xorshift64*: one fixed sequence on every platform (no `rand`, no clock).
struct Sequence(u64);

impl Sequence {
    fn next(&mut self) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let value = self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33;
        usize::try_from(value).unwrap()
    }

    fn pick<'a>(&mut self, of: &[&'a str]) -> &'a str {
        of[self.next() % of.len()]
    }
}

/// What a generated closure starts with, its first and its second parameter.
const OPENINGS: &[&str] = &["", "", "", "move "];
const VALUES: &[&str] = &[
    "v",
    "&v",
    "mut v",
    "v: &usize",
    "v: &Vec<Vec<u8>>",
    "v: &[u8; { N }]",
    "v: &dyn Fn(u8) -> u8",
    "v: <Vec<u8> as IntoIterator>::Item",
    "v: &Wide<{ return; 1 }>",
    "v: ty!(return)",
    "(v, NAME)",
    "NAME",
];
const CONTEXTS: &[&str] = &[
    "_",
    "_",
    "c",
    "_: &()",
    "c: &Ctx",
    "NAME",
    "(): &()",
    "_: &Self::Context",
];

/// The leaves of a generated body: every place the name `NAME` (bound by
/// garde, or free) can stand in, and what only garde's function gives.
const LEAVES: &[&str] = &[
    "check(*v, 1)",
    "check(*v, 1)",
    "1",
    "NAME",
    "*NAME",
    "&NAME",
    "x.NAME",
    "x.NAME()",
    "NAME.x",
    "r#NAME",
    "path::NAME",
    "NAME::path",
    "S { NAME }",
    "S { NAME: 1 }",
    "S { x: NAME }",
    "\"NAME\"",
    "\"a NAME b\"",
    "\"aNAMEb\"",
    "b\"NAME\"",
    "'x'",
    "\"\\u{6e}\"",
    "format!(\"{NAME}\")",
    "format!(\"{:NAME$}\", 1)",
    "format!(\"{}\", 1)",
    "m!(NAME)",
    "m![x; NAME]",
    "stringify!(NAME)",
    "concat!(\"NA\", \"ME\")",
    "'NAME: loop { break 'NAME }",
    "|NAME| NAME",
    "|NAME: u8| 1",
    "{ let NAME = 1; NAME }",
    "{ let x = NAME; x }",
    "{ let NAME = 1; } NAME",
    "match v { NAME => 1, _ => 2 }",
    "match v { x if NAME => 1, _ => 2 }",
    "if let Some(NAME) = v { NAME } else { 0 }",
    "{ let Some(NAME) = v else { return Ok(()) }; NAME }",
    "for NAME in 0..3 { NAME; }",
    "{ fn NAME() {} NAME() }",
    "{ macro_rules! local { () => { NAME } } local!() }",
    "return Ok(())",
    "{ return Ok(()); }",
    "|w| return w",
    "async { NAME }",
    "Self::Context",
    "<Self>::Context::default()",
    "<Self as garde::Validate>::Context::default()",
    "Self::check(v)",
    "Vec::<u8>::new()",
    "v as usize",
    "a < b",
    "a > b",
    "become f(\"NAME\")",
    "become f(m!(\"NAME\"))",
];

/// A generated expression: a leaf, or two smaller ones in a form that puts
/// them somewhere else (an operand, an argument, a block, a closure, a
/// macro's tokens).
fn generated(sequence: &mut Sequence, depth: usize) -> String {
    if depth == 0 || sequence.next().is_multiple_of(3) {
        return sequence.pick(LEAVES).to_string();
    }
    let a = generated(sequence, depth - 1);
    let b = generated(sequence, depth - 1);
    match sequence.next() % 14 {
        0 => format!("{a} + {b}"),
        1 => format!("{a} || {b}"),
        2 => format!("({a})"),
        3 => format!("{{ {a} }}"),
        4 => format!("f({a}, {b})"),
        5 => format!("({a}).m({b})"),
        6 => format!("if {a} {{ {b} }} else {{ {a} }}"),
        7 => format!("|w| {a}"),
        8 => format!("m!({a}, {b})"),
        9 => format!("[{a}, {b}]"),
        10 => format!("{{ let x = {a}; {b} }}"),
        11 => format!("{{ {a}; {b} }}"),
        12 => format!("-> garde::Result {{ {a} }}"),
        _ => format!("{a}, {b}"),
    }
}

/// `the_scan_never_answers_what_the_parse_refuses` over rules no one wrote
/// by hand: 600 closures generated from a fixed sequence (parameters and
/// bodies put together from the places a name, a `return` and `Self::Context`
/// can stand in), each with the name standing for a field, for the context
/// and for nothing garde binds. Where the scan answers, the parse answers
/// the same.
#[test]
fn the_scan_never_answers_what_the_parse_refuses_for_generated_rules() {
    let mut sequence = Sequence(0x9E37_79B9_7F4A_7C15);
    let mut rules = std::collections::BTreeSet::new();
    for _ in 0..600 {
        let opening = sequence.pick(OPENINGS);
        let (value, context) = (sequence.pick(VALUES), sequence.pick(CONTEXTS));
        let body = generated(&mut sequence, 2);
        let name = sequence.pick(&["other", "other", "ctx", "n", "free"]);
        let rule = format!("{opening}|{value}, {context}| {body}");
        rules.insert(rule.replace("NAME", name));
    }
    let bounds = [
        "struct S { n: usize, other: usize }",
        "#[garde(context(Ctx as ctx))] struct S { n: usize }",
    ];
    let bounds = bounds.map(|text| {
        let item: syn::ItemStruct = syn::parse_str(text).unwrap();
        Bound::of(&item.attrs, &item.fields).unwrap()
    });
    let ty: syn::Type = syn::parse_quote!(usize);
    let (mut parsable, mut scanned, mut refused) = (0, 0, 0);
    for rule in &rules {
        let args: TokenStream = rule.parse().unwrap();
        if syn::parse2::<syn::Expr>(args.clone()).is_err() {
            continue;
        }
        parsable += 1;
        for bound in &bounds {
            let value = super::tests_round10::value(&args, &ty, bound);
            refused += usize::from(value.is_none());
            if plain_closure(&args, bound) {
                scanned += 1;
                assert_eq!(value.as_deref(), Some("& usize"), "{rule}");
            }
        }
    }
    // Not vacuous: 599 distinct rules, 519 parse; of their 1038 (rule,
    // bound) pairs the scan answers 401 and the parse refuses 488.
    assert!(
        parsable >= 450 && scanned >= 300 && refused >= 300,
        "{} rules, {parsable} parse, {scanned} scanned, {refused} refused",
        rules.len()
    );
}
