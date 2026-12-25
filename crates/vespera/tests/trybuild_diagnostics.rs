//! Compile-fail (UI) tests for the macro diagnostics: malformed
//! `#[route(responses = [...])]` and `#[cron("...")]` input — and a
//! `Validated<Json<T>>` payload without `garde::Validate` — must fail at
//! COMPILE time with a clear message — instead of being silently dropped
//! (incomplete OpenAPI) or panicking the `JobScheduler` at application startup.
//!
//! The `.stderr` snapshots are toolchain-sensitive; regenerate with:
//!   TRYBUILD=overwrite cargo test -p vespera --features cron --test trybuild_diagnostics
//!   TRYBUILD=overwrite cargo test -p vespera --features cron-tz --test trybuild_diagnostics
//!   TRYBUILD=overwrite cargo test -p vespera --features mcp --test trybuild_diagnostics
//!   TRYBUILD=overwrite cargo test -p vespera --no-default-features --test trybuild_diagnostics

#[test]
fn ui_diagnostics() {
    let t = trybuild::TestCases::new();
    // `responses` validation lives in `RouteArgs::parse` (always compiled).
    t.compile_fail("tests/ui/route_responses_invalid.rs");
    // A generic `responses` type would be documented by its bare name.
    t.compile_fail("tests/ui/route_responses_generic.rs");
    // A `responses` type without `#[derive(Schema)]` (dangling `$ref`).
    t.compile_fail("tests/ui/route_responses_not_schema.rs");
    // The cron-syntax validator only compiles into the proc-macro under the
    // `cron` feature (enabled transitively by `vespera`'s `cron` feature), so
    // only assert the cron diagnostic when that feature is on.
    #[cfg(feature = "cron")]
    t.compile_fail("tests/ui/cron_invalid.rs");
    // `overlap` values are checked by the attribute parser itself (only
    // reached with `cron`: without it the attribute is the stand-in below).
    #[cfg(feature = "cron")]
    t.compile_fail("tests/ui/cron_invalid_overlap.rs");
    // Without the `cron` feature, `#[vespera::cron]` resolves to a stand-in
    // attribute whose `compile_error!` names the feature.
    #[cfg(not(feature = "cron"))]
    t.compile_fail("tests/ui/cron_needs_feature.rs");
    // `tz` names are looked up in the IANA database under `cron-tz`, and the
    // argument is rejected (naming the feature) without it.
    #[cfg(feature = "cron-tz")]
    t.compile_fail("tests/ui/cron_invalid_tz.rs");
    #[cfg(all(feature = "cron", not(feature = "cron-tz")))]
    t.compile_fail("tests/ui/cron_tz_needs_feature.rs");
    // Without the `mcp` feature nothing serves the tool: the flag names the feature.
    #[cfg(not(feature = "mcp"))]
    t.compile_fail("tests/ui/route_mcp_needs_feature.rs");
    #[cfg(feature = "mcp")]
    t.compile_fail("tests/ui/route_mcp_invalid_name.rs");
    // A `Validated` payload without `garde::Validate` (rule-less struct, enum)
    // reports `AssertValidate`'s `#[diagnostic::on_unimplemented]` message.
    #[cfg(feature = "validation")]
    t.compile_fail("tests/ui/validated_payload_without_validate.rs");
    // A valid `pattern` the validator cannot compile (over the size limit the
    // macro and the runtime share): rejected at expansion, the field named.
    #[cfg(feature = "validation")]
    t.compile_fail("tests/ui/schema_pattern_too_large.rs");
    // Without the (default-on) `multipart` feature, `#[derive(Multipart)]`
    // resolves to a stand-in derive whose `compile_error!` names the feature.
    #[cfg(not(feature = "multipart"))]
    t.compile_fail("tests/ui/multipart_needs_feature.rs");
    // Two fields resolving to one multipart field name.
    #[cfg(feature = "multipart")]
    t.compile_fail("tests/ui/multipart_duplicate_field.rs");
    // Two `#[derive(Schema)]` items named `Dup`: the duplicate-name error comes
    // alone, without a missing-`Schema` cascade from the second derive.
    t.compile_fail("tests/ui/schema_duplicate_name.rs");
    // A codec whose wire shape is unknown and has no `value_type`: the error
    // is spanned on the `#[serde(with = "..")]` attribute.
    t.compile_fail("tests/ui/codec_unknown_shape.rs");
    // A bare `Map` of serde_json imported in one module does not exempt another
    // module's user `Map` (the derive asserts its `Schema`).
    t.compile_fail("tests/ui/schema_bare_map_user_module.rs");
    // An alias a derive's module inherits through `use super::*;` is refused
    // with a spanned error naming the import, not followed silently.
    t.compile_fail("tests/ui/schema_glob_inherited_alias.rs");
    t.compile_fail("tests/ui/schema_glob_unfollowed_map.rs");
    // A `type` alias of another crate: the error says to write the type out.
    t.compile_fail("tests/ui/schema_alias_of_another_crate.rs");
    t.compile_fail("tests/ui/schema_cfg_serde_alias_pair.rs");
    // An error inside a copied `#[garde(..)]` rule points at the `schema_type!`
    // that emitted it, on a first walk and on a reused one alike.
    #[cfg(feature = "validation")]
    t.compile_fail("tests/ui/schema_type_garde_rule_error.rs");
    // With a source that derives `Schema` the rule is not copied: the error is
    // reported once, in the source file, on the rule itself.
    #[cfg(feature = "validation")]
    t.compile_fail("tests/ui/schema_type_garde_rule_fn_error.rs");
    // A refused derive still writes the functions its DTOs name: its error
    // comes alone, without an E0599 per rule and DTO.
    #[cfg(feature = "validation")]
    t.compile_fail("tests/ui/schema_type_garde_rule_fn_refused_derive.rs");
    // A closure rule is not parsed before its function is written: one whose
    // body is not an expression is reported by rustc, beside garde's error.
    #[cfg(feature = "validation")]
    t.compile_fail("tests/ui/schema_garde_rule_fn_not_an_expression.rs");
}
