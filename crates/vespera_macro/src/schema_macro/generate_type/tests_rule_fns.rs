//! `schema_type!` names the hidden functions a source's `#[derive(Schema)]`
//! wrote for its `custom(..)` garde rules instead of copying the rules.

use std::collections::HashMap;

use rstest::rstest;

use super::*;
use crate::schema_macro::{SchemaTypeInput, rule_fns, set_test_call_site_module};

/// A source with a rule of each kind: a closure naming a private constant,
/// a path, a rule under `inner(..)`, one that reads a sibling field (no
/// function: it is copied), a private field and a plain garde rule.
const SOURCE: &str = r#"
#[garde(context(Limits as limits))]
pub struct Src {
    #[garde(custom(|v: &usize, _: &Limits| if *v < MAX { Ok(()) } else { Err(garde::Error::new("n")) }))]
    pub n: usize,
    #[garde(length(max = 9), custom(short), inner(custom(|v: &char, _: &Limits| letter(*v))))]
    pub name: String,
    #[garde(custom(|v: &usize, _: &Limits| below(*v, *n)))]
    pub below_n: usize,
    #[garde(custom(|v: &usize, _: &Limits| secret(*v)))]
    hidden: usize,
    #[garde(skip)]
    pub free: usize,
}
"#;

/// The stored entry a `#[derive(Schema)]` on `definition` leaves.
fn derived(name: &str, definition: &str) -> StructMetadata {
    let item: syn::ItemStruct = syn::parse_str(definition).unwrap();
    let rule_fns = rule_fns(&item.attrs, &item.fields);
    StructMetadata {
        rule_fns: rule_fns.into_iter().map(|rule| rule.name).collect(),
        ..StructMetadata::new(name.to_string(), definition.to_string())
    }
}

/// The struct `dsl` generates from `source`, declared in `crate::routes`.
fn generated(source: StructMetadata, dsl: &str) -> String {
    let _call_site = set_test_call_site_module("crate::routes");
    let storage = HashMap::from([(source.name.clone(), source)]);
    let input: SchemaTypeInput = syn::parse_str(dsl).unwrap();
    let (tokens, _) = generate_schema_type_code(&input, &storage).unwrap();
    let file: syn::File = syn::parse2(tokens).unwrap();
    let dto = file.items.iter().find_map(|item| match item {
        syn::Item::Struct(item) => Some(item.clone()),
        _ => None,
    });
    let file: syn::File = syn::parse_quote!(#dto);
    prettyplease::unparse(&file)
}

/// The rules a function stands for are named `<Source>::..` with the source
/// type as the call writes it (wherever `partial` moves them, whatever
/// `rename` calls the field); the others are copied as before: the one that
/// reads a sibling field, and the one of a field the DTO's module cannot
/// read (its function is as private). The DTO's own derive is told to write
/// no function (`__no_rule_fns`).
#[rstest]
#[case::plain("rule_fns_plain", "Dto from Src")]
#[case::partial_renamed_ignored(
    "rule_fns_partial_renamed_ignored",
    r#"Patch from crate::models::Src, partial, rename = [("name", "label")], ignore"#
)]
fn names_the_functions_of_a_deriving_source(#[case] snapshot: &str, #[case] dsl: &str) {
    insta::assert_snapshot!(snapshot, generated(derived("Src", SOURCE), dsl));
}

/// A source no derive wrote functions for (an entry without them: a plain
/// struct, a `schema_type!` DTO) keeps every rule as the walker copies it.
#[test]
fn copies_the_rules_of_a_source_without_functions() {
    let plain = StructMetadata::new("Src".to_string(), SOURCE.to_string());
    let copied = generated(plain, "Dto from Src");
    assert!(!copied.contains("__vespera_garde_"), "{copied}");
    assert!(copied.contains("__no_rule_fns"), "{copied}");
}

