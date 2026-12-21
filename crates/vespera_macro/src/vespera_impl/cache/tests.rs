use std::collections::BTreeMap;

use vespera_core::schema::SecuritySchemeType;

use super::*;
use crate::vespera_impl::stamps::path_fingerprint;

fn base_processed() -> ProcessedVesperaInput {
    ProcessedVesperaInput {
        folder_name: "routes".to_string(),
        ..ProcessedVesperaInput::default()
    }
}

#[test]
fn test_compute_config_hash_with_servers() {
    let processed_no_servers = base_processed();

    let processed_with_servers = ProcessedVesperaInput {
        servers: Some(vec![
            vespera_core::openapi::Server {
                url: "https://api.example.com".to_string(),
                description: None,
                variables: None,
            },
            vespera_core::openapi::Server {
                url: "http://localhost:3000".to_string(),
                description: None,
                variables: None,
            },
        ]),
        ..base_processed()
    };

    let hash_no_servers = compute_config_hash(&processed_no_servers);
    let hash_with_servers = compute_config_hash(&processed_with_servers);

    // Different servers should produce different hashes
    assert_ne!(
        hash_no_servers, hash_with_servers,
        "Servers should affect config hash"
    );
}

#[test]
fn test_compute_config_hash_with_merge() {
    let processed_no_merge = base_processed();

    let processed_with_merge = ProcessedVesperaInput {
        merge: vec![syn::parse_quote!(app::TestApp)],
        ..base_processed()
    };

    let hash_no_merge = compute_config_hash(&processed_no_merge);
    let hash_with_merge = compute_config_hash(&processed_with_merge);

    assert_ne!(
        hash_no_merge, hash_with_merge,
        "Merge paths should affect config hash"
    );
}

#[test]
fn test_read_cache_corrupt_file_returns_none() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("routes.cache");
    std::fs::write(&path, "{not valid json").unwrap();
    assert!(read_cache(&path).is_none(), "corrupt cache must be a miss");
}

#[test]
fn test_read_cache_missing_file_returns_none() {
    let dir = tempfile::TempDir::new().unwrap();
    assert!(read_cache(&dir.path().join("nope.cache")).is_none());
}

#[test]
fn test_old_format_cache_deserializes_with_format_zero() {
    // A pre-sidecar cache (inline spec strings, no cache_format
    // field) must still parse — with cache_format defaulting to 0
    // so the orchestrator's `== CACHE_FORMAT` check misses.
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("routes.cache");
    let old_format = serde_json::json!({
        "macro_version": "0.1.0",
        "macro_dev_fingerprint": 1u64,
        "file_fingerprints": {},
        "schema_hash": 2u64,
        "config_hash": 3u64,
        "metadata": { "routes": [], "structs": [] },
        "spec_json": "{\"openapi\":\"3.1.0\"}",
        "spec_pretty": "{\n  \"openapi\": \"3.1.0\"\n}"
    });
    std::fs::write(&path, old_format.to_string()).unwrap();
    let cache = read_cache(&path).expect("old format must still deserialize");
    assert_eq!(cache.cache_format, 0, "missing field defaults to 0");
    assert_ne!(cache.cache_format, CACHE_FORMAT, "format check must miss");
    assert!(cache.spec_json_hash.is_none());
    assert!(cache.spec_pretty_hash.is_none());
}

#[test]
fn test_hash_str_deterministic_and_content_sensitive() {
    assert_eq!(hash_str("abc"), hash_str("abc"));
    assert_ne!(hash_str("abc"), hash_str("abd"));
}

/// The file-name hashes are pinned values of the fixed FNV-1a stream, not
/// `DefaultHasher` output that a toolchain upgrade would rename (R57-MR6-L1).
#[test]
fn file_name_hashes_are_pinned_to_the_fixed_fnv1a_stream() {
    assert_eq!(hash_str("abc"), 0xfc18_2483_ee08_06dc);
    assert_eq!(
        compute_export_config_hash("ThirdApp", "routes", ""),
        0xda0c_82fb_22aa_f890
    );
}

/// The literal-argument hash (R70-M5-L1) is this same fixed stream over the
/// token text, so the pinned value covers the tag's file names too.
#[test]
fn literal_arguments_hash_is_pinned_to_the_fixed_fnv1a_stream() {
    assert_eq!(
        crate::vespera_impl::stable_hash::stable_str_hash("routes, title = \"T\""),
        0x1223_e418_d56f_39bd
    );
}

