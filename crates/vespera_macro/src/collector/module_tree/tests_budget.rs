//! The module walk's visit budget: a chain of files each declared twice under
//! `#[path]` would otherwise yield 2^depth chains (sidecar of `module_tree`).

use super::*;
use crate::schema_macro::file_cache;

/// `depth` files `f0.rs`.. `f{depth}.rs` where each declares two `#[path]`
/// modules loading the next file: a binary fan-out of declarations.
fn fan_out_tree(depth: usize) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let routes = dir.path().join("routes");
    std::fs::create_dir_all(&routes).unwrap();
    for level in 0..=depth {
        let body = if level == depth {
            String::new()
        } else {
            let next = format!("f{}.rs", level + 1);
            format!("#[path = \"{next}\"] mod a;\n#[path = \"{next}\"] mod b;\n")
        };
        std::fs::write(routes.join(format!("f{level}.rs")), body).unwrap();
    }
    std::fs::write(
        routes.join("mod.rs"),
        "#[path = \"f0.rs\"] mod a;\n#[path = \"f0.rs\"] mod b;\n",
    )
    .unwrap();
    file_cache::bump_epoch();
    dir
}

/// Depth 14 would walk 2^14 chains unbounded; the table stops at the budget
/// and stays usable for the files it did reach.
#[test]
fn a_binary_fan_out_of_declarations_stops_at_the_visit_budget() {
    let dir = fan_out_tree(14);
    let table = ModuleTable::new(&dir.path().join("routes"));
    let recorded: usize = table.by_segments.values().map(Vec::len).sum();
    assert!(
        recorded <= MODULE_VISIT_BUDGET,
        "{recorded} chains recorded past the budget"
    );
    assert!(!table.by_segments.is_empty());
}

/// A small table is not truncated: every declaration is recorded.
#[test]
fn a_small_table_records_every_declaration() {
    let dir = fan_out_tree(2);
    let table = ModuleTable::new(&dir.path().join("routes"));
    let recorded: usize = table.by_segments.values().map(Vec::len).sum();
    // mod.rs declares 2 files; each of f0, f1 declares 2 more, f2 none: the
    // route files f0 (2 + 2 chains), f1 (4 + 4 chains) and f2 (8 chains).
    assert_eq!(recorded, 2 + 4 + 8);
}
