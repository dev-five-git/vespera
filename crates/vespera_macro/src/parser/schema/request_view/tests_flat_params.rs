//! Round-70 regression tests: a generic item's flattened type parameter is read
//! through its use-site argument, and a bare parameter name is never resolved
//! to a documented item of the same name. A sidecar of `request_view` (helpers
//! from `tests`).

use std::collections::HashMap;

use super::test_support::{flat_kinds, item_differs, kinds_by_ident, sources_of};
use super::*;

fn items(sources: &[&str]) -> Vec<syn::Item> {
    sources
        .iter()
        .map(|src| syn::parse_str(src).unwrap())
        .collect()
}

/// The kind of the type `ty` written in an empty generic scope.
fn kind_of(flat: &FlatKinds, ty: &str) -> Option<FlatKind> {
    flat.type_kind(&syn::parse_str(ty).unwrap(), &syn::Generics::default())
}

/// `struct Holds<T> { id: u8, #[serde(flatten)] x: T }` over a map reads every
/// key, so `Outer`'s flattened `Page` no longer shares its keys with a
/// closed-form struct: the parent differs (an `Input` view is needed).
#[test]
fn generic_struct_flattening_a_map_argument_reads_every_key() {
    let items = items(&[
        "struct Holds<T> { id: u8, #[serde(flatten)] x: T }",
        "struct Page { page: u32 }",
        "struct Outer { #[serde(flatten)] h: Holds<HashMap<String, String>>, #[serde(flatten)] p: Page }",
    ]);
    let flat = flat_kinds(&sources_of(&items));
    assert_eq!(
        kind_of(&flat, "Holds<HashMap<String, String>>"),
        Some(FlatKind::Map)
    );
    assert_eq!(
        kind_of(&flat, "Holds<Page>"),
        Some(FlatKind::Leaves { known_keys: true })
    );
    assert!(item_differs(&items[2], &flat));
}

/// Named alone, a generic type reads what the default of its parameter reads; with
/// an argument, what that one does.
#[test]
fn a_parameter_left_out_reads_like_its_default() {
    let items = items(&[
        "struct Holds<T = HashMap<String, String>> { id: u8, #[serde(flatten)] x: T }",
        "struct Is<T = HashMap<String, String>>(T);",
        "struct Page { page: u32 }",
        "struct Outer { #[serde(flatten)] h: Holds, #[serde(flatten)] p: Page }",
        "struct Closed { #[serde(flatten)] h: Holds<Page>, #[serde(flatten)] p: Page }",
        "struct Alone { #[serde(flatten)] h: Is, #[serde(flatten)] p: Page }",
    ]);
    let flat = flat_kinds(&sources_of(&items));
    let map = Some(FlatKind::Map);
    for (ty, kind) in [
        ("Holds", map),
        ("Holds<Page>", Some(FlatKind::Leaves { known_keys: true })),
        ("Is", map),
        ("Is<Page>", None),
        ("Is<HashMap<String, u8>>", map),
    ] {
        assert_eq!(kind_of(&flat, ty), kind, "{ty}");
    }
    let differs = |item: usize| item_differs(&items[item], &flat);
    assert_eq!([3, 4, 5].map(differs), [true, false, true]);
}

/// The argument is the parameter's position among the generic arguments: in
/// `Named<A, T>` the map argument is `T`, not `A`.
#[test]
fn named_parameter_argument_is_taken_by_position() {
    let items = items(&[
        "struct Named<A, T> { a: A, #[serde(flatten)] x: T }",
        "struct Page { page: u32 }",
    ]);
    let flat = flat_kinds(&sources_of(&items));
    assert_eq!(
        kind_of(&flat, "Named<u8, HashMap<String, u8>>"),
        Some(FlatKind::Map)
    );
    assert_eq!(
        kind_of(&flat, "Named<HashMap<String, u8>, Page>"),
        Some(FlatKind::Leaves { known_keys: true })
    );
}