#[test]
fn sidecar_matches_accepts_matching_fingerprint_without_hash_miss() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("spec.json");
    std::fs::write(&path, "{\"openapi\":\"3.1.0\"}").unwrap();

    let fingerprint = path_fingerprint(&path);
    assert!(sidecar_matches(&path, Some(0), fingerprint));
}

#[test]
fn sidecar_matches_falls_back_to_hash_when_fingerprint_differs() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("spec.json");
    let content = "{\"openapi\":\"3.1.0\"}";
    std::fs::write(&path, content).unwrap();

    assert!(sidecar_matches(&path, Some(hash_str(content)), Some(1)));
    assert!(!sidecar_matches(&path, Some(hash_str("corrupt")), Some(1)));
}

/// A macro-source edit that PRESERVES the mtime (timestamp-preserving
/// checkout / `cp -p` / build-cache restore) but changes the file size
/// must still move the macro-dev fingerprint — the mtime-only version
/// reported an unchanged fingerprint here and served a stale route cache.
#[test]
fn macro_source_fingerprint_reacts_to_size_only_change() {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("lib.rs");
    std::fs::write(&file, "fn a() {}").unwrap();
    let original_mtime = std::fs::metadata(&file).unwrap().modified().unwrap();

    let before = fingerprint_rs_directory(dir.path());

    // Rewrite with a DIFFERENT length, then restore the original mtime.
    std::fs::write(&file, "fn a() {} // grew").unwrap();
    let handle = std::fs::File::options().write(true).open(&file).unwrap();
    handle.set_modified(original_mtime).unwrap();
    drop(handle);
    assert_eq!(
        std::fs::metadata(&file).unwrap().modified().unwrap(),
        original_mtime,
        "test precondition: mtime must be unchanged"
    );

    assert_ne!(
        before,
        fingerprint_rs_directory(dir.path()),
        "mtime-preserving size change must change the fingerprint"
    );
}

/// A byte-identical rewrite that also restores the mtime is a genuine
/// cache HIT — the size term must not make the fingerprint unstable.
#[test]
fn macro_source_fingerprint_is_stable_for_identical_content_and_mtime() {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("lib.rs");
    std::fs::write(&file, "fn a() {}").unwrap();
    let original_mtime = std::fs::metadata(&file).unwrap().modified().unwrap();

    let before = fingerprint_rs_directory(dir.path());

    std::fs::write(&file, "fn a() {}").unwrap();
    let handle = std::fs::File::options().write(true).open(&file).unwrap();
    handle.set_modified(original_mtime).unwrap();
    drop(handle);

    assert_eq!(
        before,
        fingerprint_rs_directory(dir.path()),
        "unchanged file must keep its fingerprint"
    );
}

#[test]
fn export_config_hash_is_namespaced_by_app_and_folder() {
    let base = compute_export_config_hash("ThirdApp", "routes", "");

    assert_ne!(base, compute_export_config_hash("AdminApp", "routes", ""));
    assert_ne!(base, compute_export_config_hash("ThirdApp", "api", ""));
    assert_ne!(
        base,
        compute_export_config_hash("ThirdApp", "routes", "/api")
    );
}

#[test]
fn security_scheme_field_changes_affect_config_hash() {
    fn scheme(http_scheme: &str) -> SecurityScheme {
        SecurityScheme {
            r#type: SecuritySchemeType::Http,
            description: Some("Auth".to_string()),
            name: None,
            r#in: None,
            scheme: Some(http_scheme.to_string()),
            bearer_format: Some("JWT".to_string()),
            flows: None,
            open_id_connect_url: None,
        }
    }

    let bearer = ProcessedVesperaInput {
        security_schemes: Some(BTreeMap::from([(
            "bearerAuth".to_string(),
            scheme("bearer"),
        )])),
        ..base_processed()
    };
    let basic = ProcessedVesperaInput {
        security_schemes: Some(BTreeMap::from([(
            "bearerAuth".to_string(),
            scheme("basic"),
        )])),
        ..base_processed()
    };

    assert_ne!(compute_config_hash(&bearer), compute_config_hash(&basic));
}

#[test]
fn security_none_and_empty_some_have_distinct_config_hashes() {
    let omitted = base_processed();
    let explicit_empty = ProcessedVesperaInput {
        security: Some(Vec::new()),
        ..base_processed()
    };

    assert_ne!(
        compute_config_hash(&omitted),
        compute_config_hash(&explicit_empty)
    );
}

