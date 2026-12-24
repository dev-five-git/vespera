//! [`CrateLayout`] as a shared handle.
//!
//! The layout is part of the key of every path-keyed memo of the crate
//! (module scopes, places of modules, rule marks, declared modules, call-site
//! modules), and one `schema_type!` call builds a few dozen of those keys.
//! As a plain struct each key cloned and hashed its paths (a directory and
//! the root candidates). Cycle 2 round 12: 900 plain DTOs imported by name,
//! `schema_type!` 795 -> 674 ms with the handle.

use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;

/// The module directory of the crate root and its root file candidates.
///
/// A clone is a count bump, a hash one precomputed word, and two handles of
/// one layout (every one `crate_layout` hands out in an expansion is a clone
/// of one) compare by address. Handles made apart compare by their paths.
#[derive(Debug, Clone)]
pub struct CrateLayout(Arc<Parts>);

/// What a [`CrateLayout`] holds.
#[derive(Debug)]
pub struct Parts {
    /// Directory the crate root's child modules live in (`src`, `tests`,
    /// `examples/tool`, ...).
    pub module_dir: PathBuf,
    /// Crate root file candidates, most likely first.
    pub roots: Vec<PathBuf>,
    /// The binary being built (`CARGO_BIN_NAME`): it makes its `src/bin/` file
    /// a root, so the layout alone tells which module a file is.
    pub(super) bin: Option<String>,
    /// The hash of the three.
    hash: u64,
}

impl CrateLayout {
    /// The layout of a crate whose root's child modules live in
    /// `module_dir`, with the root file candidates `roots`.
    pub fn new(module_dir: PathBuf, roots: Vec<PathBuf>) -> Self {
        let bin = super::crate_var("CARGO_BIN_NAME");
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (&module_dir, &roots, &bin).hash(&mut hasher);
        let hash = hasher.finish();
        Self(Arc::new(Parts {
            module_dir,
            roots,
            bin,
            hash,
        }))
    }
}

impl std::ops::Deref for CrateLayout {
    type Target = Parts;

    fn deref(&self) -> &Parts {
        &self.0
    }
}

impl PartialEq for CrateLayout {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
            || (self.hash == other.hash
                && self.module_dir == other.module_dir
                && self.roots == other.roots
                && self.bin == other.bin)
    }
}

impl Eq for CrateLayout {}

impl Hash for CrateLayout {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.hash);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::Path;

    use super::*;

    /// A handle is its paths: two made apart from the same paths are one
    /// key, a clone is the same allocation, and either path tells two
    /// layouts apart (the order of the roots too: the first is tried first).
    #[test]
    fn a_handle_is_its_paths() {
        let roots = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        let make = |dir: &str, names: &[&str]| CrateLayout::new(PathBuf::from(dir), roots(names));
        let layout = make("src", &["src/lib.rs", "src/main.rs"]);
        let same = make("src", &["src/lib.rs", "src/main.rs"]);
        let clone = layout.clone();
        assert!(Arc::ptr_eq(&layout.0, &clone.0) && !Arc::ptr_eq(&layout.0, &same.0));
        assert_eq!(layout, clone);
        assert_eq!(layout, same);
        assert_eq!(layout.module_dir, Path::new("src"));
        assert_eq!(layout.roots, roots(&["src/lib.rs", "src/main.rs"]));

        let others = [
            make("tests", &["src/lib.rs", "src/main.rs"]),
            make("src", &["src/main.rs", "src/lib.rs"]),
            make("src", &["src/lib.rs"]),
            make("src", &[]),
        ];
        let mut keyed: HashMap<CrateLayout, usize> = HashMap::new();
        keyed.insert(layout, 0);
        assert_eq!(keyed.get(&same), Some(&0), "one key");
        for (index, other) in others.iter().enumerate() {
            assert_ne!(*other, same, "{other:?}");
            assert_eq!(keyed.insert(other.clone(), index + 1), None);
        }
        assert_eq!(keyed.len(), 5);
    }

    /// Two layouts whose parts hash alike are still two layouts: the parts
    /// decide, the hash only says "no" early.
    #[test]
    fn equal_hashes_do_not_make_equal_layouts() {
        let layout = CrateLayout::new(PathBuf::from("src"), Vec::new());
        let collided = |module_dir: &str, roots: &[&str], bin: Option<&str>| {
            CrateLayout(Arc::new(Parts {
                module_dir: PathBuf::from(module_dir),
                roots: roots.iter().map(PathBuf::from).collect(),
                bin: bin.map(String::from),
                hash: layout.hash,
            }))
        };
        assert_eq!(layout, collided("src", &[], None));
        assert_ne!(layout, collided("tests", &[], None));
        assert_ne!(layout, collided("src", &["src/lib.rs"], None));
        assert_ne!(layout, collided("src", &[], Some("tool")));
    }

    /// The binary being built is part of the layout, though its paths are the
    /// library's: `src/bin/tool.rs` is a crate root in the build of `tool` and
    /// a module in the one of the library (one process may serve both).
    #[test]
    fn a_layout_belongs_to_the_binary_being_built() {
        let layout = || CrateLayout::new(PathBuf::from("src"), Vec::new());
        let module = |of: &CrateLayout| of.module_path_of(Path::new("src/bin/tool.rs")).join("::");
        let library = layout();
        let tool = {
            let _bin = crate::env_access::test_env::set_var("CARGO_BIN_NAME", "tool");
            layout()
        };
        assert_ne!(library, tool);
        assert_ne!(library.hash, tool.hash);
        // Whatever the environment says when the layout is asked.
        assert_eq!(module(&library), "crate::bin::tool");
        assert_eq!(module(&tool), "crate");
        assert_eq!(module(&library), "crate::bin::tool");
    }

    /// Paths that compare equal without being spelled alike (a trailing
    /// separator, a `.` on the way) are one layout and hash alike: the hash
    /// is the paths' own, which goes by their components as their equality
    /// does. A hash of the spelling would make one layout two keys of every
    /// memo (cycle 2 round 13: nothing held the two together).
    #[test]
    fn equal_paths_hash_alike_however_they_are_spelled() {
        let spelled =
            |dir: &str, root: &str| CrateLayout::new(PathBuf::from(dir), vec![PathBuf::from(root)]);
        let layout = spelled("crate/src", "crate/src/lib.rs");
        let mut keyed: HashMap<CrateLayout, usize> = HashMap::new();
        keyed.insert(layout.clone(), 0);
        for other in [
            spelled("crate/src/", "crate/src/lib.rs"),
            spelled("crate/./src", "crate/src/./lib.rs"),
            spelled("crate//src", "crate/src//lib.rs"),
        ] {
            assert_eq!(layout.module_dir, other.module_dir);
            assert_eq!(layout, other, "{other:?}");
            assert_eq!(layout.hash, other.hash, "{other:?}");
            assert_eq!(keyed.get(&other), Some(&0), "{other:?}");
        }
        assert_ne!(layout, spelled("crate/src", "crate/SRC/lib.rs"));
    }
}
