//! The module tree, read off the files' cached indexes in both directions:
//! where a module lives ([`locate`]) and which module a file is loaded as
//! ([`declared_module_of`]). Both honour `#[path = ".."]` and inline `mod`s
//! through one step ([`descend`]), so they agree on where a
//! `#[path]`-loaded file sits (its place on disk named another module, or the
//! crate root for a file outside the module directory).

use crate::gather::Gather as _;
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use super::functions::{Found, Functions};
use super::module_items::ModuleNames;
use super::struct_index::Structs;
use super::{file_cache, ident_name};
use crate::schema_macro::crate_layout::{CrateLayout, crate_layout, path_key};

/// The module `file` is declared as in `layout`'s module tree when the
/// module its place on disk names (`disk`, `["crate", ..]`) does not load
/// it: `#[path = "generated/models.rs"] mod models;` in `src/lib.rs` makes
/// `src/generated/models.rs` `crate::models` (not `crate::generated::models`).
/// `None` keeps `disk`: the tree loads the file there, or no module of the
/// tree loads it (no crate root on disk, a file the crate does not use).
///
/// Walked once per process while every file the walk opened (or probed and
/// found missing) is unchanged (`file_cache::Shared`, re-checked on the
/// reading thread): it reads the crate root and each module file down to
/// `file`. A thread asks once per file (`CrateLayout::module_path_of` keeps
/// the answer).
pub fn declared_module_of(
    layout: &CrateLayout,
    file: &Path,
    disk: &[String],
) -> Option<Vec<String>> {
    // The walk skips `#[cfg]`-disabled modules, so the feature set is keyed too.
    type Key = (CrateLayout, String, Vec<String>, Option<Vec<String>>);
    static SHARED: file_cache::Shared<Key, Option<Vec<String>>> = file_cache::Shared::new();
    // A missing file is declared nowhere (the fingerprint lookup is the
    // epoch-cached `fs::metadata`, recorded as an input of an enclosing
    // tracked computation). A directory has a fingerprint too, but no module
    // file of the tree is a directory, so the walk finds nothing for it.
    file_cache::get_file_fingerprint(file)?;
    let target = path_key(file);
    let features = crate::schema_macro::cfg_eval::feature_set();
    let key: Key = (layout.clone(), target.clone(), disk.to_vec(), features);
    SHARED.get_or_compute(key, || find(layout, &target, disk))
}