/// A generic source is named with the call's arguments.
#[test]
fn a_generic_source_is_named_with_its_arguments() {
    let source = r"
        pub struct Page<T> {
            #[garde(custom(|v: &Vec<T>, _: &()| full(v)))]
            pub items: Vec<T>,
        }
    ";
    let dto = generated(derived("Page", source), "Users from Page<User>, ignore");
    assert!(
        dto.contains("#[garde(custom(<Page<User>>::__vespera_garde_items_0))]"),
        "{dto}"
    );
    assert!(!dto.contains("__no_rule_fns"), "{dto}");
}

/// A relation's rule was written for the relation type, not the DTO's: it
/// stays copied.
#[test]
fn a_relation_field_keeps_its_rule() {
    let source = r#"
        #[sea_orm(table_name = "memo")]
        pub struct Model {
            #[sea_orm(primary_key)]
            #[garde(custom(positive))]
            pub id: i32,
            pub user_id: i32,
            #[sea_orm(belongs_to, from = "user_id", to = "id")]
            #[garde(custom(loaded))]
            pub user: BelongsTo<super::user::Entity>,
        }
    "#;
    let dto = generated(derived("Model", source), "Memo from Model, ignore");
    assert!(
        dto.contains("custom(<Model>::__vespera_garde_id_0)"),
        "{dto}"
    );
    assert!(dto.contains("custom(loaded)"), "{dto}");
}

/// A DTO of a DTO must name the first DTO's source to call its functions.
/// Where the crate root cannot name that source (a private module on its
/// path), the first DTO is not told `__no_rule_fns`: its derive writes
/// functions that call the source's, and the second DTO names those.
#[test]
fn a_source_the_crate_root_cannot_name_leaves_the_dto_its_functions() {
    let source =
        "#[derive(vespera::Schema)] pub struct Hid { #[garde(custom(check))] pub n: usize }";
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod first; pub mod open;").unwrap();
    std::fs::write(src.join("first.rs"), format!("mod hidden {{ {source} }}")).unwrap();
    std::fs::write(src.join("open.rs"), source).unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let _call_site = set_test_call_site_module("crate::first");
    for (dsl, opted_out) in [
        ("Kept from crate::first::hidden::Hid", false),
        ("Told from crate::open::Hid", true),
    ] {
        let input: SchemaTypeInput = syn::parse_str(dsl).unwrap();
        let (tokens, _) = generate_schema_type_code(&input, &HashMap::new()).unwrap();
        let dto = tokens.to_string();
        assert!(dto.contains(":: __vespera_garde_n_0"), "{dto}");
        assert_eq!(dto.contains("__no_rule_fns"), opted_out, "{dto}");
    }
}

/// `partial` moves the rules of a field under `inner(..)`. The path of the
/// source's function stands there too: a DTO that keeps functions of its own
/// (its source is one the crate root cannot name) has a derive that writes
/// one for it, as the field shows what the rule takes. (Cycle 2 round 10
/// wrote a closure around the function: the derive wrote none for a path.)
#[test]
fn a_partial_dto_that_keeps_its_functions_names_the_source_s() {
    let source = "#[derive(vespera::Schema)] pub struct Hid { \
                  #[garde(custom(check))] pub n: usize, \
                  #[garde(custom(present))] pub m: Option<usize> }";
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod first; pub mod open;").unwrap();
    std::fs::write(src.join("first.rs"), format!("mod hidden {{ {source} }}")).unwrap();
    std::fs::write(src.join("open.rs"), source).unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let _call_site = set_test_call_site_module("crate::first");
    for (dsl, keeps) in [
        ("Kept from crate::first::hidden::Hid, partial", true),
        ("Told from crate::open::Hid, partial", false),
    ] {
        let input: SchemaTypeInput = syn::parse_str(dsl).unwrap();
        let (tokens, _) = generate_schema_type_code(&input, &HashMap::new()).unwrap();
        let dto = tokens.to_string();
        assert!(
            dto.contains("inner (custom (<") && dto.contains(":: __vespera_garde_n_0))"),
            "{dto}"
        );
        assert!(
            dto.contains("custom (<") && dto.contains(":: __vespera_garde_m_0)"),
            "{dto}"
        );
        // The derive writes the functions, not `schema_type!`.
        assert!(!dto.contains("__vespera_rule_fn"), "{dto}");
        assert_eq!(!derive_writes(tokens).is_empty(), keeps, "{dto}");
    }
}