fn fresh_cache() -> VesperaCache {
    VesperaCache {
        cache_format: CACHE_FORMAT,
        macro_version: "9.9.9".to_string(),
        macro_dev_fingerprint: 11,
        macro_dev_content: 12,
        files: HashMap::from([("routes/users.rs".to_string(), (Some(22u64), 99u64))]),
        schema_hash: 33,
        config_hash: 44,
        spec_json_hash: None,
        spec_pretty_hash: None,
        spec_json_fingerprint: None,
        spec_pretty_fingerprint: None,
        openapi_file_fingerprints: HashMap::new(),
        include_fingerprint: None,
        docs_gzip_key: None,
        docs_gzip_fingerprint: None,
        docs_gzip_hash: None,
    }
}

/// The scan [`fresh_cache`] was recorded for.
fn scanned() -> HashMap<String, u64> {
    HashMap::from([("routes/users.rs".to_string(), 22u64)])
}

/// A written cache reads back fresh with its metadata; a stale header, a
/// missing or broken metadata line and a format-2 file (one JSON object with
/// the metadata inside) are misses.
#[test]
fn fresh_cache_reads_metadata_only_when_fresh() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("routes.cache");
    let fingerprints = scanned();
    let key = fresh_key(&fingerprints);
    let mut metadata = CollectedMetadata::new();
    metadata.routes.push(
        serde_json::from_value(serde_json::json!({
            "method": "get", "path": "/a", "function_name": "a",
            "module_path": "routes", "file_path": "src/routes/a.rs",
        }))
        .unwrap(),
    );
    write_cache(
        &path,
        &fresh_cache(),
        &serde_json::to_string(&metadata).unwrap(),
    );
    let read = read_fresh_cache(&path, &key).expect("fresh");
    assert_eq!(read.metadata.routes.len(), 1);
    assert_eq!(read.config_hash, 44);
    assert_eq!(read_cache(&path).unwrap().schema_hash, 33);

    let mut stale = fresh_cache();
    stale.schema_hash = 0;
    write_cache(&path, &stale, "not json");
    assert!(read_fresh_cache(&path, &key).is_none());
    write_cache(&path, &fresh_cache(), "not json");
    assert!(read_fresh_cache(&path, &key).is_none());
    let header = serde_json::to_string(&fresh_cache()).unwrap();
    std::fs::write(&path, &header).unwrap();
    assert!(read_fresh_cache(&path, &key).is_none(), "no metadata line");
    std::fs::write(&path, "{broken\n{}").unwrap();
    assert!(read_fresh_cache(&path, &key).is_none());
    assert!(read_fresh_cache(&dir.path().join("absent"), &key).is_none());

    let mut old = serde_json::to_value(fresh_cache()).unwrap();
    old["cache_format"] = 2.into();
    old["metadata"] = serde_json::to_value(&metadata).unwrap();
    std::fs::write(&path, old.to_string()).unwrap();
    assert!(
        read_fresh_cache(&path, &key).is_none(),
        "format 2 is ignored"
    );
}

fn fresh_key(fingerprints: &HashMap<String, u64>) -> CacheKey<'_> {
    CacheKey {
        macro_version: "9.9.9",
        macro_dev_fingerprint: 11,
        file_fingerprints: fingerprints,
        schema_hash: 33,
        config_hash: 44,
    }
}

/// Every invalidation input in the cache header must independently flip
/// freshness — this is the whole reason the predicate lives in one place.
#[rstest::rstest]
#[case::cache_format(|c: &mut VesperaCache| c.cache_format = CACHE_FORMAT + 1)]
#[case::macro_version(|c: &mut VesperaCache| c.macro_version = "9.9.10".to_string())]
#[case::macro_dev_fingerprint(|c: &mut VesperaCache| c.macro_dev_fingerprint = 12)]
#[case::file_fingerprints(|c: &mut VesperaCache| {
    c.files
        .insert("routes/users.rs".to_string(), (Some(23), 99));
})]
#[case::schema_hash(|c: &mut VesperaCache| c.schema_hash = 34)]
#[case::config_hash(|c: &mut VesperaCache| c.config_hash = 45)]
fn is_fresh_flips_on_each_invalidation_input(#[case] mutate: fn(&mut VesperaCache)) {
    let fingerprints = scanned();
    let key = fresh_key(&fingerprints);

    let cache = fresh_cache();
    assert!(cache.is_fresh(&key), "unmutated cache must be fresh");

    let mut stale = fresh_cache();
    mutate(&mut stale);
    assert!(
        !stale.is_fresh(&key),
        "mutating one invalidation input must miss the cache"
    );
}