/// Serde agrees with the classification: the flattened map of `Holds` reads
/// the `page` key of `Page` as a string, so the integer is rejected.
#[test]
fn serde_rejects_the_key_a_flattened_map_argument_reads() {
    #[derive(serde::Deserialize)]
    #[allow(dead_code)]
    struct SerdeHolds<T> {
        id: u8,
        #[serde(flatten)]
        x: T,
    }
    #[derive(serde::Deserialize)]
    #[allow(dead_code)]
    struct SerdePage {
        page: u32,
    }
    #[derive(serde::Deserialize)]
    #[allow(dead_code)]
    struct SerdeOuter {
        #[serde(flatten)]
        h: SerdeHolds<HashMap<String, String>>,
        #[serde(flatten)]
        p: SerdePage,
    }
    assert!(serde_json::from_str::<SerdeOuter>(r#"{"id":1,"page":2}"#).is_err());
}

/// The parameter `T` of `Holds<T>` is not the documented `struct T` that
/// flattens a map: `Holds<Page>` leaves its keys in the buffer, and `Outer`
/// (with no `deny_unknown_fields`) does not differ.
#[test]
fn own_parameter_is_not_a_documented_item_of_its_name() {
    let items = items(&[
        "struct T { #[serde(flatten)] m: HashMap<String, u8> }",
        "struct Holds<T> { #[serde(flatten)] x: T }",
        "struct Wrap<T>(T);",
        "struct Page { page: u32 }",
        "struct Other { other: u8 }",
        "struct Outer { #[serde(flatten)] h: Holds<Page>, #[serde(flatten)] o: Other }",
        "struct Bare { #[serde(flatten)] w: Wrap<Page>, #[serde(flatten)] o: Other }",
    ]);
    let kinds = kinds_by_ident(&items);
    assert_eq!(kinds.get("T"), Some(&FlatKind::Map));
    assert_eq!(
        kinds.get("Holds"),
        Some(&FlatKind::Leaves { known_keys: true })
    );
    assert_eq!(kinds.get("Wrap"), None);
    let flat = flat_kinds(&sources_of(&items));
    assert!(!item_differs(&items[5], &flat));
    assert!(!item_differs(&items[6], &flat));
}

/// `Holds<T>` flattens a `Base` beside its parameter: `Base` takes its own key
/// and the parameter reads the rest, so the map argument still reads every
/// key of `Outer` (serde routes `page` into the `HashMap`, which rejects an
/// integer). The parameter member is found among the flattened ones, not as
/// the only one.
#[test]
fn flattened_parameter_beside_another_flattened_member_reads_every_key() {
    let items = items(&[
        "struct Base { id: u8 }",
        "struct Holds<T> { #[serde(flatten)] base: Base, #[serde(flatten)] x: T }",
        "struct Page { page: u32 }",
        "struct Outer { #[serde(flatten)] h: Holds<HashMap<String, String>>, #[serde(flatten)] p: Page }",
    ]);
    let flat = flat_kinds(&sources_of(&items));
    assert_eq!(
        kind_of(&flat, "Holds<HashMap<String, String>>"),
        Some(FlatKind::Map)
    );
    assert!(item_differs(&items[3], &flat));
}

/// Serde agrees with the classification above: the integer `page` is rejected
/// by the map that `Holds`' parameter flattens beside `Base`.
#[test]
fn serde_rejects_the_key_read_by_a_parameter_beside_another_flattened_member() {
    #[derive(serde::Deserialize)]
    #[allow(dead_code)]
    struct SerdeBase {
        id: u8,
    }
    #[derive(serde::Deserialize)]
    #[allow(dead_code)]
    struct SerdeHolds<T> {
        #[serde(flatten)]
        base: SerdeBase,
        #[serde(flatten)]
        x: T,
    }
    #[derive(serde::Deserialize)]
    #[allow(dead_code)]
    struct SerdePage {
        page: u32,
    }
    #[derive(serde::Deserialize)]
    #[allow(dead_code)]
    struct SerdeOuter {
        #[serde(flatten)]
        h: SerdeHolds<HashMap<String, String>>,
        #[serde(flatten)]
        p: SerdePage,
    }
    assert!(serde_json::from_str::<SerdeOuter>(r#"{"id":1,"page":2}"#).is_err());
}

/// Two parameter members have no single map argument, so the item keeps its
/// own (documented limit) kind rather than a per-member guess.
#[test]
fn two_flattened_parameters_have_no_single_argument() {
    let items = items(&["struct Two<A, T> { #[serde(flatten)] a: A, #[serde(flatten)] x: T }"]);
    let flat = flat_kinds(&sources_of(&items));
    assert_eq!(
        kind_of(&flat, "Two<u8, HashMap<String, u8>>"),
        Some(FlatKind::Leaves { known_keys: true })
    );
}
