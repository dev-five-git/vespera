//! Cycle 2 round 13: which literal is a marker, the marker that carries an
//! annotation, and which fields are asked how their functions are named.

use std::cell::RefCell;

use super::tests::item;
use super::tests_round10::marked_as;
use super::*;

/// The `#[garde(..)]` attributes of `text`'s first field once the markers of
/// the field `field` are named for the source `Src`.
fn named(text: &str, field: &str) -> Vec<String> {
    let item = item(text);
    let mut attrs = item.fields.iter().next().unwrap().attrs.clone();
    let (source, field): (syn::Type, syn::Ident) =
        (syn::parse_quote!(Src), syn::parse_str(field).unwrap());
    name_rule_fns(&mut attrs, &source, &field);
    attrs.iter().map(|attr| quote!(#attr).to_string()).collect()
}

/// A marker is the name of a function of the field it stands on,
/// `__vespera_garde_<field>_<n>`, alone in its `custom(..)`, or with the type
/// a closure repeats after a space. Any other string of a rule is the user's,
/// however it starts: one that was copied beside a marked rule was read as a
/// name too, so a string that is no identifier was a panic of the macro
/// (`Ident::new`) and one that is became a path to a function nobody wrote
/// (E0599). Where it stands decides (final round): the very name of a
/// function of the field, handed to a function of the user's, became that
/// path as well.
#[test]
fn a_marker_is_a_function_name_of_its_field() {
    let text = r#"struct S {
        #[garde(custom("__vespera_garde_n_0"), inner(custom("__vespera_garde_n_12 & Vec < u8 >")))]
        #[garde(custom("__vespera_garde_ no identifier"), custom("__vespera_garde_m_0"))]
        #[garde(custom("__vespera_garde_n_x"), custom("__vespera_garde_n_"), custom("__vespera_garde_n"))]
        #[garde(custom("__vespera_garde_n_1_0"), custom("__vespera_garde_n_1&"), custom(" __vespera_garde_n_0"))]
        #[garde(custom(r"__vespera_garde_n_0"), custom("__vespera_garde_n_0" "x"), custom())]
        #[garde(custom(|v, _| check(v, "__vespera_garde_n_0")), custom(reject("__vespera_garde_n_1")))]
        n: usize,
    }"#;
    let closure = "| __vespera_value : & Vec < u8 > , __vespera_context | \
                   { (< Src > :: __vespera_garde_n_12) (__vespera_value , __vespera_context) }";
    let copied = quote! {
        #[garde(custom("__vespera_garde_ no identifier"), custom("__vespera_garde_m_0"))]
        #[garde(custom("__vespera_garde_n_x"), custom("__vespera_garde_n_"), custom("__vespera_garde_n"))]
        #[garde(custom("__vespera_garde_n_1_0"), custom("__vespera_garde_n_1&"), custom(" __vespera_garde_n_0"))]
        #[garde(custom(r"__vespera_garde_n_0"), custom("__vespera_garde_n_0" "x"), custom())]
        #[garde(custom(|v, _| check(v, "__vespera_garde_n_0")), custom(reject("__vespera_garde_n_1")))]
    };
    let first =
        format!("# [garde (custom (< Src > :: __vespera_garde_n_0) , inner (custom ({closure})))]");
    assert_eq!(named(text, "n").join(" "), format!("{first} {copied}"));
    // The name is the field's without its `r#`, as the derive writes it.
    let raw = r#"struct S { #[garde(custom("__vespera_garde_type_0"), custom("__vespera_garde_r#type_0"))] r#type: usize }"#;
    assert_eq!(
        named(raw, "r#type"),
        [
            "# [garde (custom (< Src > :: __vespera_garde_type_0) , custom (\"__vespera_garde_r#type_0\"))]"
        ]
    );
    // A type that is no tokens is none.
    let broken = r#"struct S { #[garde(custom("__vespera_garde_n_0 (")) ] n: usize }"#;
    assert_eq!(
        named(broken, "n"),
        ["# [garde (custom (< Src > :: __vespera_garde_n_0))]"]
    );
}

/// The lists of a forwarding DTO are made of the source's own rule lists,
/// which keep every rule without a function as written: a string of such a
/// rule that starts like a function's name is no marker there either (it was
/// read as a name: a panic for one that is no identifier).
#[test]
fn a_string_of_a_rule_without_a_function_is_no_marker() {
    let text = r#"#[derive(vespera::Schema)] struct S {
        #[garde(custom(check), custom(|v, _| peer(v, m, "__vespera_garde_ no identifier", "__vespera_garde_n_1")))]
        pub n: usize,
        #[garde(skip)]
        pub m: usize,
    }"#;
    let marked = marked_as(text, Take::Forwarded);
    assert_eq!(
        marked,
        r#"# [garde (custom ("__vespera_garde_n_0") , custom (| v , _ | peer (v , m , "__vespera_garde_ no identifier" , "__vespera_garde_n_1")))]"#
    );
    // Nor is one in the list of a field whose markers carry annotations.
    let text = r#"#[derive(vespera::Schema)] struct S {
        #[garde(inner(custom(|v: &u8, _| ok(v))), custom(|v, _| peer(v, m, "__vespera_garde_n_0")))]
        pub n: Bytes,
        #[garde(skip)]
        pub m: usize,
    }"#;
    assert_eq!(
        marked_as(text, Take::Forwarded),
        r#"# [garde (inner (custom ("__vespera_garde_n_0 & u8")) , custom (| v , _ | peer (v , m , "__vespera_garde_n_0")))]"#
    );
}

