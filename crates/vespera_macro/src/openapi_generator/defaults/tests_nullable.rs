//! `#[schema(default = "...")]` literals of a nullable string property
//! (round-46 R46-MR3-L1): `null` is the JSON null there, as it is for the other
//! nullable types, while a non-nullable string keeps the literal text.

use serde_json::Value;
use vespera_core::schema::{Schema, SchemaRef};

use super::*;

fn nullable_string() -> SchemaRef {
    let mut schema = Schema::string();
    schema.nullable = Some(true);
    SchemaRef::Inline(Box::new(schema))
}

#[test]
fn null_literal_on_a_nullable_string_is_json_null() {
    assert_eq!(
        schema_default_value(Some(&nullable_string()), "null".to_string()),
        Value::Null
    );
}

#[test]
fn null_literal_on_a_plain_string_stays_text() {
    let property = SchemaRef::Inline(Box::new(Schema::string()));
    assert_eq!(
        schema_default_value(Some(&property), "null".to_string()),
        Value::String("null".to_string())
    );
}

#[test]
fn other_literal_on_a_nullable_string_stays_text() {
    assert_eq!(
        schema_default_value(Some(&nullable_string()), "none".to_string()),
        Value::String("none".to_string())
    );
}