#[cfg(test)]
thread_local! {
    /// How many times [`find`] walked the tree (memo misses).
    static FINDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many times [`locate`] did.
    static WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many modules this thread has looked for in the module tree.
#[cfg(test)]
pub fn module_walks() -> usize {
    WALKS.with(std::cell::Cell::get)
}

/// The inputs the place of `module_path` (`crate::..`) was read from, when this
/// thread keeps it.
#[cfg(test)]
pub fn module_inputs(module_path: &[String]) -> Option<Vec<String>> {
    let layout = crate_layout();
    PLACES.with(|places| {
        let places = places.borrow();
        places.inputs_of(layout.as_ref(), &module_path.to_vec())
    })
}

/// What a file's cached index ([`file_index`], one fallback parse per content
/// version) holds of one of its modules, the file's own or an inline `mod`'s:
/// everything a lookup in the module reads. The walks below read only these, so
/// neither they nor the scope of the module they find parse a file.
#[cfg_attr(test, derive(Debug))]
pub struct ModuleIndex {
    /// Its `mod` items.
    pub(super) mods: Vec<ModEntry>,
    /// The names its items define and import.
    pub(super) names: ModuleNames,
    /// Its struct definitions.
    pub(super) structs: Structs,
    /// What its functions return.
    pub functions: Functions,
}

/// One `mod` item of a module, as [`descend`] reads it: its name
/// (unraw), whether the compiler drops it by `#[cfg]`, its `#[path]` (a
/// literal, or a statically true `cfg_attr` arm), whether a `cfg_attr` path
/// is undecided, an inline block's own index, and whether one of its
/// attributes may be an attribute macro (`attribute_macros.rs`).
#[cfg_attr(test, derive(Debug))]
pub(super) struct ModEntry {
    pub(super) name: String,
    pub(super) compiled_out: bool,
    pub(super) path: Option<String>,
    pub(super) undecided: bool,
    pub(super) inline: Option<Arc<ModuleIndex>>,
    pub(super) macro_attr: bool,
}

/// The index of the module `file` holds; `None` when it cannot be read or parsed.
pub fn file_index(file: &Path) -> Option<Arc<ModuleIndex>> {
    file_cache::facet(file)
}

impl ModuleIndex {
    /// The index of the file `content`, parsed with the fallback forced.
    pub fn of_file(parsed: &syn::File, content: &str) -> Self {
        // syn parses what follows the byte order mark and the `#!` line: the
        // bytes of its spans are counted from there.
        let text = content.strip_prefix('\u{feff}').unwrap_or(content);
        let shebang = parsed.shebang.as_ref().map_or(0, String::len);
        Self::of(&parsed.items, content.len() - text.len() + shebang)
    }

    /// The index of the module of `items`, whose text starts `base` bytes into
    /// its file's (see [`Structs::of`]).
    pub(super) fn of(items: &[syn::Item], base: usize) -> Self {
        let mods = items.iter().filter_map(|item| match item {
            syn::Item::Mod(module) => Some(ModEntry {
                name: ident_name(&module.ident),
                compiled_out: crate::schema_macro::cfg_eval::compiled_out(&module.attrs),
                path: super::path_attr(&module.attrs),
                undecided: super::path_undecided(&module.attrs),
                inline: module
                    .content
                    .as_ref()
                    .map(|(_, items)| Arc::new(Self::of(items, base))),
                macro_attr: !module
                    .attrs
                    .iter()
                    .all(|attr| super::inert_on_module(&attr.meta)),
            }),
            _ => None,
        });
        Self {
            mods: mods.into_list(),
            names: ModuleNames::of(items, base),
            structs: Structs::of(items, base),
            functions: Functions::of(items),
        }
    }

    /// The inline module `chain` below this one. A `#[cfg]`-disabled twin of a module is
    /// skipped, as the module chain of a struct is (R25-SM0-M1): the struct is resolved in
    /// the active twin, so its function must be too. Two active twins resolve to nothing, not
    /// to whichever comes first (R27-SM0-L1), and a module of another file (`mod x;`) is not
    /// inline.
    pub fn inline(&self, chain: &[String]) -> Found<&Self> {
        let mut index = self;
        for name in chain {
            let active = |module: &&ModEntry| module.name == *name && !module.compiled_out;
            let mut modules = index.mods.iter().filter(active);
            index = match (modules.next(), modules.next()) {
                (Some(module), None) => match &module.inline {
                    Some(inner) => inner,
                    None => return Found::Missing,
                },
                (Some(_), Some(_)) => return Found::Ambiguous,
                (None, _) => return Found::Missing,
            };
        }
        Found::Unique(index)
    }
}

/// The index of the module at `module_path` (`crate::..`), found through the
/// module tree.
pub fn module_index(module_path: &[String]) -> Option<Arc<ModuleIndex>> {
    Some(Arc::clone(&located(module_path)?.index))
}

/// Whether the file at `root` (a library's crate root) declares a top-level
/// `mod <name>;` that the build compiles and loads from `<name>.rs` beside it:
/// a `src/main.rs` declared that way is a module, not a crate root. An inline
/// `mod <name> { .. }` or a `#[path]` naming another file loads no
/// `<name>.rs` (R90-SMA1-L1). Every `layout_for` of a library crate asks: the
/// answer is read off the file's cached index, an input of an enclosing tracked
/// computation like every other read (a parse of its own cost one per thread). Hardly
/// a root holds the name at all: its text tells that without a parse.
pub fn declares_sibling_file(root: &Path, name: &str) -> bool {
    let sibling = format!("{name}.rs");
    let loads = |path: &String| path.trim_start_matches("./") == sibling;
    let named = file_cache::get_file_content(root).filter(|text| text.contains(name));
    let index = named.and_then(|_| file_index(root));
    index.is_some_and(|index| {
        index.mods.iter().any(|module| {
            let own_file = module.inline.is_none() && module.path.as_ref().is_none_or(loads);
            module.name == name && own_file && !module.compiled_out
        })
    })
}

/// Module path (`crate::..`) -> where the module is, per crate layout.
type Places = file_cache::PerLayout<Vec<String>, Option<Rc<Cursor>>>;

thread_local! {
    static PLACES: RefCell<Places> = const { RefCell::new(Places::new()) };
}

/// The module at `module_path` (`crate::a::b` or `a::b`); `None` when it is not
/// found.
///
/// Kept across macro invocations while every file the walk to it opened, or
/// probed and found missing, is unchanged (`file_cache::Tracked`, re-checked
/// once per invocation). A module's scope, its structs and its items all start
/// here, so one entry has the inputs of each.
pub(super) fn located(module_path: &[String]) -> Option<Rc<Cursor>> {
    // One module is one entry, however its path is written: a lookup of a
    // qualified source asks for `a::b`, one of an import for `crate::a::b`.
    let module_path = &*super::from_crate_root(module_path)?;
    let layout = crate_layout()?;
    let kept = PLACES.with(|places| places.borrow_mut().get(Some(&layout), module_path));
    kept.unwrap_or_else(|| {
        let place = file_cache::Tracked::compute(|| {
            let module = locate(&layout, &module_path[1..])?;
            Some(Rc::new(module))
        });
        let module = place.peek().clone();
        PLACES.with(|places| {
            let mut places = places.borrow_mut();
            places.insert(Some(&layout), module_path.to_vec(), place);
        });
        module
    })
}

/// The module at `segments` below the crate root.
///
/// Fast path: the longest prefix that is a module file of its own, then
/// inline / nested modules below it. Works for trees without a crate root and
/// costs no root walk for the common `src/a/b.rs` layout. A prefix a parent
/// declares with `#[path]` / inline is no file of its own.
fn locate(layout: &CrateLayout, segments: &[String]) -> Option<Cursor> {
    #[cfg(test)]
    WALKS.with(|walks| walks.set(walks.get() + 1));
    let descend_all = |cursor: Cursor, segments: &[String]| {
        let mut segments = segments.iter();
        segments.try_fold(cursor, |cursor, segment| descend(&cursor, segment))
    };
    let src = &layout.module_dir;
    for split in (1..=segments.len()).rev() {
        if !super::fast_path_is_plain(src, &layout.roots, &segments[..split]) {
            continue;
        }
        let joined = segments[..split].join("/");
        let file = open(&src.join(format!("{joined}.rs")), false)
            .or_else(|| open(&src.join(&joined).join("mod.rs"), true));
        if let Some(cursor) = file {
            if let Some(found) = descend_all(cursor, &segments[split..]) {
                return Some(found);
            }
            break;
        }
    }
    let mut roots = layout.roots.iter();
    roots.find_map(|root| descend_all(open(root, true)?, segments))
}

/// One module: its index plus the location state needed to descend further.
#[derive(Clone)]
pub(super) struct Cursor {
    pub(super) index: Arc<ModuleIndex>,
    /// The file the module's items are in.
    pub(super) file: PathBuf,
    /// Directory of that file.
    file_dir: PathBuf,
    /// `lib.rs` / `main.rs` / `mod.rs` / `#[path]`-loaded file.
    mod_rs: bool,
    /// File stem of a non-mod-rs file (`b` for `a/b.rs`).
    stem: String,
    /// The directory of each inline `mod x { .. }` walked inside that file.
    pub(super) inline: Vec<String>,
}

/// The module of the file at `path` (`None`: it cannot be read or does not
/// parse). A `lib.rs` / `main.rs` below the crate root is an ordinary module
/// file (rustc reads its children from `<dir>/main/`); the roots are opened
/// with `force_mod_rs`.
fn open(path: &Path, force_mod_rs: bool) -> Option<Cursor> {
    let index = file_index(path)?;
    let stem = path.file_stem()?.to_string_lossy().into_owned();
    Some(Cursor {
        index,
        file_dir: path.parent()?.to_path_buf(),
        mod_rs: force_mod_rs || stem == "mod",
        stem,
        inline: Vec::new(),
        file: path.to_path_buf(),
    })
}

/// A module declared in another one, not opened yet.
enum Child {
    /// Written in the braces of its declaration.
    Inline(Cursor),
    /// The files it may be loaded from, the first one there is, each with
    /// whether its children stand beside it ([`Cursor::mod_rs`]).
    Files(Vec<(PathBuf, bool)>),
}

impl Child {
    /// The child module `segment` of `cursor` (a cfg twin the compiler drops
    /// is skipped: `#[cfg(feature = "pg")] #[path = ..] mod m;`).
    fn of(cursor: &Cursor, segment: &str) -> Option<Self> {
        let module = cursor
            .index
            .mods
            .iter()
            .find(|module| module.name == segment && !module.compiled_out)?;
        if module.path.is_none() && module.undecided {
            return None;
        }
        if let Some(index) = &module.inline {
            let mut child = cursor.clone();
            child.index = Arc::clone(index);
            let dir = module.path.clone().unwrap_or_else(|| segment.to_string());
            child.inline.push(dir);
            return Some(Self::Inline(child));
        }
        let mut base = if cursor.mod_rs {
            cursor.file_dir.clone()
        } else {
            cursor.file_dir.join(&cursor.stem)
        };
        base.extend(&cursor.inline);
        Some(Self::Files(match &module.path {
            Some(custom) if cursor.inline.is_empty() => vec![(cursor.file_dir.join(custom), true)],
            Some(custom) => vec![(base.join(custom), true)],
            None => vec![
                (base.join(format!("{segment}.rs")), false),
                (base.join(segment).join("mod.rs"), true),
            ],
        }))
    }
}

/// Step from `cursor` into its child module `segment`.
fn descend(cursor: &Cursor, segment: &str) -> Option<Cursor> {
    match Child::of(cursor, segment)? {
        Child::Inline(child) => Some(child),
        Child::Files(files) => files.iter().find_map(|(file, mod_rs)| open(file, *mod_rs)),
    }
}

/// Whether `file` may declare a module: whether `mod` is a word of it.
fn names_modules(file: &Path) -> bool {
    file_cache::get_file_content(file).is_some_and(|text| crate::collector::names_modules(&text))
}

/// The one of `files` a module is loaded from.
fn loaded(files: Vec<(PathBuf, bool)>) -> Option<(PathBuf, bool)> {
    files
        .into_iter()
        .find(|(file, _)| file_cache::is_file(file))
}

/// [`declared_module_of`] for the file whose path key is `target`.
fn find(layout: &CrateLayout, target: &str, disk: &[String]) -> Option<Vec<String>> {
    #[cfg(test)]
    FINDS.with(|finds| finds.set(finds.get() + 1));
    let mut visited: HashSet<String> = layout.roots.iter().map(|root| path_key(root)).collect();
    // The common case: the disk path is the declared one (no full walk). The
    // module around `target` tells: `target` itself is not opened, which took a
    // parse of every file a type is derived in.
    let roots = || layout.roots.iter().filter_map(|root| open(root, true));
    let declared = match disk.get(1..).unwrap_or_default().split_last() {
        None => visited.contains(target),
        Some((name, around)) => roots().any(|root| {
            let mut around = around.iter();
            let around = around.try_fold(root, |cursor, segment| descend(&cursor, segment));
            match around.and_then(|around| Child::of(&around, name)) {
                Some(Child::Files(files)) => {
                    loaded(files).is_some_and(|(file, _)| path_key(&file) == target)
                }
                _ => false,
            }
        }),
    };
    if declared {
        return None;
    }
    roots().find_map(|root| walk(&root, &["crate".to_string()], target, &mut visited))
}

/// The module below `cursor` (the module `module`) whose file is `target`,
/// every module file opened once (`visited`: a `#[path]` cycle ends).
fn walk(
    cursor: &Cursor,
    module: &[String],
    target: &str,
    visited: &mut HashSet<String>,
) -> Option<Vec<String>> {
    let children = cursor.index.mods.iter();
    let children: Vec<String> = children.map(|child| child.name.clone()).into_list();
    for name in children {
        let child = Child::of(cursor, &name);
        let mut child_module = module.to_vec();
        child_module.push(name);
        let child = match child {
            Some(Child::Inline(child)) => Some(child),
            // A module file of its own.
            Some(Child::Files(files)) => {
                let Some((file, mod_rs)) = loaded(files) else {
                    continue;
                };
                let key = path_key(&file);
                if key == target {
                    return Some(child_module);
                }
                // One without a `mod` has no module below it.
                let walked = visited.insert(key) && names_modules(&file);
                walked.then(|| open(&file, mod_rs)).flatten()
            }
            None => None,
        };
        let found = child.and_then(|child| walk(&child, &child_module, target, visited));
        if found.is_some() {
            return found;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{FINDS, file_cache};
    use crate::schema_macro::crate_layout::layout_for;

    fn finds() -> usize {
        FINDS.with(std::cell::Cell::get)
    }

    /// The memo outlives the invocation that walked the tree: a later
    /// invocation reuses it while the module files are unchanged, and an edit
    /// of the parent module's `#[path]` declaration invalidates it.
    #[test]
    fn memo_survives_invocations_until_a_parent_declaration_changes() {
        let dir = tempfile::TempDir::new().unwrap();
        let write = |path: &str, content: &str| {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        };
        write(
            "src/lib.rs",
            "#[path = \"generated/models.rs\"] pub mod models;",
        );
        write("src/generated/models.rs", "");
        let file = dir.path().join("src/generated/models.rs");
        let module_of = |file: &Path| {
            file_cache::bump_epoch();
            layout_for(dir.path(), None).module_path_of(file).join("::")
        };

        let before = finds();
        assert_eq!(module_of(&file), "crate::models");
        assert_eq!(module_of(&file), "crate::models");
        assert_eq!(finds() - before, 1, "an unchanged tree is walked once");

        // The parent renames the module (its length changes, so its
        // fingerprint does).
        write(
            "src/lib.rs",
            "#[path = \"generated/models.rs\"] pub mod entities;",
        );
        assert_eq!(module_of(&file), "crate::entities");
        assert_eq!(finds() - before, 2, "the edited declaration is re-read");

        // Dropping the `#[path]` leaves the file to its place on disk.
        write("src/lib.rs", "pub mod generated;");
        assert_eq!(module_of(&file), "crate::generated::models");
    }

    /// The answer is one of the epoch (an edit is seen by the next one) or,
    /// under rustc, of the process, and costs no parse once the file's index is
    /// there, whatever name is asked.
    #[rstest::rstest]
    #[case::other_host("target/debug/deps/tests", true)]
    #[case::compiler("rustc\n--crate-name\napp", false)]
    fn a_library_root_is_read_once_per_version(#[case] args: &str, #[case] sees_edit: bool) {
        use super::declares_sibling_file;
        let _args =
            crate::env_access::test_env::set_var(crate::env_access::COMPILER_ARGS_KEY, args);
        let temp = tempfile::TempDir::new().unwrap();
        let lib = temp.path().join("lib.rs");
        std::fs::write(&lib, "pub mod main;").unwrap();
        file_cache::bump_epoch();
        assert!(declares_sibling_file(&lib, "main"));
        let computes = file_cache::derived_computes();
        std::fs::write(&lib, "pub mod other;").unwrap();
        assert!(declares_sibling_file(&lib, "main"), "same epoch");
        assert!(!declares_sibling_file(&lib, "other"), "the file as read");
        assert_eq!(file_cache::derived_computes(), computes, "no parse");
        file_cache::bump_epoch();
        assert_eq!(declares_sibling_file(&lib, "main"), !sees_edit);
        assert!(!declares_sibling_file(&temp.path().join("gone.rs"), "main"));
    }

    /// Most roots do not hold the word: that takes no parse of them.
    #[test]
    fn a_root_without_the_name_is_not_parsed() {
        let temp = tempfile::TempDir::new().unwrap();
        let lib = temp.path().join("lib.rs");
        std::fs::write(&lib, "pub mod other;").unwrap();
        file_cache::bump_epoch();
        let parses = file_cache::facet_parses();
        assert_eq!(layout_for(temp.path(), None).roots.len(), 2);
        assert!(!super::declares_sibling_file(&lib, "main"));
        assert_eq!(file_cache::facet_parses(), parses);
        assert!(super::declares_sibling_file(&lib, "other"));
        assert_eq!(file_cache::facet_parses(), parses + 1);
    }

    /// The files around a file tell its module, whichever declaration loads it:
    /// the file itself is not parsed for it, and need not even parse.
    #[rstest::rstest]
    #[case::by_its_name("mod a;", "src/a.rs", "crate::a", 1)]
    #[case::mod_rs("mod a;", "src/a/mod.rs", "crate::a", 1)]
    #[case::below_another("mod b;", "src/b/a.rs", "crate::b::a", 2)]
    #[case::by_a_path("#[path = \"a.rs\"] mod c;", "src/a.rs", "crate::c", 1)]
    #[case::by_a_path_below("mod b;", "src/a.rs", "crate::b::d", 2)]
    #[case::the_root("", "src/lib.rs", "crate", 0)]
    #[case::not_loaded("", "src/a.rs", "crate::a", 1)]
    fn a_file_is_placed_without_a_parse_of_it(
        #[case] root: &str,
        #[case] file: &str,
        #[case] expected: &str,
        #[case] parses: usize,
    ) {
        let dir = tempfile::TempDir::new().unwrap();
        for (path, content) in [
            ("src/b.rs", "mod a; #[path = \"a.rs\"] mod d;"),
            (file, "struct {"),
            ("src/lib.rs", root),
        ] {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        file_cache::bump_epoch();
        let parsed = file_cache::facet_parses();
        let module = layout_for(dir.path(), None).module_path_of(&dir.path().join(file));
        assert_eq!(module.join("::"), expected);
        assert_eq!(file_cache::facet_parses() - parsed, parses);
    }

    /// The files a type is derived in are placed without a parse of them, and a file that
    /// names no module is not opened on the way to one no parent declares.
    #[test]
    fn placing_a_file_parses_the_ones_around_it_alone() {
        let dir = tempfile::TempDir::new().unwrap();
        for (path, content) in [
            ("lib.rs", "mod models; mod plain;"),
            ("models/mod.rs", "mod post; mod user;"),
            ("models/post.rs", "pub struct Post; // mod"),
            ("models/user.rs", "pub struct User { mod_id: u8 }"),
            ("plain.rs", "fn module() -> &'static str { \"mod\" }"),
            ("stray.rs", "pub struct Stray;"),
        ] {
            let path = dir.path().join("src").join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        file_cache::bump_epoch();
        for (file, module, parses) in [
            ("models/user.rs", "crate::models::user", 2),
            ("models/post.rs", "crate::models::post", 0),
            ("stray.rs", "crate::stray", 0),
        ] {
            let before = file_cache::facet_parses();
            let file = dir.path().join("src").join(file);
            let found = layout_for(dir.path(), None).module_path_of(&file);
            assert_eq!(found.join("::"), module);
            assert_eq!(file_cache::facet_parses() - before, parses, "{module}");
        }
    }

    /// The walk reads the `mod` index with `descend`'s rules: an inline block
    /// and a `#[path]` inside it, a `cfg`-disabled twin skipped, an undecided
    /// `cfg_attr` path not followed, a non-mod-rs parent's directory, an
    /// unparsable root.
    #[rstest::rstest]
    #[case::inline_path(
        "mod outer { #[path = \"deep/x.rs\"] pub mod renamed; }",
        &[],
        "src/outer/deep/x.rs",
        "crate::outer::renamed"
    )]
    #[case::inline_block_path(
        "#[path = \"blk\"] mod outer { pub mod inner; }",
        &[],
        "src/blk/inner.rs",
        "crate::outer::inner"
    )]
    #[case::disabled_twin(
        "#[cfg(any())] #[path = \"gen/a.rs\"] mod a; #[path = \"gen/b.rs\"] mod a;",
        &[],
        "src/gen/b.rs",
        "crate::a"
    )]
    #[case::undecided(
        "#[cfg_attr(unix, path = \"gen/u.rs\")] mod u;",
        &[],
        "src/gen/u.rs",
        "crate::gen::u"
    )]
    #[case::non_mod_rs_parent(
        "mod parent;",
        &[("src/parent.rs", "#[path = \"other/z.rs\"] mod zed;")],
        "src/other/z.rs",
        "crate::parent::zed"
    )]
    #[case::nested_file_child(
        "mod parent;",
        &[("src/parent.rs", "mod kid;"), ("src/parent/kid.rs", "")],
        "src/parent/kid.rs",
        "crate::parent::kid"
    )]
    #[case::mod_rs_child(
        "mod parent;",
        &[("src/parent/mod.rs", "mod kid;"), ("src/parent/kid.rs", "")],
        "src/parent/kid.rs",
        "crate::parent::kid"
    )]
    #[case::outside_the_module_directory(
        "mod a; #[path = \"../shared.rs\"] mod shared;",
        &[("src/a.rs", "struct A;")],
        "shared.rs",
        "crate::shared"
    )]
    #[case::outside_and_undeclared("mod a;", &[("src/a.rs", "")], "shared.rs", "crate")]
    #[case::unparsable_root("mod {", &[], "src/gen/q.rs", "crate::gen::q")]
    fn the_walk_follows_the_module_tree(
        #[case] lib: &str,
        #[case] others: &[(&str, &str)],
        #[case] file: &str,
        #[case] expected: &str,
    ) {
        let dir = tempfile::TempDir::new().unwrap();
        let write = |path: &str, content: &str| {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        };
        write("src/lib.rs", lib);
        for (path, content) in others {
            write(path, content);
        }
        write(file, "");
        file_cache::bump_epoch();
        let module = layout_for(dir.path(), None).module_path_of(&dir.path().join(file));
        assert_eq!(module.join("::"), expected);
    }
}