#[test]
fn is_fresh_detects_added_and_removed_route_files() {
    let fingerprints = scanned();
    let key = fresh_key(&fingerprints);

    let mut extra_file = fresh_cache();
    extra_file
        .files
        .insert("routes/posts.rs".to_string(), (Some(55), 99));
    assert!(!extra_file.is_fresh(&key));

    let mut no_files = fresh_cache();
    no_files.files.clear();
    assert!(!no_files.is_fresh(&key));
}

#[test]
fn server_description_changes_affect_config_hash() {
    let production = ProcessedVesperaInput {
        servers: Some(vec![vespera_core::openapi::Server {
            url: "https://api.example.com".to_string(),
            description: Some("Production".to_string()),
            variables: None,
        }]),
        ..base_processed()
    };
    let staging = ProcessedVesperaInput {
        servers: Some(vec![vespera_core::openapi::Server {
            url: "https://api.example.com".to_string(),
            description: Some("Staging".to_string()),
            variables: None,
        }]),
        ..base_processed()
    };

    assert_ne!(
        compute_config_hash(&production),
        compute_config_hash(&staging)
    );
}

#[test]
fn sidecar_without_expected_hash_never_matches() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("spec.json");
    std::fs::write(&path, "{}").unwrap();
    assert!(!sidecar_matches(&path, None, path_fingerprint(&path)));
}

#[test]
fn stored_route_signatures_contribute_to_schema_hash() {
    let route = |sig: &str| crate::route_impl::StoredRouteInfo {
        own_test_only: false,
        fn_name: "get_user".to_string(),
        method: None,
        custom_path: None,
        success_status: None,
        error_status: None,
        typed_responses: None,
        tags: None,
        security: None,
        headers: Vec::new(),
        operation_id: None,
        summary: None,
        request_example: None,
        response_example: None,
        deprecated: false,
        description: None,
        file_path: Some("src/routes/users.rs".to_string()),
        fn_sig_str: sig.to_string(),
        inline_module: None,
    };
    let before = with_route_signature_hash(7, &[route("fn get_user () -> Result < A , B >")]);
    let after = with_route_signature_hash(7, &[route("fn get_user () -> Result < A , C >")]);
    assert_ne!(before, after);
    assert_eq!(
        before,
        with_route_signature_hash(7, &[route("fn get_user () -> Result < A , B >")])
    );
    assert_ne!(
        with_route_signature_hash(7, &[]),
        with_route_signature_hash(8, &[])
    );
}

#[test]
fn schema_field_defaults_contribute_to_schema_hash() {
    let without_default = StructMetadata::new(
        "User".to_string(),
        "pub struct User { pub id: i32 }".to_string(),
    );
    let mut with_default = without_default.clone();
    with_default
        .field_defaults
        .insert("id".to_string(), serde_json::json!(7));
    let base = HashMap::from([("User".to_string(), without_default)]);
    let changed = HashMap::from([("User".to_string(), with_default)]);

    assert_ne!(compute_schema_hash(&base), compute_schema_hash(&changed));
}

/// The fields `rust_scope` resolves module-qualified refs through are part
/// of the schema hash: same name and body, different declaring item.
#[test]
fn schema_scope_fields_contribute_to_schema_hash() {
    let base = StructMetadata::new("V1User".to_string(), "pub struct User {}".to_string());
    let hash = |meta: &StructMetadata| {
        compute_schema_hash(&HashMap::from([("V1User".to_string(), meta.clone())]))
    };
    let mut explicit = base.clone();
    explicit.explicit_schema_name = true;
    let mut ident = base.clone();
    ident.rust_ident = Some("User".to_string());
    let v1 = base
        .clone()
        .with_source_identity("src/v1.rs::User@1:11".to_string());
    let v2 = base
        .clone()
        .with_source_identity("src/v2.rs::User@1:11".to_string());
    for changed in [&explicit, &ident, &v1] {
        assert_ne!(hash(&base), hash(changed));
    }
    assert_ne!(hash(&v1), hash(&v2));
}

