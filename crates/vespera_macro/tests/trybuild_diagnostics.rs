//! Compile-fail (UI) tests for the user-facing `vespera_macro` diagnostics.
//!
//! Each case locks the message AND the span of a `syn::Error` the macros emit
//! for misuse, so a regression to a silent drop, a panic, or a span pointing
//! at `call_site` shows up as a `.stderr` diff. The snapshots are
//! toolchain-sensitive; regenerate with:
//!   TRYBUILD=overwrite cargo test -p vespera_macro --test trybuild_diagnostics

#[test]
fn ui_diagnostics() {
    let t = trybuild::TestCases::new();
    // `#[route]`
    t.compile_fail("tests/ui/route_duplicate_args.rs");
    t.compile_fail("tests/ui/route_fn_signature.rs");
    t.compile_fail("tests/ui/route_status_invalid.rs");
    t.compile_fail("tests/ui/route_headers_invalid.rs");
    t.compile_fail("tests/ui/route_path_invalid.rs");
    t.compile_fail("tests/ui/route_path_extractor_mismatch.rs");
    t.compile_fail("tests/ui/route_multiple_attributes.rs");
    // `vespera!`
    t.compile_fail("tests/ui/vespera_args_invalid.rs");
    t.compile_fail("tests/ui/export_app_dir_invalid.rs");
    t.compile_fail("tests/ui/export_app_duplicate_name.rs");
    t.compile_fail("tests/ui/vespera_security_servers_invalid.rs");
    t.compile_fail("tests/ui/vespera_oauth2_security_invalid.rs");
    // `#[derive(Schema)]`
    t.compile_fail("tests/ui/schema_assertion_missing_custom.rs");
    t.pass("tests/ui/schema_assertion_schema_any.rs");
    t.compile_fail("tests/ui/schema_assertion_any_value_type.rs");
    t.pass("tests/ui/schema_assertion_serde_json_value.rs");
    t.pass("tests/ui/schema_assertion_uses_its_types.rs");
    t.compile_fail("tests/ui/schema_default_unresolvable.rs");
    t.compile_fail("tests/ui/schema_attr_invalid.rs");
    t.compile_fail("tests/ui/schema_glob_inherited_tuple.rs");
    t.compile_fail("tests/ui/schema_glob_inherited_variant.rs");
    t.pass("tests/ui/schema_glob_intermediate_shadow.rs");
    t.compile_fail("tests/ui/schema_glob_cfg_shadow.rs");
    t.compile_fail("tests/ui/schema_cfg_twin_map.rs");
    t.compile_fail("tests/ui/schema_cfg_decider_nested.rs");
    t.compile_fail("tests/ui/schema_cfg_decider_block.rs");
    t.compile_fail("tests/ui/schema_cfg_glob_decider.rs");
    // `schema!` / `schema_type!`
    t.compile_fail("tests/ui/schema_macro_omit_and_pick.rs");
    t.compile_fail("tests/ui/schema_type_bare_missing.rs");
    t.compile_fail("tests/ui/schema_type_params_invalid.rs");
    t.compile_fail("tests/ui/schema_type_unknown_field.rs");
    t.compile_fail("tests/ui/schema_type_imported_source_field.rs");
    t.compile_fail("tests/ui/schema_type_conflicting_refs.rs");
    t.compile_fail("tests/ui/schema_type_raw_garde_peer.rs");
    t.compile_fail("tests/ui/schema_type_dropped_field.rs");
}
