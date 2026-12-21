//! Unit tests for `vespera_impl::docs_gzip`.

use std::fs;

use tempfile::TempDir;

use super::*;
use crate::env_access::test_env;

/// `[docs, redoc, spec]`: which docs routes are configured.
fn input([docs, redoc, spec]: [bool; 3], merge: bool) -> ProcessedVesperaInput {
    let url = |on: bool, url: &str| on.then(|| url.to_owned());
    ProcessedVesperaInput {
        docs_url: url(docs, "/docs"),
        redoc_url: url(redoc, "/redoc"),
        spec_url: url(spec, "/openapi.json"),
        merge: if merge {
            vec![syn::parse_quote!(third::ThirdApp)]
        } else {
            Vec::new()
        },
        ..ProcessedVesperaInput::default()
    }
}

fn all() -> DocsGzip {
    DocsGzip::of(&input([true, true, true], false)).unwrap()
}

/// The three slots of `bundle`, inflated (`None` for an empty slot).
fn members(bundle: &[u8]) -> Vec<Option<String>> {
    let mut rest = bundle;
    let mut members = Vec::new();
    while !rest.is_empty() {
        let len = u32::from_le_bytes(rest[..4].try_into().unwrap()) as usize;
        let (member, tail) = rest[4..].split_at(len);
        rest = tail;
        members.push((!member.is_empty()).then(|| {
            assert_eq!(member[..3], [0x1f, 0x8b, 8], "a gzip member");
            let deflated = &member[10..member.len() - 8];
            String::from_utf8(miniz_oxide::inflate::decompress_to_vec(deflated).unwrap()).unwrap()
        }));
    }
    members
}

#[rstest::rstest]
#[case::nothing_served(input([false, false, false], false), false)]
#[case::merged_spec(input([true, true, true], true), false)]
#[case::swagger_ui(input([true, false, false], false), true)]
#[case::redoc(input([false, true, false], false), true)]
#[case::spec(input([false, false, true], false), true)]
fn only_a_served_unmerged_document_is_precompressed(
    #[case] input: ProcessedVesperaInput,
    #[case] precompressed: bool,
) {
    assert_eq!(DocsGzip::of(&input).is_some(), precompressed);
}

/// Each slot holds exactly the document the runtime serves as identity, so a
/// member inflates to the bytes of the other representation.
#[test]
fn bundle_slots_inflate_to_the_identity_documents() {
    let spec = r#"{"openapi":"3.1.0","info":{"title":"x</script>","version":"1"}}"#;
    assert_eq!(
        members(&all().bundle(spec)),
        [
            Some(spec.to_owned()),
            Some(swagger_ui_html(spec)),
            Some(redoc_html(spec)),
        ]
    );
    let redoc_only = DocsGzip::of(&input([false, true, false], false)).unwrap();
    assert_eq!(
        members(&redoc_only.bundle(spec)),
        [None, None, Some(redoc_html(spec))]
    );
}

/// The bundle is a pure function of the spec: no time, no platform input.
#[test]
fn bundle_is_deterministic() {
    let spec = r#"{"openapi":"3.1.0"}"#;
    assert_eq!(all().bundle(spec), all().bundle(spec));
}

#[test]
fn key_names_every_input() {
    let key = all().key(1);
    assert_eq!(key, all().key(1), "deterministic");
    assert_ne!(key, all().key(2), "spec hash");
    let spec_only = DocsGzip::of(&input([false, false, true], false)).unwrap();
    assert_ne!(key, spec_only.key(1), "slots served");
    let pages = DocsGzip::of(&input([true, true, false], false)).unwrap();
    assert_ne!(pages.key(1), spec_only.key(1), "page templates");
}

#[test]
fn write_then_load_round_trips_and_a_lost_bundle_is_a_miss() {
    let temp = TempDir::new().unwrap();
    let _env_guard = test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
    let spec = r#"{"openapi":"3.1.0"}"#;
    let docs = all();
    let written = write_docs_gzip("t", docs, spec, 7, &PreviousOutputs::default()).unwrap();
    let path = bundle_path("t", written.key);
    assert_eq!(fs::read(&path).unwrap(), docs.bundle(spec));
    assert!(written.tokens.to_string().contains("include_bytes"));
    let recorded = (Some(written.key), written.fingerprint);

    // A hit: the recomputed key and the fingerprint still match.
    let loaded = load_docs_gzip("t", Some(docs), Some(7), recorded).unwrap();
    assert_eq!(
        loaded.map(|tokens| tokens.to_string()),
        Some(written.tokens.to_string())
    );
    // Nothing to compress: always valid.
    assert!(matches!(
        load_docs_gzip("t", None, None, (None, None)),
        Ok(None)
    ));
    // A different spec, an unrecorded key or no fingerprint: a miss.
    assert!(load_docs_gzip("t", Some(docs), Some(8), recorded).is_err());
    assert!(load_docs_gzip("t", Some(docs), None, recorded).is_err());
    assert!(load_docs_gzip("t", Some(docs), Some(7), (None, written.fingerprint)).is_err());
    assert!(load_docs_gzip("t", Some(docs), Some(7), (Some(written.key), None)).is_err());
    // A deleted bundle loses its fingerprint: a miss, which rewrites it.
    fs::remove_file(&path).unwrap();
    assert!(load_docs_gzip("t", Some(docs), Some(7), recorded).is_err());
}

/// A regeneration with the same spec trusts the recorded bundle: nothing is
/// compressed or written.
#[test]
fn an_intact_recorded_bundle_is_reused() {
    let temp = TempDir::new().unwrap();
    let _env_guard = test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
    let docs = all();
    let first = write_docs_gzip("t", docs, "{}", 3, &PreviousOutputs::default()).unwrap();
    let path = bundle_path("t", first.key);
    let previous = PreviousOutputs {
        gzip_key: Some(first.key),
        gzip_fingerprint: first.fingerprint,
        ..PreviousOutputs::default()
    };
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    let again = write_docs_gzip("t", docs, "{}", 3, &previous).unwrap();
    assert_eq!(again.fingerprint, first.fingerprint);
    assert_eq!(again.key, first.key);
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
}

#[test]
fn an_unwritable_bundle_is_a_compile_error() {
    let temp = TempDir::new().unwrap();
    let _env_guard = test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
    let docs = all();
    let path = bundle_path("t", docs.key(5));
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("occupied"), "").unwrap();
    let Err(error) = write_docs_gzip("t", docs, "{}", 5, &PreviousOutputs::default()) else {
        panic!("a directory cannot be overwritten as the bundle");
    };
    assert!(
        error
            .to_string()
            .contains("failed to write the gzip bundle")
    );
}