#[test]
fn security_requirement_names_and_tag_descriptions_affect_config_hash() {
    let secured = ProcessedVesperaInput {
        security: Some(vec![BTreeMap::from([
            ("zeta".to_string(), Vec::new()),
            ("alpha".to_string(), Vec::new()),
        ])]),
        tag_descriptions: Some(vec![
            ("users".to_string(), Some("User operations".to_string())),
            ("admin".to_string(), Some("Admin operations".to_string())),
        ]),
        ..base_processed()
    };

    assert_ne!(
        compute_config_hash(&base_processed()),
        compute_config_hash(&secured)
    );
    // Declaration order is output order (`tags[]`), so it is part of the key.
    let reordered = ProcessedVesperaInput {
        tag_descriptions: Some(vec![
            ("admin".to_string(), Some("Admin operations".to_string())),
            ("users".to_string(), Some("User operations".to_string())),
        ]),
        ..base_processed()
    };
    let in_order = ProcessedVesperaInput {
        tag_descriptions: secured.tag_descriptions.clone(),
        ..base_processed()
    };
    assert_ne!(
        compute_config_hash(&in_order),
        compute_config_hash(&reordered)
    );
}

/// Changing only a requirement's scopes must invalidate the cache.
#[rstest::rstest]
#[case::added_scope(vec!["read"], vec!["read", "write"])]
#[case::replaced_scope(vec!["read"], vec!["admin"])]
#[case::empty_vs_some(vec![], vec!["read"])]
fn security_requirement_scopes_affect_config_hash(
    #[case] before: Vec<&str>,
    #[case] after: Vec<&str>,
) {
    let with_scopes = |scopes: Vec<&str>| ProcessedVesperaInput {
        security: Some(vec![BTreeMap::from([(
            "oauth2".to_string(),
            scopes.into_iter().map(str::to_string).collect(),
        )])]),
        ..base_processed()
    };
    assert_ne!(
        compute_config_hash(&with_scopes(before)),
        compute_config_hash(&with_scopes(after))
    );
}

#[test]
fn present_merge_sidecar_content_contributes_to_config_hash() {
    let temp = tempfile::TempDir::new().unwrap();
    let vespera_dir = find_target_dir(temp.path()).join("vespera");
    let sidecar =
        crate::vespera_impl::merge_lookup::child_spec_path(&vespera_dir, "child", "Child");
    let _env_guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
    let processed = ProcessedVesperaInput {
        merge: vec![syn::parse_quote!(child::Child)],
        ..base_processed()
    };
    let hash_with = |content: &str| {
        std::fs::write(&sidecar, content).unwrap();
        compute_config_hash_with_merge_cache(&processed, &mut MergeSpecCache::new())
    };

    // Same merge list, only the sidecar's bytes differ.
    let v1 = hash_with("child-v1");
    assert_eq!(v1, hash_with("child-v1"));
    assert_ne!(v1, hash_with("child-v2"));
}

#[test]
fn macro_source_fingerprint_is_zero_for_an_absent_directory() {
    let temp = tempfile::TempDir::new().unwrap();
    assert_eq!(fingerprint_rs_directory(&temp.path().join("absent")), 0);
}

#[rstest::rstest]
#[case::macro_source("vespera_macro/src/lib.rs")]
#[case::core_source("vespera_core/src/openapi.rs")]
fn macro_dev_fingerprint_tracks_macro_and_core_sources(#[case] edited: &str) {
    let temp = tempfile::TempDir::new().unwrap();
    let crates = temp.path().join("crates");
    for file in ["vespera_macro/src/lib.rs", "vespera_core/src/openapi.rs"] {
        let path = crates.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "pub fn first() {}").unwrap();
    }
    let macro_dir = crates.join("vespera_macro");

    let before = macro_dev_fingerprint_for(&macro_dir);
    std::fs::write(
        crates.join(edited),
        "pub fn first() { let changed = true; }",
    )
    .unwrap();

    assert_ne!(
        before,
        macro_dev_fingerprint_for(&macro_dir),
        "editing {edited} must move the digest"
    );
}

#[test]
fn packaged_macro_fingerprint_is_zero() {
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join("src")).unwrap();
    std::fs::write(temp.path().join("src/lib.rs"), "pub fn f() {}").unwrap();
    std::fs::write(temp.path().join("Cargo.toml.orig"), "[package]").unwrap();
    assert_eq!(macro_dev_fingerprint_for(temp.path()), 0);
}

#[test]
fn in_repo_macro_fingerprint_covers_its_own_sources() {
    assert_ne!(compute_macro_dev_fingerprint(), 0);
    assert_eq!(
        macro_src_dirs(Path::new(env!("CARGO_MANIFEST_DIR"))).map(|dir| dir.is_dir()),
        [true, true],
        "both the macro and the vespera_core sources must be located"
    );
}

