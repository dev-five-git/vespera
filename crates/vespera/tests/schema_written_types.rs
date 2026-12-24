//! Types a `macro_rules!` of another file writes are read where it is called: the
//! names in their fields are those of the calling module, and the types it calls by one
//! name in two modules are two. Before, their fields were documented as any value
//! (`{}`), a `schema_type!` of a bare name did not compile, and neither did a use of the
//! two.

// First: a `schema!` knows the types that are expanded before it.
#[path = "schema_written_types/models.rs"]
mod models;

#[path = "schema_written_types/first.rs"]
mod first;
#[path = "schema_written_types/macros.rs"]
mod macros;
#[path = "schema_written_types/second.rs"]
mod second;

use serde_json::{Value, json};

trait IntoJson: serde::Serialize + Sized {
    fn into_json(self) -> Value {
        serde_json::to_value(self).unwrap()
    }
}
impl<T: serde::Serialize> IntoJson for T {}

fn reference(name: &str) -> Value {
    json!({ "$ref": format!("#/components/schemas/{name}") })
}

#[test]
fn the_types_of_a_macro_are_read_where_it_is_called() {
    let modules = [
        (first::schemas(), "boss", "Owner", "FirstPage"),
        (second::schemas(), "lead", "Member", "SecondPage"),
    ];
    for ([page, dto, pages], field, model, name) in modules {
        // `Lead` and `Boss` are names the calling module imports a model by.
        assert_eq!(page["properties"][field], reference(model), "{page}");
        assert_eq!(dto["properties"][field], reference(model), "{dto}");
        assert!(dto["properties"].get("secret").is_none(), "{dto}");
        // `Page` is the one of the module.
        let all = &pages["properties"]["all"];
        assert_eq!(all["items"], reference(name), "{pages}");
    }
}

/// The types themselves are what the macros wrote.
#[test]
fn the_types_convert() {
    let [ann, level] = [json!({ "name": "Ann" }), json!({ "level": 3 })];
    let of_first = [
        json!({ "id": 7, "boss": ann }),
        json!({ "all": [{ "no": 1, "boss": ann }] }),
    ];
    assert_eq!(first::values(), of_first);
    let of_second = [
        json!({ "id": 7, "lead": level }),
        json!({ "all": [{ "no": 1, "lead": level }] }),
    ];
    assert_eq!(second::values(), of_second);
}