/// Only a field with a function is asked how its functions are named: the
/// answer costs a name and the field's place among the `partial` fields,
/// and every DTO of a source asked it of every field.
#[test]
fn only_a_field_with_a_function_is_asked() {
    let text = "#[derive(vespera::Schema)] struct S { \
                pub a: u8, \
                #[garde(custom(check))] pub n: usize, \
                #[garde(length(max = 3))] pub s: String, \
                #[garde(custom(|v, _| peer(v, a)))] pub k: u8, \
                #[garde(inner(custom(|v: &u8, _: &()| check(v))))] pub v: Vec<u8> }";
    for (take, marked) in [
        (Take::Named, true),
        (Take::Forwarded, true),
        (Take::No, false),
    ] {
        let asked = RefCell::new(Vec::new());
        let mut source = item(text);
        let answer = |field: &syn::Field| {
            let name = field.ident.as_ref().unwrap().to_string();
            asked.borrow_mut().push(name);
            take
        };
        assert_eq!(mark_rule_fns(&mut source, text, &[], &[], &answer), marked);
        assert_eq!(*asked.borrow(), ["n", "v"], "{take:?}");
    }
}

/// A SeaORM model as it is written (its `#[sea_orm(..)]` below the one
/// derive that lists SeaORM's and vespera's, its fields carrying their own
/// `#[sea_orm(..)]`) is read from its text: the functions are named, not
/// copied. Above the derives (round 12 took `sea_orm` out of the names that
/// are inert there) it is the helper of SeaORM's own derive (final round),
/// and a name any crate may give a macro of its where no derive declares it.
#[test]
fn a_sea_orm_model_as_it_is_written_names_its_functions() {
    let fields = "{ #[sea_orm(primary_key)] pub id: i32, \
                  #[sea_orm(column_type = \"Text\")] #[garde(custom(check))] pub name: String }";
    let derives = "Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize";
    let marked = |attrs: &str| {
        let text = format!("{attrs} pub struct Model {fields}");
        let mut model = item(&text);
        let marked = mark_rule_fns(&mut model, &text, &[], &[], &|_| Take::Named);
        let rules = model.fields.iter().nth(1).unwrap().attrs[1].to_token_stream();
        (marked, rules.to_string())
    };
    let named = "# [garde (custom (\"__vespera_garde_name_0\"))]";
    let below = format!("#[derive({derives}, vespera::Schema)] #[sea_orm(table_name = \"user\")]");
    assert_eq!(marked(&below), (true, named.to_string()));
    let two = format!(
        "#[derive({derives})] #[derive(vespera::Schema)] #[sea_orm(table_name = \"user\")]"
    );
    assert_eq!(marked(&two), (true, named.to_string()));
    let above = format!("#[sea_orm(table_name = \"user\")] #[derive({derives}, vespera::Schema)]");
    assert_eq!(marked(&above), (true, named.to_string()));
    let other = "#[sea_orm(table_name = \"user\")] #[derive(Clone, vespera::Schema)]";
    assert_eq!(
        marked(other),
        (false, "# [garde (custom (check))]".to_string())
    );
}