#[test]
fn rs_fingerprints_skip_other_extensions_and_survive_nesting() {
    let temp = tempfile::TempDir::new().unwrap();
    let nested = temp.path().join("routes");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(temp.path().join("lib.rs"), "pub struct App;").unwrap();
    std::fs::write(temp.path().join("README.md"), "fixture").unwrap();
    std::fs::write(nested.join("users.rs"), "pub fn list() {}").unwrap();

    let scanned = collect_files_fingerprinted(temp.path(), metadata_fingerprint).unwrap();
    let rust_only: Vec<_> = scanned
        .iter()
        .filter(|(path, _)| path.extension().is_some_and(|e| e == "rs"))
        .collect();

    assert_eq!(scanned.len(), 3, "the walk must recurse and see every file");
    assert_eq!(rust_only.len(), 2, "both `.rs` files must be fingerprinted");
    assert!(
        rust_only.iter().all(|(_, fingerprint)| *fingerprint != 0),
        "every `.rs` file must carry a real fingerprint: {rust_only:?}"
    );
    let digest = hash_rs_fingerprints(scanned.clone());
    assert_eq!(
        digest,
        hash_rs_fingerprints(
            scanned
                .iter()
                .filter(|(path, _)| !path.ends_with("README.md"))
                .cloned()
                .collect()
        ),
        "a non-`.rs` file must not take part in the digest"
    );
    assert_eq!(
        digest,
        hash_rs_fingerprints(
            scanned
                .iter()
                .map(|(path, fingerprint)| {
                    let fingerprint = if path.ends_with("README.md") {
                        fingerprint ^ 1
                    } else {
                        *fingerprint
                    };
                    (path.clone(), fingerprint)
                })
                .collect()
        ),
        "editing a non-`.rs` file must not move the digest"
    );
    assert_ne!(
        digest,
        hash_rs_fingerprints(
            scanned
                .into_iter()
                .filter(|(path, _)| !path.ends_with("users.rs"))
                .collect()
        ),
        "dropping a nested `.rs` file must move the digest"
    );
}

/// The call-site file is parsed for `use` aliases only once a merge path is
/// resolved: a `vespera!` without `merge = [..]` never pays that parse.
#[test]
fn merge_spec_cache_reads_call_site_aliases_lazily() {
    let dir = tempfile::TempDir::new().unwrap();
    let call_site = dir.path().join("main.rs");
    std::fs::write(&call_site, "use child::App as Child;\n").unwrap();
    let mut cache = MergeSpecCache::with_call_site(Some(&call_site));
    compute_config_hash_with_merge_cache(&base_processed(), &mut cache);
    assert!(cache.aliases.get().is_none(), "no merge, no parse");
    assert_eq!(cache.aliases().paths["Child"], ["child", "App"]);
}

