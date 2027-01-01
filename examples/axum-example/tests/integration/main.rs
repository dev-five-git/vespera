//! One binary for all of these files: each file directly below `tests` is a
//! binary of its own that links the example, `sea-orm` and `sqlx` once more
//! (18 MB). Only a test that needs its own process belongs there.

pub mod api;
pub mod codecs;
pub mod docs;
pub mod mcp;
pub mod mcp_events;
pub mod multipart;
pub mod path_module;
pub mod phantom_schema;
pub mod rejection;
pub mod route_paths;
pub mod schema;
pub mod secured;
pub mod shapes;
pub mod trailing_slash;
pub mod typed_form;
pub mod typed_header;
pub mod validated;
pub mod ws;

/// A file that is not declared above is not compiled, let alone run.
#[test]
fn every_file_is_a_module() {
    let modules = include_str!("main.rs");
    for entry in std::fs::read_dir("tests/integration").unwrap() {
        let file = entry.unwrap().file_name().into_string().unwrap();
        if let Some(name) = file.strip_suffix(".rs").filter(|name| *name != "main") {
            assert!(modules.contains(&format!("mod {name};")), "{file}");
        }
    }
}
