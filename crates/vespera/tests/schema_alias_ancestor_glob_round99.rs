//! A module globbing an ancestor by its path (`use crate::a::*;`) sees the alias
//! that ancestor binds, so `Map` is serde_json-free `BTreeMap` there, not a
//! missing `Schema` bound (R99-S-5).
#![deny(warnings)]

#[allow(dead_code)]
pub mod a {
    use std::collections::BTreeMap as Map;

    pub mod b {
        use crate::a::*;
        use vespera::Schema;

        #[derive(Schema)]
        pub struct GlobbedPage {
            pub m: Map<String, u8>,
        }
    }
}

#[test]
fn a_glob_of_an_ancestor_by_path_reaches_its_alias() {
    let schema = vespera::schema!(a::b::GlobbedPage);
    let properties = schema.properties.as_ref().expect("properties");
    let m = vespera::serde_json::to_value(&properties["m"]).expect("schema serializes");
    assert_eq!(m["type"], "object", "{m}");
    assert_eq!(m["additionalProperties"]["format"], "uint8", "{m}");
}
