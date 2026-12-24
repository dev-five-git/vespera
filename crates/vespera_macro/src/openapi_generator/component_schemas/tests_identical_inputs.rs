//! [`without_identical_inputs`]: an input view whose serialization equals its
//! response view's is dropped; one that does not serialize matches only a
//! response view that does not serialize either.

use rstest::rstest;
use vespera_core::schema::Schema;

use super::*;

/// The input names of one documented `struct A { note: Option<String> }`
/// (its request view differs: `AInput`).
fn input_names_of_a() -> request_view::InputNames {
    let item: syn::Item = syn::parse_quote!(
        struct A {
            note: Option<String>,
        }
    );
    let sources = [request_view::ViewSource {
        name: "A",
        rust_ident: None,
        scoped_keys: Vec::new(),
        item: &item,
    }];
    let names = request_view::compute_input_names(&sources, &BTreeSet::from(["A".to_owned()]));
    assert_eq!(names.get("A").map(String::as_str), Some("AInput"));
    names
}

fn unserializable() -> Schema {
    Schema {
        minimum: Some(f64::NAN),
        ..Schema::default()
    }
}

#[rstest]
#[case::equal(Some(Schema::string()), Some(Schema::string()), true)]
#[case::different(Some(Schema::string()), Some(Schema::integer()), false)]
#[case::both_unserializable(Some(unserializable()), Some(unserializable()), true)]
#[case::response_unserializable(Some(unserializable()), Some(Schema::string()), false)]
#[case::input_unserializable(Some(Schema::string()), Some(unserializable()), false)]
#[case::input_missing(Some(Schema::string()), None, false)]
#[case::component_missing(None, Some(Schema::string()), false)]
fn identical_inputs_are_dropped(
    #[case] component: Option<Schema>,
    #[case] input: Option<Schema>,
    #[case] dropped: bool,
) {
    let names = input_names_of_a();
    let schemas: BTreeMap<String, Schema> = [("A", component), ("AInput", input)]
        .into_iter()
        .filter_map(|(name, schema)| Some((name.to_owned(), schema?)))
        .collect();
    let reduced = without_identical_inputs(&names, &schemas);
    assert_eq!(reduced.is_some(), dropped);
    if let Some(reduced) = reduced {
        assert!(reduced.get("A").is_none());
    }
}

/// `input_names` hands each documented type its own scoped registry keys
/// (`crate::models::A`), so the request view is named under them as well.
#[test]
fn input_names_register_scoped_keys() {
    let mut metadata = crate::metadata::CollectedMetadata::new();
    metadata.structs.push(crate::metadata::StructMetadata::new(
        "A".to_owned(),
        "struct A { note: Option<String> }".to_owned(),
    ));
    let scoped = [
        ScopedRustIdent {
            keys: vec!["crate::models::A".to_owned(), "models::A".to_owned()],
            name: "A",
            definition: "struct A { note: Option<String> }",
        },
        ScopedRustIdent {
            keys: vec!["crate::other::B".to_owned()],
            name: "B",
            definition: "struct B;",
        },
    ];
    let known = HashSet::from(["A"]);
    let names = input_names(&metadata, &known, &scoped, &[true]);
    assert_eq!(names.get("A").map(String::as_str), Some("AInput"));
    assert_eq!(
        names.get("crate::models::A").map(String::as_str),
        Some("AInput")
    );
    assert_eq!(names.get("models::A").map(String::as_str), Some("AInput"));
    assert!(names.get("crate::other::B").is_none());
}
