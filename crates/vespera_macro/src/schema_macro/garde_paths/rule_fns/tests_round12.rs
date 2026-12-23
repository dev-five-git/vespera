//! Cycle 2 round 12: the closure of a rule on a field of a generic source
//! takes the DTO's own field, and the names that are no helper attribute
//! where they stand. (Round 13: every rule outside `inner(..)` takes the
//! DTO's field, so the parameters a type names decide for an annotation
//! under `inner(..)` only.)

use rstest::rstest;

use super::tests::item;
use super::tests_round10::marked_as;
use super::*;
use crate::schema_macro::file_cache::bump_epoch;

/// Whether the annotation of a rule under `inner(..)` names a parameter of
/// its source is read off its tokens, at any depth: a projection, a constant
/// expression, a macro's arguments, a function pointer, a bound, a lifetime,
/// `Self`. Saying "none" of a type that names one would write a closure with
/// a name the DTO does not have (E0412). A longer name is another name; a
/// lifetime and a type of one name are told apart by nothing, which costs a
/// closure its text and no more.
#[rstest]
#[case::a_qualified_projection("<T: Tr>", "<T as Tr>::Out", None)]
#[case::a_projection("<T: Tr>", "T::Out", None)]
#[case::a_constant_expression("<const N: usize>", "[u8; { N + 1 }]", None)]
#[case::a_macro("<T>", "Vec<ty!(T)>", None)]
#[case::a_function_pointer("<T>", "fn(T) -> T", None)]
#[case::a_trait_object("<T>", "Box<dyn Fn(&T) -> u8>", None)]
#[case::a_lifetime_argument("<'a>", "std::borrow::Cow<'a, str>", None)]
#[case::a_defaulted_parameter("<T = u8>", "(u8, [T; 2])", None)]
#[case::the_type_itself("", "Vec<Self>", None)]
#[case::a_binding("<T>", "Box<dyn Iterator<Item = T>>", None)]
#[case::a_longer_name("<T>", "Map<String, Tx>", Some("& Map < String , Tx >"))]
#[case::another_lifetime("<'a>", "&'static str", Some("& & 'static str"))]
#[case::a_type_named_like_the_lifetime("<'a>", "a", None)]
fn the_parameters_a_value_type_names(
    #[case] generics: &str,
    #[case] ty: &str,
    #[case] written: Option<&str>,
) {
    let text = format!(
        "#[derive(vespera::Schema)] struct S{generics} {{ \
         #[garde(inner(custom(|v: &{ty}, _: &()| check(v))))] pub n: Vec<{ty}> }}"
    );
    let marked = marked_as(&text, Take::Forwarded { wrapped: true });
    let closure =
        written.map(|value| format!("custom (| __vespera_value : {value} , __vespera_context |"));
    let expected = closure.unwrap_or_else(|| "custom (\"__vespera_garde_n_0\")".to_string());
    assert!(marked.contains(&expected), "{marked}");
}

/// Outside `inner(..)` garde hands a rule the field, so the closure of a
/// rule takes the DTO's own field (its marker asks for the closure until the
/// call names the field). Round 11 left the rule of a field whose type names
/// a parameter a path, which the derive of a `partial` DTO writes no
/// function for: a DTO of `schema_type!(First from hidden::Page<u8>,
/// partial)` was refused for `#[garde(custom(check))] items: Vec<T>` ("names
/// an item private to its module"), where the rule used to be copied twice.
/// Under `inner(..)` the type is the source closure's annotation: one that
/// names `T` never compiled in a DTO (E0425), and stays a path.
#[test]
fn a_rule_of_a_generic_field_takes_the_field_of_the_dto() {
    let text = "#[derive(vespera::Schema)] struct S<T> { \
                #[garde(inner(custom(|v: &T, _: &()| check(v))), custom(all))] pub n: Vec<T> }";
    let named =
        r#"# [garde (inner (custom ("__vespera_garde_n_0")) , custom ("__vespera_garde_n_1"))]"#;
    assert_eq!(marked_as(text, Take::Named), named);
    let forwarded = marked_as(text, Take::Forwarded { wrapped: false });
    assert_eq!(
        forwarded,
        r#"# [garde (inner (custom ("__vespera_garde_n_0")) , custom ("__vespera_garde_n_1 &"))]"#
    );
}

