//! Per-invocation namespacing of `vespera!`'s build files.
//!
//! A crate may call `vespera!` more than once with DIFFERENT settings (e.g.
//! a default app and an admin app with their own `dir` / `title` /
//! `openapi`).  Every invocation persists a route cache plus two spec
//! sidecars under `target/vespera/`; when those were keyed by crate name
//! alone, the invocations overwrote each other's files on every build — the
//! cache never hit (each expansion found the other invocation's config) and
//! the generated `include_str!` of the shared embed sidecar only picked up
//! the right spec because rustc happens to expand it before the next
//! `vespera!` rewrites the file.
//!
//! The tag mixes the crate name with a hash of the invocation's own
//! normalized settings (`cache::hash_invocation_settings`), so distinct
//! invocations get distinct files while identical invocations (e.g. the same
//! router built with and without a layer) still share one.

use std::hash::{Hash, Hasher};

use crate::router_codegen::ProcessedVesperaInput;

use super::{
    cache::hash_invocation_settings, path_utils::current_crate_tag, stable_hash::feed_str,
};

/// File-name tag (`<crate>-<16 hex>`) for one `vespera!` invocation's
/// route cache (`routes-<tag>.cache`) and spec sidecars (content-addressed
/// `vespera_spec-<tag>-<16 hex>.json`, `openapi_pretty-<tag>-<16 hex>.json`,
/// `vespera_gzip-<tag>-<16 hex>.bin`).
///
/// Depends only on the macro arguments as written
/// ([`ProcessedVesperaInput::literal_hash`]) — never on disk contents (merged
/// child specs) or the environment (`CARGO_PKG_VERSION`, `VESPERA_*`,
/// `CARGO_PKG_DESCRIPTION`), which the cache key already covers — so a file
/// keeps its name across builds (and crate version bumps, whose superseded
/// files were never pruned) as long as the invocation itself is unchanged.
/// An input built in code (no literal hash) hashes its settings instead.
///
/// With `merge = [..]` the call-site file joins the tag: merge paths resolve
/// through that file's `use` aliases (`cache::MergeSpecCache`), so the same
/// literal in two files can merge different apps — sharing one tag, their
/// caches ping-ponged and one invocation's sidecar write pruned the other's
/// `include_str!` target.
pub(super) fn invocation_tag(processed: &ProcessedVesperaInput) -> String {
    invocation_tag_at(
        processed,
        proc_macro2::Span::call_site().local_file().as_deref(),
    )
}

