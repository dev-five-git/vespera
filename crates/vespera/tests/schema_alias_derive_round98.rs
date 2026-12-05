//! The derive is `v1`s `Page`, a same-named struct without the derive in `v2`'s
//! module does not hide `v1`s own alias (R98-M4-H1).
#![deny(warnings)]

/// The derive is `v1`'s `Page`, and `v2` has a same-named struct without the
/// derive: `v1`'s `sj` alias still applies to `sj::Map`.
#[allow(dead_code)]
pub mod v1 {
    use vespera::Schema;
    use vespera::serde_json as sj;

    #[derive(Schema)]
    pub struct Page {
        pub extra: sj::Map<String, u8>,
    }
}

#[allow(dead_code)]
pub mod v2 {
    pub struct Page;
}

#[test]
fn a_same_named_struct_without_derive_keeps_the_derive_modules_alias() {
    let schema = vespera::schema!(v1::Page);
    let properties = schema.properties.as_ref().expect("properties");
    let extra = vespera::serde_json::to_value(&properties["extra"]).expect("schema serializes");
    assert_eq!(extra["type"], "object", "{extra}");
}
