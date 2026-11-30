//! A leading byte order mark on line 1: rustc's columns (the schema identity)
//! do not count it, so the gated-item positions must not either (R62-MR1-L1).

use std::fs;

use tempfile::TempDir;

use super::*;

/// `Probe` sits at column 42 of the BOM-free line; the fallback parse of the
/// raw text would report 43, and the item would not be found test-only.
#[test]
fn bom_on_line_one_keeps_the_gated_schema_position() {
    let dir = TempDir::new().expect("Failed to create temp dir");
    let file = dir.path().join("probe.rs");
    fs::write(
        &file,
        "\u{feff}#[cfg(test)] #[derive(Schema)] pub struct Probe;\n",
    )
    .expect("Failed to write temp file");
    crate::schema_macro::file_cache::bump_epoch();

    assert!(gated_items(&file).contains("Probe", (1, 42)));
    assert!(!gated_items(&file).contains("Probe", (1, 43)));
}
