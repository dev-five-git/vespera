//! Round-51 `schema_type!` fixes: a `#[cfg]`-disabled `extern crate` alias does
//! not shadow an import (R51-SM3-01), and a glob import whose head is itself an
//! import (`use enums::*;`, `use orm::prelude::*;`) is re-rooted like a named
//! import (R51-SM3-02).

use super::module_scope::module_scope;
use crate::schema_macro::type_utils::resolve_type_to_absolute_path;

/// A crate with the given `src` files (`path`, `content`), with
/// `CARGO_MANIFEST_DIR` pointing at it for the returned guard's lifetime.
fn crate_with(
    files: &[(&str, &str)],
) -> (tempfile::TempDir, crate::env_access::test_env::EnvGuard) {
    let dir = tempfile::TempDir::new().unwrap();
    for (path, content) in files {
        let file = dir.path().join("src").join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    }
    let guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    (dir, guard)
}

fn segments(path: &str) -> Vec<String> {
    path.split("::").map(str::to_string).collect()
}

/// R51-SM3-01: a `#[cfg]`-disabled `extern crate serde_json as sj;` names
/// nothing, so it does not overwrite the `use` that imports `sj` (in either
/// declaration order).
#[rstest::rstest]
#[case::disabled_alias_after_the_import(
    "use crate::compat::json as sj;\n#[cfg(any())]\nextern crate serde_json as sj;\npub struct Model;\n"
)]
#[case::disabled_alias_before_the_import(
    "#[cfg(any())]\nextern crate serde_json as sj;\nuse crate::compat::json as sj;\npub struct Model;\n"
)]
fn compiled_out_extern_crate_alias_does_not_shadow_an_import(#[case] source: &str) {
    let (_dir, _env) = crate_with(&[("models/user.rs", source)]);
    let scope = module_scope(&segments("crate::models::user")).expect("scope");
    assert_eq!(
        scope.imports.get("sj"),
        Some(&vec![segments("crate::compat::json")]),
        "{:?}",
        scope.imports
    );
}

/// The glob tree of R51-SM3-02: `memo` imports its sibling `enums` and globs
/// through that import, and globs the SeaORM crate through an alias.
const GLOB_TREE: &[(&str, &str)] = &[
    (
        "models/memo.rs",
        "use super::enums;\nuse enums::*;\nuse sea_orm as orm;\nuse orm::prelude::*;\npub struct Local;\n",
    ),
    ("models/enums.rs", "pub enum Status { A }"),
];

/// R51-SM3-02: `use super::enums; use enums::*;` makes `Status` the crate's
/// `enums::Status` (the glob was stored as `enums::*`, which no path root
/// reads), and a glob through an alias of SeaORM is SeaORM's prelude
/// (`use sea_orm as orm; use orm::prelude::*;`, as `use sea_orm::prelude::*;`).
#[rstest::rstest]
#[case::glob_through_a_sibling_import("Status", "crate :: models :: enums :: Status")]
#[case::glob_through_an_aliased_sea_orm("DateTime", "vespera :: chrono :: NaiveDateTime")]
fn glob_imports_are_rerooted_through_their_import(#[case] input: &str, #[case] expected: &str) {
    let (_dir, _env) = crate_with(GLOB_TREE);
    let ty: syn::Type = syn::parse_str(input).unwrap();
    let module = segments("crate::models::memo");
    assert_eq!(
        resolve_type_to_absolute_path(&ty, &module).to_string(),
        expected
    );
}