fn invocation_tag_at(
    processed: &ProcessedVesperaInput,
    call_site: Option<&std::path::Path>,
) -> String {
    // The tag names the route cache and the spec sidecars, so it is hashed with
    // the fixed FNV-1a of `stable_hash` (R57-MR6-L1).
    let mut hasher = super::stable_hash::StableHasher::new();
    feed_str(&mut hasher, "vespera:invocation:v1");
    match processed.literal_hash {
        Some(literal) => hasher.write_u64(literal),
        None => hash_invocation_settings(processed, &mut hasher),
    }
    if !processed.merge.is_empty() {
        // Kept on `Path`'s own `Hash` (std's component stream): feeding it
        // explicitly would rename every merging invocation's files once.
        call_site.hash(&mut hasher);
    }
    format!("{}-{:016x}", current_crate_tag(), hasher.finish())
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::env_access::test_env;

    fn base() -> ProcessedVesperaInput {
        ProcessedVesperaInput {
            folder_name: "routes".to_string(),
            ..ProcessedVesperaInput::default()
        }
    }

    /// The tag follows the arguments as written: a version / title filled
    /// in from the environment (`CARGO_PKG_VERSION` bumps) keeps the tag.
    #[test]
    fn tag_ignores_environment_fallbacks() {
        let tag = |tokens: proc_macro2::TokenStream| {
            let input: crate::router_codegen::AutoRouterInput = syn::parse2(tokens).unwrap();
            invocation_tag(&crate::router_codegen::process_vespera_input(input))
        };
        let v1 = {
            let _guard = test_env::set_var("CARGO_PKG_VERSION", "1.0.0");
            tag(quote::quote!(dir = "routes"))
        };
        let v2 = {
            let _guard = test_env::set_var("CARGO_PKG_VERSION", "2.0.0");
            tag(quote::quote!(dir = "routes"))
        };
        assert_eq!(v1, v2);
        assert_ne!(v1, tag(quote::quote!(dir = "admin")));
    }

    #[test]
    fn tag_is_crate_prefixed_and_deterministic() {
        let _guard = test_env::set_var("CARGO_PKG_NAME", "demo-crate");
        let tag = invocation_tag(&base());
        let hash = tag.strip_prefix("demo-crate-").expect("crate prefix");
        assert_eq!(hash.len(), 16);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(tag, invocation_tag(&base()));
    }

    #[rstest]
    #[case::dir(ProcessedVesperaInput { folder_name: "admin_routes".to_string(), ..base() })]
    #[case::title(ProcessedVesperaInput { title: Some("Admin".to_string()), ..base() })]
    #[case::version(ProcessedVesperaInput { version: Some("2.0.0".to_string()), ..base() })]
    #[case::openapi(ProcessedVesperaInput { openapi_file_names: vec!["admin.json".to_string()], ..base() })]
    #[case::spec_url(ProcessedVesperaInput { spec_url: Some("/openapi.json".to_string()), ..base() })]
    #[case::docs_url(ProcessedVesperaInput { docs_url: Some("/docs".to_string()), ..base() })]
    #[case::servers(ProcessedVesperaInput {
        servers: Some(vec![vespera_core::openapi::Server {
            url: "https://api.example.com".to_string(),
            description: None,
            variables: None,
        }]),
        ..base()
    })]
    #[case::merge(ProcessedVesperaInput { merge: vec![syn::parse_quote!(child::ChildApp)], ..base() })]
    fn differing_settings_get_distinct_tags(#[case] other: ProcessedVesperaInput) {
        assert_ne!(invocation_tag(&base()), invocation_tag(&other));
    }

    /// The call-site file splits the tag of a merging invocation only.
    #[test]
    fn merging_tags_follow_the_call_site_file() {
        let merging = ProcessedVesperaInput {
            merge: vec![syn::parse_quote!(Admin)],
            ..base()
        };
        let a = Some(std::path::Path::new("src/a.rs"));
        let b = Some(std::path::Path::new("src/b.rs"));
        assert_ne!(
            invocation_tag_at(&merging, a),
            invocation_tag_at(&merging, b)
        );
        assert_eq!(
            invocation_tag_at(&merging, a),
            invocation_tag_at(&merging, a)
        );
        assert_eq!(invocation_tag_at(&base(), a), invocation_tag_at(&base(), b));
    }

    /// The tag must not move with inputs the cache key tracks separately —
    /// otherwise every description edit would orphan the old files.
    #[test]
    fn tag_ignores_package_description() {
        let before = {
            let _guard = test_env::set_var("CARGO_PKG_DESCRIPTION", "first");
            invocation_tag(&base())
        };
        let _guard = test_env::set_var("CARGO_PKG_DESCRIPTION", "second");
        assert_eq!(before, invocation_tag(&base()));
    }
}

#[cfg(test)]
mod pinned_tests {
    use super::*;

    /// The literal-argument tag digest is pinned to the fixed FNV-1a stream
    /// (R90-MR6-L1): the version tag string, then the literal's `u64`.
    #[test]
    fn literal_digest_is_pinned_to_the_fixed_fnv1a_stream() {
        let processed = ProcessedVesperaInput {
            literal_hash: Some(0x1223_e418_d56f_39bd),
            ..ProcessedVesperaInput::default()
        };
        assert!(
            invocation_tag_at(&processed, None).ends_with("-d85a58f8823ead8a"),
            "{}",
            invocation_tag_at(&processed, None)
        );
    }
}
