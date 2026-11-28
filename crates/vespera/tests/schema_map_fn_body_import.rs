//! A bare `Map` imported inside a function body
//! (`fn build() { use vespera::serde_json::Map; .. }`) is serde_json's `Map`,
//! a JSON object: the import scan reads block-level `use` items too, so the
//! leaf is exempt from the `Schema` assertion (R46-MR4-M2). The test body is
//! the check: the derive only compiles when that leaf is exempt, since
//! `serde_json::Map` has no `Schema` impl of its own.
#![deny(warnings)]

#[test]
fn bare_map_imported_in_a_fn_body_is_exempt_from_the_schema_assertion() {
    use vespera::Schema;
    use vespera::serde_json::Map;

    #[allow(dead_code)]
    #[derive(Schema)]
    struct Settings {
        extra: Map<String, u8>,
    }

    assert!(std::mem::size_of::<Settings>() > 0);
}
