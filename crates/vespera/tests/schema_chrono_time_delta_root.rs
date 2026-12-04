//! A chrono `TimeDelta` spelled through vespera's re-export of chrono
//! (`vespera::chrono::TimeDelta`, or an alias of `vespera::chrono` such as
//! `c::TimeDelta`) is documented as chrono's `(secs, nanos)` tuple and
//! compiles without a `Schema` impl for `TimeDelta` (R84-MR4-M1): the
//! conversion and the leaf assertion both recognise the vespera-rooted path,
//! where they used to require a bare `chrono` root.
#![deny(warnings)]

use vespera::Schema;
use vespera::chrono as c;

#[derive(Schema)]
pub struct Trip {
    pub total: vespera::chrono::TimeDelta,
    pub legs: c::TimeDelta,
}

fn documented(schema: &vespera::schema::Schema, name: &str) -> serde_json::Value {
    let properties = schema.properties.as_ref().expect("properties");
    serde_json::to_value(&properties[name]).expect("schema serializes")
}

#[test]
fn vespera_rooted_time_delta_is_the_chrono_tuple() {
    let trip = vespera::schema!(Trip);
    let total = documented(&trip, "total");
    assert_eq!(total["type"], "array", "{total}");
    assert_eq!(total["prefixItems"][0]["format"], "int64", "{total}");
    assert_eq!(total["prefixItems"][1]["format"], "int32", "{total}");
    assert_eq!(total["prefixItems"][1]["maximum"], 999_999_999.0, "{total}");
}

#[test]
fn aliased_vespera_chrono_time_delta_documents_the_same_tuple() {
    let trip = vespera::schema!(Trip);
    assert_eq!(documented(&trip, "legs"), documented(&trip, "total"));
}
