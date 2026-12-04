//! A model that writes `sj::Map` / `sj::Value` through `use vespera::serde_json
//! as sj;` (R83-AL-1): the stored field text is re-emitted by `schema_type!`,
//! so it must name the crate through vespera (`vespera::serde_json::Map`), not
//! the bare `serde_json` that a crate depending only on vespera does not have.
//! The DTO compiles and documents the map and the value like the model does.
//! This file is a compile smoke test. This crate has serde_json as a normal
//! dependency, so the bare spelling would compile here too: the spelling
//! itself is pinned by the `vespera_macro` unit test
//! `generate_type::tests_alias_rooted` (R84-P4-L1).
#![deny(warnings)]

use serde::{Deserialize, Serialize};
use vespera::serde_json as sj;
use vespera::{Schema, schema_type};

#[derive(Serialize, Deserialize, Clone, Schema)]
pub struct Model {
    pub id: u32,
    pub extra: sj::Map<String, sj::Value>,
    pub data: sj::Value,
}

schema_type!(ModelDto from Model);

#[test]
fn schema_type_dto_of_a_vespera_rooted_alias_compiles_and_converts() {
    let dto = ModelDto::from(Model {
        id: 1,
        extra: sj::Map::new(),
        data: sj::Value::Null,
    });
    assert_eq!(dto.id, 1);
}

#[test]
fn schema_type_dto_documents_the_aliased_map_and_value() {
    let schema = vespera::schema!(ModelDto);
    let properties = schema.properties.as_ref().expect("properties");
    let extra = serde_json::to_value(&properties["extra"]).expect("schema serializes");
    assert_eq!(extra["type"], "object", "{extra}");
}