/// The call writes the closure with the field's type where the marker asks
/// for one, and the DTO's derive then writes a function for the closure
/// under the `inner(..)` `partial` moves it to: what a DTO of this DTO names.
#[test]
fn the_call_names_the_type_of_the_field() {
    let text = "#[derive(vespera::Schema)] struct S<T> { #[garde(custom(check))] pub n: Vec<T> }";
    let mut source = item(text);
    assert!(mark_rule_fns(&mut source, text, &[], &[], &|_| {
        Take::Forwarded { wrapped: true }
    }));
    let field = source.fields.iter_mut().next().unwrap();
    let source_type: syn::Type = syn::parse_quote!(hidden::S<u8>);
    let n: syn::Ident = syn::parse_quote!(n);
    name_rule_fns(&mut field.attrs, &source_type, &n, &quote!(Vec<u8>));
    let rules = field.attrs[0]
        .meta
        .require_list()
        .unwrap()
        .tokens
        .to_string();
    assert_eq!(
        rules,
        "custom (| __vespera_value : & Vec < u8 > , __vespera_context | { \
         (< hidden :: S < u8 > > :: __vespera_garde_n_0) (__vespera_value , __vespera_context) })"
    );
    let dto = format!("struct Dto {{ #[garde(inner({rules}))] pub n: Option<Vec<u8>> }}");
    let dto = item(&dto);
    let fns = rule_fns(&dto.attrs, &dto.fields);
    assert_eq!(fns.len(), 1);
    assert_eq!(fns[0].value.to_string(), "& Vec < u8 >");

    // No identifier stands for the type: every word of a rule is the user's
    // (round 13: round 12's placeholder was replaced in a copied rule too,
    // E0425 for a rule naming a type of that name beside a marked field).
    let other = "struct D { #[garde(length(min = __vespera_field_type), \
                 custom(|v: &__vespera_field_type, _| ok(v)))] n: u8 }";
    let mut other = item(other);
    let attrs = &mut other.fields.iter_mut().next().unwrap().attrs;
    name_rule_fns(attrs, &source_type, &n, &quote!(u8));
    assert_eq!(
        attrs[0].meta.require_list().unwrap().tokens.to_string(),
        "length (min = __vespera_field_type) , custom (| v : & __vespera_field_type , _ | ok (v))"
    );
}

/// `sea_orm` above the derive is a helper attribute only of a struct that
/// derives SeaORM's model, which the text of the derive does not say: with
/// `use tools::rewrite as sea_orm;` it is an attribute macro, and rustc runs
/// it (no derive of the struct declares the name, so nothing is ambiguous).
/// Round 10 trusted the name: the DTO expanded first named a function the
/// derive never wrote (E0599). Below the derive it is expanded after it.
#[rstest]
#[case::above("#[sea_orm(table_name = \"s\")] #[derive(vespera::Schema)]", false)]
#[case::above_conditionally("#[cfg_attr(all(), sea_orm)] #[derive(vespera::Schema)]", false)]
#[case::below("#[derive(vespera::Schema)] #[sea_orm(table_name = \"s\")]", true)]
#[case::the_helpers_of_its_derives(
    "#[serde(default)] #[garde(allow_unvalidated)] #[schema(name = \"S\")] #[derive(vespera::Schema)]",
    true
)]
fn a_name_no_derive_of_the_struct_declares(#[case] attrs: &str, #[case] expected: bool) {
    let text = format!("{attrs} struct S {{ #[garde(custom(check))] n: usize }}");
    let mut read = item(&text);
    let marked = mark_rule_fns(&mut read, &text, &[], &[], &|_| Take::Named);
    assert_eq!(marked, expected, "{attrs}");
    // A derive that already ran recorded what it wrote.
    let recorded = ["__vespera_garde_n_0".to_string()];
    let mut stored = item(&text);
    assert!(mark_rule_fns(&mut stored, &text, &recorded, &[], &|_| {
        Take::Named
    }));
}

/// A `mod` has no derive, so no attribute on it is a derive's helper:
/// `#[schema] mod models { .. }` compiles only with an attribute macro
/// imported under that name, which receives every struct of the module
/// (built: `use tools::rewrite as schema;`, the DTO expanded first, E0599 on
/// round 11, which read the name as the helper it is on a struct).
#[rstest]
#[case::schema("#[schema] pub mod models { SRC }", false)]
#[case::serde("#[serde] pub mod models { SRC }", false)]
#[case::garde("#[garde(x)] pub mod models { SRC }", false)]
#[case::sea_orm("#[cfg_attr(all(), sea_orm)] pub mod models { SRC }", false)]
#[case::built_in("#[allow(dead_code)] #[rustfmt::skip] pub mod models { SRC }", true)]
fn a_helper_name_on_the_module_of_the_source(#[case] root: &str, #[case] expected: bool) {
    let text = "#[derive(vespera::Schema)] pub struct S { #[garde(custom(check))] pub n: usize }";
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("lib.rs"), root.replace("SRC", text)).unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    bump_epoch();
    let module: Vec<String> = "crate::models".split("::").map(String::from).collect();
    let mut read = item(text);
    let marked = mark_rule_fns(&mut read, text, &[], &module, &|_| Take::Named);
    assert_eq!(marked, expected, "{root}");
}

/// The answer kept for a source depends on the files that declare the
/// modules around it: an attribute macro written on one of them later is
/// seen by the next expansion.
#[test]
fn an_attribute_macro_added_to_the_module_is_seen() {
    let text = "#[derive(vespera::Schema)] pub struct S { #[garde(custom(check))] pub n: usize }";
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    let lib = src.join("lib.rs");
    std::fs::write(&lib, format!("pub mod models {{ {text} }}")).unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    bump_epoch();
    let module: Vec<String> = "crate::models".split("::").map(String::from).collect();
    let marked = || mark_rule_fns(&mut item(text), text, &[], &module, &|_| Take::Named);
    assert!(marked());
    std::fs::write(&lib, format!("#[rewrite] pub mod models {{ {text} }}")).unwrap();
    assert!(marked(), "within the expansion nothing is read again");
    bump_epoch();
    assert!(!marked());
}
