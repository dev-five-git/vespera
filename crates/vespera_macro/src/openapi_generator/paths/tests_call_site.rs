//! M2: a parallel worker resolves `crate::` paths in the crate layout of its
//! caller's call site, so the output of a `vespera!` invoked from `tests/`,
//! `examples/` or `src/bin/` does not depend on how many routes it has (the
//! parallel path starts at `PARALLEL_THRESHOLD` jobs).

use std::fs;

use super::*;
use crate::schema_macro::crate_layout::{call_site_file, crate_layout, test_call_site};
use crate::schema_macro::file_cache::{bump_epoch, get_struct_from_schema_path};

/// A package whose integration test `tests/api.rs` declares `mod models;`
/// while the library has a different `models::X`.
fn package() -> tempfile::TempDir {
    let temp = tempfile::TempDir::new().unwrap();
    for (file, content) in [
        ("src/lib.rs", "pub mod models;"),
        ("src/models.rs", "pub struct X { pub from_src: i32 }"),
        ("tests/api.rs", "mod models;"),
        ("tests/models.rs", "pub struct X { pub from_tests: i32 }"),
    ] {
        let path = temp.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    temp
}

/// What one job sees: the call-site file, the layout's module directory and
/// the definition `crate::models::X` resolves to.
type Seen = (
    Option<std::path::PathBuf>,
    Option<std::path::PathBuf>,
    Option<String>,
);

/// The job every worker runs (the signature `parallel_filter_map_on` takes).
const SEE: fn(&usize) -> syn::Result<Option<Seen>> = |_| {
    Ok(Some((
        call_site_file(),
        crate_layout().map(|layout| layout.module_dir.clone()),
        get_struct_from_schema_path("crate::models::X").map(|found| found.definition.clone()),
    )))
};

#[test]
fn workers_resolve_crate_paths_in_the_callers_layout() {
    let temp = package();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
    let _name = crate::env_access::test_env::set_var("CARGO_CRATE_NAME", "api");
    let _site = test_call_site::set(temp.path().join("tests/api.rs"));
    bump_epoch();
    let jobs: Vec<usize> = (0..PARALLEL_THRESHOLD * 4).collect();

    let sequential = parallel_filter_map_on(&jobs, &SEE, 1).unwrap();
    let parallel = parallel_filter_map_on(&jobs, &SEE, 4).unwrap();

    let (file, module_dir, definition) = &sequential[0];
    assert_eq!(
        file.as_deref(),
        Some(temp.path().join("tests/api.rs").as_path())
    );
    assert_eq!(
        module_dir.as_deref(),
        Some(temp.path().join("tests").as_path())
    );
    assert!(
        definition
            .as_deref()
            .is_some_and(|text| text.contains("from_tests"))
    );
    assert!(sequential.iter().all(|seen| seen == &sequential[0]));
    assert_eq!(parallel.len(), sequential.len());
    let other = parallel.iter().find(|seen| *seen != &sequential[0]);
    assert!(
        other.is_none(),
        "a worker sees its caller's layout: {other:?}"
    );
}

/// The caller keeps its own call site while the fallback is forced on its
/// thread (a fallback span has no file), and the pin ends with the hold.
#[test]
fn a_forced_fallback_keeps_the_callers_call_site() {
    use crate::schema_macro::crate_layout::{install_call_site, pin_call_site};
    // Outside a macro there is no call site: pinned as none, released after.
    {
        let _forced = crate::schema_macro::file_cache::force_fallback();
        assert_eq!(call_site_file(), None);
        // A nested hold changes nothing and releases nothing.
        drop(crate::schema_macro::file_cache::force_fallback());
        assert_eq!(call_site_file(), None);
    }
    // A worker's installed call site outlives every hold taken on it.
    std::thread::spawn(|| {
        install_call_site(Some("tests/api.rs".into()));
        drop(pin_call_site());
        drop(crate::schema_macro::file_cache::force_fallback());
        assert_eq!(call_site_file(), Some("tests/api.rs".into()));
    })
    .join()
    .unwrap();
}

/// A parallel worker resolves an aliased return-type name through the file its
/// caller captured, as the sequential path does (a worker's own call site has
/// no file, so the alias set it read was empty).
#[test]
fn parallel_workers_resolve_the_call_site_aliases_like_the_caller() {
    let temp = tempfile::TempDir::new().unwrap();
    let file = temp.path().join("routes.rs");
    fs::write(&file, "use std::collections::BTreeMap as Map;\n").unwrap();
    let _site = test_call_site::set(file);
    bump_epoch();
    let jobs: Vec<usize> = (0..PARALLEL_THRESHOLD * 2).collect();
    let probe = |_: &usize| -> syn::Result<Option<String>> {
        let path: syn::Path = syn::parse_str("Map").unwrap();
        let resolved = crate::schema_assertions::call_site_path(&path).into_owned();
        Ok(Some(quote::quote!(#resolved).to_string()))
    };

    let sequential = parallel_filter_map_on(&jobs, &probe, 1).unwrap();
    let parallel = parallel_filter_map_on(&jobs, &probe, 2).unwrap();

    assert!(
        sequential[0].contains("BTreeMap"),
        "the alias resolves on the caller: {}",
        sequential[0]
    );
    assert_eq!(parallel, sequential);
}
