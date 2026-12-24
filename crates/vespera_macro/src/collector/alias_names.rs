//! What the `type` aliases of a crate are called.
//!
//! The document is asked for an alias by the names it writes, so the names come first: every
//! `type` item of every module file, and what a `use` renames one to. They are read off the
//! walk over the text of each file (`file_facts`), in the walk over the crate that tells its
//! `#[path]` modules (`path_tree`): asking for them reads and parses nothing more.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::item_scan::Names;
use super::test_scope::{compiled_root, lexical, path_tree::crate_walk};
use crate::schema_macro::crate_layout::crate_layout;

/// The names of the aliases of a crate.
#[derive(Debug, Default)]
pub struct AliasNames {
    /// Where the aliases of each name are declared: the file, and the inline modules in it.
    pub declared: HashMap<String, Vec<(PathBuf, Vec<String>)>>,
    /// `(B, C)` for each `use a::B as C;`, whatever `B` is.
    pub renamed: Vec<(String, String)>,
}

impl AliasNames {
    /// Adds what `file` declares and renames.
    pub(super) fn read(&mut self, file: &Path, names: &Names) {
        for import in &names.imports {
            let Some(source) = import.path.last() else {
                let declared = self.declared.entry(import.name.clone()).or_default();
                declared.push((file.to_path_buf(), import.chain.clone()));
                continue;
            };
            if *source != import.name && import.name != "_" {
                self.renamed.push((source.clone(), import.name.clone()));
            }
        }
    }
}

/// The names of the aliases of the crate being compiled, from its root (a library's, a
/// binary's, a test's: `crate_layout`).
pub fn alias_names() -> Rc<AliasNames> {
    let layout = crate_layout();
    let dir = layout
        .as_ref()
        .and_then(|layout| lexical(&layout.module_dir));
    let (Some(layout), Some(dir)) = (layout, dir) else {
        return Rc::default();
    };
    let usual = ["lib.rs", "main.rs"].map(|root| dir.join(root));
    // The walk of `TestScope`, when the crate is the package's library or main binary.
    let root = compiled_root(&dir).or_else(|| {
        let root = lexical(layout.roots.first()?)?;
        (!usual.contains(&root)).then_some(root)
    });
    Rc::clone(&crate_walk(&dir, root.as_deref()).aliases)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::env_access::{COMPILER_ARGS_KEY, test_env};
    use crate::schema_macro::crate_layout::test_call_site;
    use crate::schema_macro::file_cache::bump_epoch;

    /// The aliases of every module the root loads, those of an inline module and of a file a
    /// `#[path]` names too, and the renames; nothing of a file no `mod` declares.
    #[rstest]
    #[case::library("src/lib.rs", None)]
    #[case::binary("src/main.rs", None)]
    #[case::custom_root("src/entry.rs", Some("src/entry.rs"))]
    fn the_names_of_a_crate(#[case] root: &str, #[case] compiled: Option<&str>) {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(src.join("odd")).unwrap();
        let write = |file: &str, text: &str| std::fs::write(dir.path().join(file), text).unwrap();
        write(
            root,
            "mod ids;\n#[path = \"odd/place.rs\"]\nmod placed;\nuse ids::{UserId as Uid, Other};\n\
             use std::fmt::Write as _;\n",
        );
        write(
            "src/ids.rs",
            "pub type UserId = u32;\nmod inner { pub type UserId = u8; }\n",
        );
        write("src/odd/place.rs", "type r#Type<T> = Vec<T>;\n");
        write("src/unused.rs", "type Unused = u8;\n");
        let _manifest = test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        let args = compiled.map(|root| {
            let root = dir.path().join(root).display().to_string();
            test_env::set_var(COMPILER_ARGS_KEY, format!("rustc\n{root}"))
        });
        bump_epoch();
        let names = alias_names();
        drop(args);
        let declared = |name: &str| {
            let declared = names.declared.get(name).into_iter().flatten();
            let places = declared.map(|(file, chain)| {
                let file = file.strip_prefix(&src).unwrap().display().to_string();
                format!("{} {}", file.replace('\\', "/"), chain.join("::"))
            });
            places.collect::<Vec<_>>()
        };
        assert_eq!(declared("UserId"), ["ids.rs ", "ids.rs inner"]);
        assert_eq!(declared("Type"), ["odd/place.rs "]);
        assert_eq!(names.declared.len(), 2);
        assert_eq!(names.renamed, [("UserId".to_owned(), "Uid".to_owned())]);
    }

    /// Outside rustc the root of a crate that is no library is the layout's; without a crate
    /// there are no names.
    #[test]
    fn the_root_of_a_test_and_no_crate() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("tests")).unwrap();
        std::fs::write(dir.path().join("tests/api.rs"), "type Id = u8;\n").unwrap();
        let _manifest = test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        let _crate = test_env::set_var("CARGO_CRATE_NAME", "api");
        let _site = test_call_site::set(dir.path().join("tests/api.rs"));
        bump_epoch();
        assert_eq!(alias_names().declared.len(), 1);
        drop(_manifest);
        let _none = test_env::remove_var("CARGO_MANIFEST_DIR");
        bump_epoch();
        assert_eq!(alias_names().declared.len(), 0);
    }
}