/// R80-M5-L2: without a `CARGO_MANIFEST_DIR` the export check cannot run, but
/// an ambiguous `use` alias is refused all the same; a merge path that is not
/// ambiguous passes.
#[test]
fn merge_alias_ambiguity_is_refused_without_a_manifest_dir() {
    let dir = tempfile::TempDir::new().unwrap();
    let call_site = dir.path().join("main.rs");
    std::fs::write(
        &call_site,
        "mod a { use one::App; }\nmod b { use two::App; }\n",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let mut cache = MergeSpecCache::with_call_site(Some(&call_site));
    cache.dir = None;
    let ambiguous: syn::Path = syn::parse_str("App").unwrap();
    let error = cache.check_unambiguous(&[ambiguous]).unwrap_err();
    assert!(
        error.to_string().contains("`App` is bound by `use` items"),
        "{error}"
    );
    let plain: syn::Path = syn::parse_str("Other").unwrap();
    cache.check_unambiguous(&[plain]).unwrap();
}

/// Pins the settings digest (`hash_invocation_settings`, the tag of an
/// invocation without a literal hash) to the byte stream the fixed FNV-1a
/// produced before the explicit string writes (R90-MR6-L1): a std change to
/// `str`'s `Hash` must not rename the files.
#[test]
fn settings_digest_is_pinned_to_the_fixed_fnv1a_stream() {
    let processed = ProcessedVesperaInput {
        folder_name: "api".to_string(),
        title: Some("T".to_string()),
        version: Some("1".to_string()),
        info: crate::router_codegen::InfoArgs {
            description: Some("d".to_string()),
            ..crate::router_codegen::InfoArgs::default()
        },
        openapi_file_names: vec!["a.json".to_string()],
        servers: Some(vec![vespera_core::openapi::Server {
            url: "https://x".to_string(),
            description: None,
            variables: None,
        }]),
        security: Some(vec![BTreeMap::from([(
            "oauth2".to_string(),
            vec!["read".to_string()],
        )])]),
        tag_descriptions: Some(vec![("t".to_string(), None)]),
        ..ProcessedVesperaInput::default()
    };
    let mut hasher = crate::vespera_impl::stable_hash::StableHasher::new();
    hash_invocation_settings(&processed, &mut hasher);
    assert_eq!(std::hash::Hasher::finish(&hasher), 0x3ced_d982_3fc2_df18);
}

/// A child spec is read and deserialized once, however often it is asked
/// for; the spec merge takes it out, and an unreadable or invalid sidecar
/// says why.
#[test]
fn child_specs_are_parsed_once_and_taken_out() {
    let dir = tempfile::TempDir::new().unwrap();
    let spec = dir.path().join("Child.openapi.json");
    std::fs::write(
        &spec,
        r#"{"openapi":"3.1.0","info":{"title":"c","version":"1"},"paths":{}}"#,
    )
    .unwrap();
    let mut cache = MergeSpecCache::with_call_site(None);
    let _ = crate::vespera_impl::profile::take_summary();
    assert!(cache.child_spec(&spec).is_some());
    assert!(cache.child_spec(&spec).is_some());
    assert!(crate::vespera_impl::profile::take_summary().contains("merge_parse=1"));
    assert!(cache.take_child_spec(&spec).is_ok());

    let invalid = dir.path().join("Invalid.openapi.json");
    std::fs::write(&invalid, "{").unwrap();
    assert!(cache.child_spec(&invalid).is_none());
    assert!(matches!(
        cache.take_child_spec(&invalid),
        Err(ChildSpecError::Parse(_))
    ));
    let missing = dir.path().join("Missing.openapi.json");
    assert!(
        matches!(cache.take_child_spec(&missing), Err(ChildSpecError::Read(error)) if !error.is_empty())
    );
    assert!(cache.catch_all_markers(&missing).is_none());
}

/// L1: two builds writing the route cache at once (the lib and test targets
/// of one package) never leave a header of one with the metadata of the
/// other, nor a cut file: every read is one writer's whole cache.
#[test]
fn concurrent_writers_never_tear_the_cache() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("vespera").join("routes.cache");
    let scan = scanned();
    let key = fresh_key(&scan);
    let small = CollectedMetadata::new();
    let mut large = CollectedMetadata::new();
    for index in 0..500 {
        large.routes.push(
            serde_json::from_value(serde_json::json!({
                "method": "get", "path": format!("/r{index}"), "function_name": "handler",
                "module_path": "routes", "file_path": "src/routes/a.rs",
            }))
            .unwrap(),
        );
    }
    let texts = [&small, &large].map(|metadata| serde_json::to_string(metadata).unwrap());
    write_cache(&path, &fresh_cache(), &texts[0]);
    std::thread::scope(|scope| {
        for text in &texts {
            scope.spawn(|| {
                for _ in 0..40 {
                    write_cache(&path, &fresh_cache(), text);
                }
            });
        }
        // A read that is no fresh cache is only a file that could not be
        // opened mid-rename (Windows): read again, it is empty or whole.
        let whole = |raw: String| raw.is_empty() || texts.iter().any(|text| raw.ends_with(text));
        for _ in 0..200 {
            let read = read_fresh_cache(&path, &key);
            let routes = read.map(|read| read.metadata.routes.len());
            let raw = || std::fs::read_to_string(&path).unwrap_or_default();
            assert!(routes.map_or_else(|| whole(raw()), |routes| matches!(routes, 0 | 500)));
        }
    });
}

