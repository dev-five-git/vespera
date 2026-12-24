//! A crate of more types than one thread is worth has its components built by
//! worker threads; a small one builds them on the calling thread.

use std::{collections::BTreeMap, ops::Range};

use vespera_core::schema::Schema;

use crate::{
    metadata::CollectedMetadata,
    openapi_generator::{
        tests_accuracy::{generate, route, schema, stored},
        workers::PARALLEL_THRESHOLD,
    },
};

/// The components of a crate with four types for each of `areas`: one with a
/// request view of its own, one that has one for naming it, one whose views are
/// the same and one no request reaches.
fn components(areas: Range<usize>) -> BTreeMap<String, Schema> {
    let mut metadata = CollectedMetadata::new();
    let mut storage = Vec::new();
    for area in areas {
        for (name, fields) in [
            (
                "User",
                "#[serde(skip_deserializing)] id: u8, name: Option<String>".to_owned(),
            ),
            (
                "Page",
                format!("users: Vec<User{area}>, #[serde(flatten)] meta: Meta{area}"),
            ),
            ("Meta", "total: u8".to_owned()),
            ("Report", "note: Option<String>".to_owned()),
        ] {
            let name = format!("{name}{area}");
            let definition = format!("struct {name} {{ {fields} }}");
            metadata.structs.push(schema(&name, &definition));
        }
        let handler = format!("save{area}");
        metadata.routes.push(route(&format!("/{area}"), &handler));
        let signature = format!("fn {handler}(body: Json<Page{area}>) -> Json<Page{area}>");
        storage.push(stored(&handler, &signature));
    }
    generate(&metadata, &storage)
        .components
        .unwrap()
        .schemas
        .unwrap()
}

#[test]
fn a_large_crate_has_the_components_of_its_areas() {
    let areas = PARALLEL_THRESHOLD;
    let whole = components(0..areas);
    let each: BTreeMap<String, Schema> = (0..areas)
        .flat_map(|area| components(area..area + 1))
        .collect();
    let named = |name: &str| whole.contains_key(name);
    assert!(named("User7Input") && named("Page7Input"));
    assert!(!named("Meta7Input") && !named("Report7Input"));
    assert_eq!(
        serde_json::to_value(&whole).unwrap(),
        serde_json::to_value(&each).unwrap()
    );
}