/// The functions the derive of the struct among `tokens` writes.
fn derive_writes(tokens: TokenStream) -> Vec<String> {
    let file: syn::File = syn::parse2(tokens).unwrap();
    let structs = file.items.into_iter().filter_map(|item| match item {
        syn::Item::Struct(item) => Some(rule_fns(&item.attrs, &item.fields)),
        _ => None,
    });
    structs.flatten().map(|rule| rule.name).collect()
}

/// Cycle 2 round 10: an `ignore`d DTO registered under a `name` derives
/// nothing, yet a DTO can be made of it. Where it must keep functions of its
/// own (a source the crate root cannot name), `schema_type!` writes them
/// itself and the stored entry records them; where it need not, or under a
/// `name` alone, nothing changes.
#[test]
fn a_named_dto_without_a_derive_gets_its_functions_from_schema_type() {
    let source = "#[derive(vespera::Schema)] pub struct Hid { \
                  #[garde(custom(check))] pub n: usize, \
                  #[garde(inner(custom(|v: &u8, _: &()| check(v))))] pub k: Vec<u8> }";
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod first; pub mod open;").unwrap();
    std::fs::write(src.join("first.rs"), format!("mod hidden {{ {source} }}")).unwrap();
    std::fs::write(src.join("open.rs"), source).unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let _call_site = set_test_call_site_module("crate::first");
    let functions = ["__vespera_garde_n_0", "__vespera_garde_k_0"].map(String::from);
    for (dsl, written) in [
        (
            "Kept from crate::first::hidden::Hid, ignore, name = \"KeptDto\"",
            &functions[..],
        ),
        (
            "Told from crate::open::Hid, ignore, name = \"ToldDto\"",
            &[],
        ),
        (
            "Derived from crate::first::hidden::Hid, name = \"DerivedDto\"",
            &[],
        ),
    ] {
        let input: SchemaTypeInput = syn::parse_str(dsl).unwrap();
        let (tokens, metadata) = generate_schema_type_code(&input, &HashMap::new()).unwrap();
        let dto = tokens.to_string();
        let recorded = metadata.map(|metadata| metadata.rule_fns);
        assert_eq!(recorded.unwrap_or_default(), written, "{dsl}");
        assert_eq!(
            dto.contains("__vespera_rule_fn !"),
            !written.is_empty(),
            "{dto}"
        );
        assert_eq!(dto.contains("impl Kept {"), !written.is_empty(), "{dto}");
    }
}