/// A hit that verified files by content re-records the header in place: the
/// metadata text is kept, an unchanged header writes nothing.
#[test]
fn a_restamped_header_keeps_the_metadata() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("routes.cache");
    let route = dir.path().join("users.rs");
    std::fs::write(&route, "fn a() {}").unwrap();
    crate::trust::test_support::backdate(&route);
    crate::schema_macro::file_cache::bump_epoch();
    let name = route.display().to_string();
    let fingerprint = path_fingerprint(&route).unwrap();
    let scan = HashMap::from([(name.clone(), fingerprint)]);
    let mut cache = fresh_cache();
    // Recorded while the file was racy: no fingerprint, the content hash.
    let hash = crate::trust::file_content_hash(&route).unwrap();
    cache.files = HashMap::from([(name.clone(), (None, hash))]);
    write_cache(&path, &cache, "{\"routes\":[],\"structs\":[]}");
    let key = fresh_key(&scan);
    let read = read_fresh_cache(&path, &key).expect("verified by content");

    let restamped = read.header.restamped(&scan);
    assert_eq!(
        restamped.files[&name],
        (Some(fingerprint), hash),
        "aged: trusted"
    );
    assert_eq!(
        restamped.restamped(&scan).files,
        restamped.files,
        "kept as recorded"
    );
    // A file that left the scan keeps its hash and loses its fingerprint.
    assert_eq!(
        restamped.restamped(&HashMap::new()).files[&name],
        (None, hash)
    );
    // Content mode drops a fingerprint that was trusted.
    {
        let _mode = crate::env_access::test_env::set_var("VESPERA_CACHE_VERIFY", "content");
        assert_eq!(restamped.restamped(&scan).files[&name], (None, hash));
    }

    read.text.rewrite(&path, &read.header, &read.header);
    assert!(
        std::fs::read_to_string(&path).unwrap().contains("[null,"),
        "unchanged: not written"
    );
    read.text.rewrite(&path, &read.header, &restamped);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("[null,"), "{text}");
    assert!(text.ends_with("\n{\"routes\":[],\"structs\":[]}"), "{text}");
}

/// A header written from other macro sources (another fingerprint) stays fresh
/// while its recorded source content is the current one, and a restamp records
/// the current fingerprint so the next hit is `stat`-only again.
#[test]
fn a_macro_fingerprint_change_with_the_same_sources_stays_fresh() {
    let fingerprints = scanned();
    let key = CacheKey {
        macro_dev_fingerprint: compute_macro_dev_fingerprint(),
        ..fresh_key(&fingerprints)
    };
    let mut cache = fresh_cache();
    cache.macro_dev_fingerprint = key.macro_dev_fingerprint.wrapping_add(1);
    cache.macro_dev_content = 0;
    assert!(!cache.is_fresh(&key), "no recorded content: a miss");
    cache.macro_dev_content = macro_dev_content_hash();
    assert!(cache.is_fresh(&key), "the same sources: a hit");
    assert_eq!(
        cache.restamped(&fingerprints).macro_dev_fingerprint,
        key.macro_dev_fingerprint
    );
    cache.macro_dev_content = macro_dev_content_hash().wrapping_add(1);
    assert!(!cache.is_fresh(&key), "other sources: a miss");
}

/// The macro source content hash follows the bytes, not the mtime, and is
/// location independent (the paths hashed are relative to the source roots).
#[test]
fn macro_content_hash_follows_content_not_mtime() {
    let temp = tempfile::TempDir::new().unwrap();
    let macro_dir = temp.path().join("macro");
    std::fs::create_dir_all(macro_dir.join("src")).unwrap();
    std::fs::create_dir_all(temp.path().join("vespera_core").join("src")).unwrap();
    let file = macro_dir.join("src").join("lib.rs");
    std::fs::write(&file, "pub fn a() {}").unwrap();
    let before = macro_dev_content_for(&macro_dir);
    assert_ne!(before, 0);
    crate::trust::test_support::backdate(&file);
    assert_eq!(
        macro_dev_content_for(&macro_dir),
        before,
        "a restored mtime keeps the hash"
    );
    std::fs::write(&file, "pub fn b() {}").unwrap();
    assert_ne!(macro_dev_content_for(&macro_dir), before);
}

/// A packaged macro (its `Cargo.toml.orig` is present) hashes as `0`: its
/// sources are not the ones a header was written from.
#[test]
fn packaged_macro_has_no_content_hash() {
    let temp = tempfile::TempDir::new().unwrap();
    let macro_dir = temp.path().join("macro");
    std::fs::create_dir_all(macro_dir.join("src")).unwrap();
    std::fs::write(macro_dir.join("src").join("lib.rs"), "pub fn a() {}").unwrap();
    assert_ne!(macro_dev_content_for(&macro_dir), 0);
    std::fs::write(macro_dir.join("Cargo.toml.orig"), "[package]\n").unwrap();
    assert_eq!(macro_dev_content_for(&macro_dir), 0);
}

/// A stale cache returns its header and never reads its metadata line, which
/// here is not JSON at all.
#[test]
fn a_stale_cache_returns_its_header_without_its_metadata() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("routes.cache");
    let fingerprints = scanned();
    let mut stale = fresh_cache();
    stale.schema_hash = 0;
    write_cache(&path, &stale, "{\"not\": json");
    match read_cache_for(&path, &fresh_key(&fingerprints)) {
        Err(Some(header)) => assert_eq!(header.schema_hash, 0),
        _ => panic!("the stale header is returned"),
    }
}
