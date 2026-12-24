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

/// The documents an optimised build compresses.
fn precompressed(input: &ProcessedVesperaInput) -> Option<DocsGzip> {
    let _args = test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        "rustc\n-C\nopt-level=3",
    );
    DocsGzip::of(input)
}

fn all() -> DocsGzip {
    precompressed(&input([true, true, true], false)).unwrap()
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

/// The memoised templates are the pages the key always rendered, so the key
/// value (part of the expanded file name) is the one it had before the memo.
#[test]
fn memoised_templates_are_the_rendered_pages() {
    let (swagger_ui, redoc) = page_templates();
    assert_eq!(swagger_ui, &swagger_ui_html(""));
    assert_eq!(redoc, &redoc_html(""));
    assert_eq!(all().key(7), all().key(7), "stable across calls");
    assert_ne!(all().key(7), all().key(8));
}

/// A slot the invocation does not serve is written as a zero length (the
/// first slot here is the spec's, which is not served).
#[test]
fn empty_slots_are_zero_length() {
    let only_redoc = precompressed(&input([false, true, false], false)).unwrap();
    let bundle = only_redoc.bundle("{}").unwrap();
    assert_eq!(&bundle[..4], &0u32.to_le_bytes(), "the spec slot is empty");
}

#[rstest::rstest]
#[case::nothing_served(input([false, false, false], false), false)]
#[case::merged_spec(input([true, true, true], true), false)]
#[case::swagger_ui(input([true, false, false], false), true)]
#[case::redoc(input([false, true, false], false), true)]
#[case::spec(input([false, false, true], false), true)]
fn only_a_served_unmerged_document_is_precompressed(
    #[case] input: ProcessedVesperaInput,
    #[case] expected: bool,
) {
    assert_eq!(precompressed(&input).is_some(), expected);
    assert!(DocsGzip::of(&input).is_none(), "not without optimisation");
}

/// Each slot holds exactly the document the runtime serves as identity, so a
/// member inflates to the bytes of the other representation.
#[test]
fn bundle_slots_inflate_to_the_identity_documents() {
    let spec = r#"{"openapi":"3.1.0","info":{"title":"x</script>","version":"1"}}"#;
    assert_eq!(
        members(&all().bundle(spec).unwrap()),
        [
            Some(spec.to_owned()),
            Some(swagger_ui_html(spec)),
            Some(redoc_html(spec)),
        ]
    );
    let redoc_only = precompressed(&input([false, true, false], false)).unwrap();
    assert_eq!(
        members(&redoc_only.bundle(spec).unwrap()),
        [None, None, Some(redoc_html(spec))]
    );
}

/// The bundle is a pure function of the spec: no time, no platform input.
#[test]
fn bundle_is_deterministic() {
    let spec = r#"{"openapi":"3.1.0"}"#;
    assert_eq!(all().bundle(spec).unwrap(), all().bundle(spec).unwrap());
}

#[test]
fn key_names_every_input() {
    let key = all().key(1);
    assert_eq!(key, all().key(1), "deterministic");
    assert_ne!(key, all().key(2), "spec hash");
    let spec_only = precompressed(&input([false, false, true], false)).unwrap();
    assert_ne!(key, spec_only.key(1), "slots served");
    let pages = precompressed(&input([true, true, false], false)).unwrap();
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
    assert_eq!(fs::read(&path).unwrap(), docs.bundle(spec).unwrap());
    assert!(written.tokens.to_string().contains("include_bytes"));
    assert!(
        written.fingerprint.is_some(),
        "a later write shows by its time"
    );
    let trusted = (Some(written.key), written.fingerprint, None);
    let recorded = (Some(written.key), None, written.hash);

    // A hit: the recomputed key matches, and the fingerprint or the content.
    for recorded in [trusted, recorded] {
        let loaded = load_docs_gzip("t", Some(docs), Some(7), recorded).unwrap();
        assert_eq!(
            loaded.map(|tokens| tokens.to_string()),
            Some(written.tokens.to_string())
        );
    }
    // Nothing to compress: always valid.
    assert!(matches!(
        load_docs_gzip("t", None, None, (None, None, None)),
        Ok(None)
    ));
    // A different spec, an unrecorded key or no fingerprint: a miss.
    assert!(load_docs_gzip("t", Some(docs), Some(8), recorded).is_err());
    assert!(load_docs_gzip("t", Some(docs), None, recorded).is_err());
    assert!(load_docs_gzip("t", Some(docs), Some(7), (None, None, written.hash)).is_err());
    assert!(load_docs_gzip("t", Some(docs), Some(7), (Some(written.key), None, None)).is_err());
    // An aged bundle is trusted by its fingerprint alone, until it is rewritten
    // with the same length and its mtime restored inside the racy window of the
    // record: then only the content can tell, and it does.
    crate::trust::test_support::backdate(&path);
    let aged = super::super::stamps::recordable_fingerprint(&path);
    assert!(aged.is_some());
    assert!(load_docs_gzip("t", Some(docs), Some(7), (Some(written.key), aged, None)).is_ok());
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    let mut tampered = fs::read(&path).unwrap();
    *tampered.last_mut().unwrap() ^= 0xff;
    crate::trust::test_support::set_mtime(&path, std::time::SystemTime::now());
    fs::write(&path, &tampered).unwrap();
    crate::trust::test_support::set_mtime(&path, modified);
    assert!(load_docs_gzip("t", Some(docs), Some(7), recorded).is_err());
    let mode = test_env::set_var("VESPERA_CACHE_VERIFY", "content");
    assert!(
        load_docs_gzip(
            "t",
            Some(docs),
            Some(7),
            (Some(written.key), aged, written.hash)
        )
        .is_err(),
        "content mode never trusts the fingerprint"
    );
    drop(mode);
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
    // Recorded once the bundle is old enough for its metadata to be trusted.
    crate::trust::test_support::backdate(&path);
    let previous = PreviousOutputs {
        gzip_key: Some(first.key),
        gzip_fingerprint: super::super::stamps::recordable_fingerprint(&path),
        gzip_hash: first.hash,
        ..PreviousOutputs::default()
    };
    assert!(previous.gzip_fingerprint.is_some());
    // Removed: a rewrite would be seen (it is not rewritten, only trusted).
    let again = write_docs_gzip("t", docs, "{}", 3, &previous).unwrap();
    assert_eq!(again.fingerprint, previous.gzip_fingerprint);
    assert_eq!((again.key, again.hash), (first.key, first.hash));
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

/// A member's length fits its `u32` slot up to `u32::MAX`; one byte more is
/// the compile error naming the 4 GiB limit (checked without a 4 GiB member).
#[test]
fn a_member_of_four_gib_or_more_is_a_compile_error() {
    assert_eq!(member_len(0).unwrap(), 0);
    assert_eq!(member_len(u32::MAX as usize).unwrap(), u32::MAX);
    #[cfg(target_pointer_width = "64")]
    {
        let error = member_len(u32::MAX as usize + 1).unwrap_err();
        assert!(error.to_string().contains("4 GiB"), "{error}");
        assert!(member_len(usize::MAX).is_err());
    }
}