/// A forwarding DTO's derive writes a function for each rule it carries, so
/// none may come with imports around it: a DTO of the DTO was refused ("names
/// an item private to its module") whenever the source module had a glob
/// import of another crate. Rounds 10 to 12 wrote the type of the value into
/// a closure before the walker had run, and a type of the prelude or a
/// primitive is a name the crate does not name; round 13 left it to a rule
/// under `inner(..)`. A path needs no type, and the one type still carried
/// (what a closure calls the elements of an alias' type) is re-rooted like a
/// field's type; where a name of it cannot be placed, the rule is the path.
#[test]
fn a_forwarded_rule_reads_no_glob_import_of_the_source_module() {
    let source = "#[derive(vespera::Schema)] pub struct Hid<T> { \
                  #[garde(custom(check))] pub items: Vec<T>, \
                  #[garde(inner(custom(|v: &Tag, _: &()| check(v))))] pub tags: Tags, \
                  #[garde(inner(custom(|v: &Vec<u8>, _: &()| check(v))))] pub texts: Texts, \
                  #[garde(inner(custom(|v: &u8, _: &()| check(v))))] pub bytes: Vec<u8>, \
                  #[garde(custom(check))] pub n: usize }";
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod first;").unwrap();
    // A rule that is copied (it reads a sibling field) shows what the walker
    // does with a type in this module: the glob import comes with it.
    let copied = "pub struct Copied { \
                  #[garde(custom(|v: &Vec<u8>, _: &()| peer(v, n)))] pub items: Vec<u8>, \
                  #[garde(skip)] pub n: usize }";
    let types = "pub struct Tag; pub type Tags = Vec<Tag>; pub type Texts = Vec<Vec<u8>>;";
    let globs = "use other_crate::prelude::*; use another_crate::*;";
    let hidden = format!("mod hidden {{ {globs} {types} {source} {copied} }}");
    std::fs::write(src.join("first.rs"), hidden).unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let _call_site = set_test_call_site_module("crate::first");
    let dsl = "Walked from crate::first::hidden::Copied";
    let input: SchemaTypeInput = syn::parse_str(dsl).unwrap();
    let (walked, _) = generate_schema_type_code(&input, &HashMap::new()).unwrap();
    let walked = walked.to_string();
    assert!(
        walked.contains("custom ({ use other_crate :: prelude :: * ;"),
        "{walked}"
    );
    let dsl = "Kept from crate::first::hidden::Hid<u8>, partial";
    let input: SchemaTypeInput = syn::parse_str(dsl).unwrap();
    let (tokens, _) = generate_schema_type_code(&input, &HashMap::new()).unwrap();
    let dto = tokens.to_string();
    let path = |field: &str| {
        format!("< crate :: first :: hidden :: Hid < u8 > > :: __vespera_garde_{field}_0")
    };
    let closure = |field: &str, ty: &str| {
        format!(
            "| __vespera_value : & {ty} , __vespera_context | \
             {{ ({}) (__vespera_value , __vespera_context) }}",
            path(field)
        )
    };
    for (field, rule) in [
        ("items", path("items")),
        ("n", path("n")),
        ("bytes", format!("inner (custom ({}))", path("bytes"))),
        (
            "tags",
            format!(
                "inner (custom ({}))",
                closure("tags", "crate :: first :: hidden :: Tag")
            ),
        ),
        (
            "texts",
            format!("inner (custom ({}))", closure("texts", "Vec < u8 >")),
        ),
    ] {
        let rule = if rule.starts_with("inner") {
            rule
        } else {
            format!("custom ({rule})")
        };
        assert!(dto.contains(&format!("inner ({rule})")), "{field}: {dto}");
    }
    assert!(!dto.contains("other_crate"), "{dto}");
    // What a DTO of the DTO names.
    let names = ["items", "tags", "texts", "bytes", "n"];
    assert_eq!(
        derive_writes(tokens),
        names.map(|field| format!("__vespera_garde_{field}_0"))
    );

    // A name nobody can place (two glob imports may supply `Wire`): the path.
    let unplaced = "#[derive(vespera::Schema)] pub struct Open { \
                    #[garde(inner(custom(|v: &Wire, _: &()| check(v))))] pub wires: Wires }";
    let hidden = format!("mod hidden {{ {globs} pub type Wires = Vec<Wire>; {unplaced} }}");
    std::fs::write(src.join("first.rs"), hidden).unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let input: SchemaTypeInput = syn::parse_str("Path from crate::first::hidden::Open").unwrap();
    let (tokens, _) = generate_schema_type_code(&input, &HashMap::new()).unwrap();
    let dto = tokens.to_string();
    let function = "< crate :: first :: hidden :: Open > :: __vespera_garde_wires_0";
    assert!(
        dto.contains(&format!("inner (custom ({function}))")),
        "{dto}"
    );
}
