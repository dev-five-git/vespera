//! The `mod` chain of each route file in the route folder, read off the
//! declarations that load it.
//!
//! [`ModuleTable::new`] walks the declarations from the folder's own declarers
//! (`<folder>/mod.rs`, and `<folder>.rs` beside the folder) with rustc's
//! directory rules: a by-name `mod x;` loads `<dir>/x.rs` or `<dir>/x/mod.rs`,
//! where `<dir>` is the directory its declarer's children sit in; a `#[path]`
//! is relative to the directory of the file declaring it, and the file it names
//! owns the directory it sits in for its own `mod`s. Every declaration is
//! followed wherever its `#[path]` leads, so a route file loaded through a
//! `#[path]` declared in a file of another directory (`routes/admin.rs`
//! declaring `#[path = "helpers/x.rs"] mod x;`) is the module `routes::admin::x`,
//! whatever its own directory is. Inline `mod name { .. }` blocks are walked
//! too: their `mod`s load files under `<dir>/name/` (or the `#[path]` of the
//! block), carrying the block's own `#[cfg(..)]` chain. Only `mod` items of a
//! declarer's top level and of such blocks count.
//!
//! A route file the folder's declarers do not load may still be part of the
//! crate: `#[path = "routes/admin.rs"] mod admin;` in `src/lib.rs` makes
//! `routes/admin.rs` the module `crate::admin`. When some route file of the
//! scan is left without a chain down to itself, [`ModuleTable::for_files`]
//! walks the declarations again from the crate root of the target being
//! compiled (`crate_layout`), with the same rules, and keeps the chains that
//! reach further than the folder's own: those are call paths from the crate
//! root, not from the folder module ([`ModuleTable::crate_rooted`]). A crate
//! whose route files are all loaded by the folder's declarers never pays for
//! that second walk, which reads every module file the crate root reaches. It
//! is the walk of the crate the folder is in: a folder outside the crate being
//! compiled has no root to be loaded from (the route folder of `vespera!` is
//! always `<manifest dir>/src/<dir>`, see `route_dir`).
//!
//! The folder module itself is asked of the module tree too ([`folder_module`]).

use crate::gather::Gather as _;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use super::module_scope::{cfg_predicates, gated_path_arms, sibling_rs_file, undecided_cfgs};
use super::test_scope::same_spelling_key;
use crate::file_utils::file_to_segments;

/// One `mod` declaration on the way to a route file: the Rust name it is
/// declared under and its own `#[cfg(..)]` predicates.
#[derive(Clone)]
struct Step {
    name: String,
    cfgs: Vec<String>,
}

/// The `mod` chains that load each route file of a folder, by the route file's
/// segments relative to the folder. A chain is every declaration from the
/// folder's declarers down to the file, in order; a file several declarations
/// load (cfg-disjoint twins) has several chains.
pub(super) struct ModuleTable {
    by_segments: Chains,
    /// The chains from the crate root (see the module docs): empty unless a
    /// route file of the scan was left unloaded by the folder's declarers.
    from_root: Chains,
    /// The module of the folder where its name does not tell it ([`folder_module`]).
    folder: Option<Vec<String>>,
}

/// The `mod` chains loading each route file, by the file's segments.
type Chains = HashMap<Vec<String>, Vec<Vec<Step>>>;

/// The chains loading one route file and where they start.
struct Loaded<'a> {
    /// How many leading segments of the file the chains load.
    depth: usize,
    chains: &'a Vec<Vec<Step>>,
    /// Whether the chains start at the crate root (else at the folder module).
    crate_rooted: bool,
}

/// The longest leading run of `segments` some declaration of `table` loads
/// (the file itself, or the module above it) with the chains loading it.
fn loaded_in<'a>(table: &'a Chains, segments: &[String]) -> Option<(usize, &'a Vec<Vec<Step>>)> {
    (1..=segments.len())
        .rev()
        .find_map(|depth| table.get(&segments[..depth]).map(|chains| (depth, chains)))
}

impl ModuleTable {
    /// The table of the route folder `folder_path` for the scanned route
    /// `files`, kept while none of the files its walk read changed
    /// (`file_cache::Tracked`, confirmed once per epoch) and the scan lists
    /// the same files: a `vespera!` cache miss asks for it twice, for the
    /// route-cache key and for the collection.
    pub(super) fn shared(folder_path: &Path, files: &[&Path]) -> std::rc::Rc<Self> {
        type Key = (PathBuf, u64);
        type Memo = crate::schema_macro::file_cache::TrackedMemo<Key, std::rc::Rc<ModuleTable>>;
        thread_local! {
            // Swept like every path-keyed cache (`file_cache::sweep`).
            static MEMO: std::cell::RefCell<Memo> = std::cell::RefCell::new(Memo::new());
        }
        let key = (folder_path.to_path_buf(), files_key(files));
        if let Some(table) = MEMO.with(|memo| memo.borrow_mut().get(&key)) {
            return table;
        }
        let entry = crate::schema_macro::file_cache::Tracked::compute(|| {
            std::rc::Rc::new(Self::for_files(folder_path, files))
        });
        let table = std::rc::Rc::clone(entry.peek());
        MEMO.with(|memo| memo.borrow_mut().insert(key, entry));
        table
    }

    /// The table of the route folder `folder_path`, read off the folder's own
    /// declarers.
    pub(super) fn new(folder_path: &Path) -> Self {
        let folder = fold_dots(folder_path);
        let mut walk = Walk::of(&folder);
        walk.declarer(&folder.join("mod.rs"), &folder);
        walk.declarer(&sibling_rs_file(&folder), &folder);
        Self {
            by_segments: walk.by_segments,
            from_root: HashMap::new(),
            folder: None,
        }
    }

    /// [`Self::new`], then the walk from the crate root when one of the
    /// scanned route `files` is not loaded down to itself by the folder's
    /// declarers (see the module docs).
    pub(super) fn for_files(folder_path: &Path, files: &[&Path]) -> Self {
        let mut table = Self::new(folder_path);
        let layout = in_the_crate(folder_path)
            .then(crate::schema_macro::crate_layout::crate_layout)
            .flatten();
        let Some(layout) = layout else {
            return table;
        };
        table.folder = folder_module(&fold_dots(folder_path), &layout);
        let unloaded = files.iter().any(|file| {
            file.extension().is_some_and(|extension| extension == "rs")
                && file.strip_prefix(folder_path).is_ok_and(|relative| {
                    let segments = file_to_segments(relative, folder_path);
                    let loaded = loaded_in(&table.by_segments, &segments);
                    loaded.map_or(0, |(depth, _)| depth) < segments.len()
                })
        });
        if unloaded {
            table.from_root = chains_from_root(&fold_dots(folder_path), &layout);
        }
        table
    }

    /// Whether the call path of the route file `segments` starts at the crate
    /// root: a declaration outside the folder loads it (see the module docs).
    /// Otherwise [`Self::declared_segments`] is relative to the folder module.
    pub(super) fn crate_rooted(&self, segments: &[String]) -> bool {
        self.loaded_chains(segments)
            .is_some_and(|loaded| loaded.crate_rooted)
    }

    /// The module of the route folder (`a::b`), where the crate does not declare it by the
    /// folder's place below `src/`.
    pub(super) fn folder_module(&self) -> Option<String> {
        self.folder.as_ref().map(|module| module.join("::"))
    }

    /// The names the route file with `segments` (relative to the folder) is
    /// called through: each module as its declaration names it (a `#[path]`
    /// module by its declaration), a segment no declaration loads keeping its
    /// own name.
    pub(super) fn declared_segments(&self, segments: &[String]) -> Vec<String> {
        self.resolve(segments).0
    }

    /// The `#[cfg(..)]` predicates (token text, ANDed) under which the route
    /// file with `segments` is part of the crate: none when an ungated
    /// declaration loads it.
    pub(super) fn cfg_predicates(&self, segments: &[String]) -> Vec<String> {
        self.resolve(segments).1
    }

    /// The two call paths (`a::b`) of the route file `segments` when its
    /// cfg-gated declarations name it differently: `#[cfg(unix)]
    /// #[path = "users_impl.rs"] mod users;` beside `#[cfg(not(unix))] mod
    /// users_impl;` loads one file under two names, and no single call path is
    /// right on both platforms. An ungated declaration loads the file in every
    /// build under its own name, so it is the call path and nothing conflicts
    /// (`pub mod shared;` beside an ungated `#[path]` twin).
    pub(super) fn name_conflict(&self, segments: &[String]) -> Option<(String, String)> {
        let chains = self.loaded_chains(segments)?.chains;
        if chains.iter().any(|chain| ungated(chain)) {
            return None;
        }
        let call_path = |chain: &[Step]| {
            chain
                .iter()
                .map(|step| step.name.as_str())
                .into_list()
                .join("::")
        };
        let first = call_path(chains.first()?);
        let other = chains
            .iter()
            .map(|chain| call_path(chain))
            .find(|path| *path != first)?;
        Some((first, other))
    }

    /// A hash of the whole table: the route-cache key covers it, so an edit to
    /// a declaration outside the folder (a `#[path]` declarer under `src/`)
    /// that changes a route file's module chain or predicates invalidates the
    /// cached router, even though no fingerprinted file changed.
    pub(super) fn digest(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        hash_chains(&self.by_segments, &mut hasher);
        // Hashed only when the crate root was walked: a crate that never needs
        // it keeps the digest it had before that walk existed.
        if !self.from_root.is_empty() {
            hash_chains(&self.from_root, &mut hasher);
        }
        if let Some(folder) = &self.folder {
            folder.hash(&mut hasher);
        }
        hasher.finish()
    }

    /// The chains loading the route file `segments`: the folder declarers'
    /// own, unless a declaration outside the folder loads more of it (the
    /// file itself where the folder only loads a module above it, or nothing).
    fn loaded_chains(&self, segments: &[String]) -> Option<Loaded<'_>> {
        let folder = loaded_in(&self.by_segments, segments);
        let folder_depth = folder.map_or(0, |(depth, _)| depth);
        let rooted = loaded_in(&self.from_root, segments)
            .filter(|(depth, _)| *depth > folder_depth)
            .map(|(depth, chains)| Loaded {
                depth,
                chains,
                crate_rooted: true,
            });
        rooted.or_else(|| {
            folder.map(|(depth, chains)| Loaded {
                depth,
                chains,
                crate_rooted: false,
            })
        })
    }

    /// The call-path names and the predicates of the route file `segments`.
    fn resolve(&self, segments: &[String]) -> (Vec<String>, Vec<String>) {
        // The rest of `segments` past the loaded run keep their own names. They
        // sit inside the loaded module (a file no `mod` names under a gated
        // module is still that module's child), so they carry its predicates:
        // a route file the walk cannot see is compiled out with its parent.
        let Some(Loaded { depth, chains, .. }) = self.loaded_chains(segments) else {
            return (segments.to_vec(), Vec::new());
        };
        // The call path is an ungated chain's name when one exists (it loads
        // the file in every build), else the first chain's.
        let chain = chains
            .iter()
            .find(|chain| ungated(chain))
            .unwrap_or(&chains[0]);
        let mut names: Vec<String> = chain.iter().map(|step| step.name.clone()).into_list();
        names.extend_from_slice(&segments[depth..]);
        let per_chain: Vec<Vec<String>> = chains
            .iter()
            .map(|chain| {
                chain
                    .iter()
                    .flat_map(|step| step.cfgs.iter().cloned())
                    .into_list()
            })
            .into_list();
        (names, declared_cfg(&per_chain))
    }
}

/// The walk of [`ModuleTable::new`].
struct Walk<'a> {
    folder: &'a Path,
    by_segments: HashMap<Vec<String>, Vec<Vec<Step>>>,
    /// The declarations from the folder's declarers down to the one being read.
    chain: Vec<Step>,
    /// The declaring files on the current chain: a `#[path]` cycle ends there.
    on_path: HashSet<PathBuf>,
    /// The `mod` declarations the walk may still read (see
    /// [`MODULE_VISIT_BUDGET`]).
    budget: usize,
}

/// How many `mod` declarations one [`ModuleTable::new`] walk reads. Each read
/// records one chain, and a chain is the call path of a route file, so the
/// count is bounded by the declarations a real crate writes. A `#[path]` that
/// declares the same files again at every level multiplies the chains (2^depth
/// for two declarations per level). Past this bound the walk skips the
/// declarations it has not read, so their route files get no recorded chain
/// and keep their own segments as call path (see [`ModuleTable::resolve`]).
const MODULE_VISIT_BUDGET: usize = 4096;

/// Feed `table` to `hasher`, in segment order.
fn hash_chains(table: &Chains, hasher: &mut DefaultHasher) {
    let mut entries: Vec<(&Vec<String>, &Vec<Vec<Step>>)> = table.iter().into_list();
    entries.sort_unstable_by(|left, right| left.0.cmp(right.0));
    for (segments, chains) in entries {
        segments.hash(hasher);
        chains.len().hash(hasher);
        for chain in chains {
            chain.len().hash(hasher);
            for step in chain {
                step.name.hash(hasher);
                step.cfgs.hash(hasher);
            }
        }
    }
}

/// A hash of the scanned route file list (in scan order).
fn files_key(files: &[&Path]) -> u64 {
    let mut hasher = DefaultHasher::new();
    files.hash(&mut hasher);
    hasher.finish()
}

/// Whether `folder` lies in the crate being compiled (below its manifest
/// directory): only then can the crate root load one of its files.
fn in_the_crate(folder: &Path) -> bool {
    crate::schema_macro::file_cache::get_manifest_dir()
        .is_some_and(|manifest| fold_dots(folder).starts_with(fold_dots(Path::new(&manifest))))
}

/// The module (its segments below the crate root) of the route `folder` (already folded),
/// when that is not its place below `src/`: a binary with route files of its own
/// (`src/bin/server/main.rs` beside `src/bin/server/routes/`, `dir =
/// "bin/server/routes"`) has them as `crate::routes`, and a `#[path = "routes/mod.rs"] mod
/// api;` loads the folder under another name.
///
/// The usual crate pays for the facts of the files that could declare it so (the crate
/// root, in most): the module tree is asked only where one of them has a `#[path]`.
fn folder_module(
    folder: &Path,
    layout: &crate::schema_macro::crate_layout::CrateLayout,
) -> Option<Vec<String>> {
    use crate::schema_macro::file_cache::{get_manifest_dir, is_file};
    let src = fold_dots(&Path::new(&get_manifest_dir()?).join("src"));
    let named = folder.strip_prefix(&src).ok()?;
    let declarers = |dir: &Path| [dir.join("mod.rs"), sibling_rs_file(dir)];
    if fold_dots(&layout.module_dir) == src {
        let around = named
            .ancestors()
            .skip(1)
            .filter(|dir| *dir != Path::new(""));
        let around = around.flat_map(|dir| declarers(&src.join(dir)));
        let mut files = layout.roots.iter().cloned().chain(around);
        if !files.any(|file| {
            super::file_facts::of(&file)
                .is_some_and(|facts| facts.declared.iter().any(DeclaredMod::has_path))
        }) {
            return None;
        }
    }
    let declarer = declarers(folder).into_iter().find(|file| is_file(file))?;
    let module = layout.loaded_module_of(&declarer)?;
    let module = &module[1..];
    let as_named = named.iter().eq(module.iter().map(std::ffi::OsStr::new));
    (!module.is_empty() && !as_named).then(|| module.to_vec())
}

/// The chains from the crate root of `layout` to the route files of `folder`
/// (already folded): the walk of the first root file that exists, with the
/// rules of the folder walk. Empty when the crate has no root on disk.
fn chains_from_root(
    folder: &Path,
    layout: &crate::schema_macro::crate_layout::CrateLayout,
) -> Chains {
    let mut walk = Walk::of(folder);
    let root = layout
        .roots
        .iter()
        .find(|root| crate::schema_macro::file_cache::is_file(root));
    if let Some(root) = root {
        // A custom target root (`[lib] path = ".."`) is the compiler's own
        // argument, which cargo gives relative to the directory it runs rustc
        // in. The folder is absolute, so the files of the walk must be too.
        let cwd = crate::schema_macro::file_cache::current_dir();
        let absolute = |path: &Path| fold_dots(&cwd.join(path));
        walk.declarer(&absolute(root), &absolute(&layout.module_dir));
    }
    walk.by_segments
}

impl<'a> Walk<'a> {
    /// A walk recording the chains of the route files of `folder`.
    fn of(folder: &'a Path) -> Self {
        Self {
            folder,
            by_segments: HashMap::new(),
            chain: Vec::new(),
            on_path: HashSet::new(),
            budget: MODULE_VISIT_BUDGET,
        }
    }
}

impl Walk<'_> {
    /// Reads the `mod`s `declarer` declares, whose children sit in `children_dir`.
    fn declarer(&mut self, declarer: &Path, children_dir: &Path) {
        // Keyed by the canonical spelling: a directory symlink loop reaches the
        // same declaring file under a longer lexical path at every level.
        let key = same_spelling_key(declarer).unwrap_or_else(|| declarer.to_path_buf());
        if !self.on_path.insert(key.clone()) {
            return;
        }
        let dir = declarer.parent().unwrap_or(children_dir);
        // A file that does not exist declares none.
        if let Some(facts) = super::file_facts::of(declarer) {
            for module in &facts.declared {
                self.module(dir, children_dir, module);
            }
        }
        self.on_path.remove(&key);
    }

    /// One `mod` of a declarer whose `mod`s sit in `dir` (a `#[path]` is
    /// relative to it) and whose by-name children sit in `children_dir`: the
    /// chain through it is recorded under the segments of the route file it
    /// loads, then the files it loads are read. A `#[path]` that names no
    /// route file segment (`mod.rs` of the folder, or an empty value) loads the
    /// module by its own name, as without one.
    fn module(&mut self, dir: &Path, children_dir: &Path, module: &DeclaredMod) {
        if self.budget == 0 {
            return;
        }
        self.budget -= 1;
        if let Some(content) = &module.inline {
            // An inline block loads no file itself: its `mod`s sit in the
            // directory it names (`#[path]`, else `<children_dir>/<name>`). An
            // empty `#[path = ""]` names the declarer's own directory, as rustc
            // resolves `dir.join("")` (verified with a scratch crate).
            let inline_dir = module.path.as_deref().map_or_else(
                || children_dir.join(&module.name),
                |path| fold_dots(&dir.join(path)),
            );
            self.chain.push(Step {
                name: module.name.clone(),
                cfgs: module.cfgs.clone(),
            });
            for inner in content {
                self.module(&inline_dir, &inline_dir, inner);
            }
            self.chain.pop();
            return;
        }
        let by_path = module
            .path
            .as_deref()
            .filter(|path| !path.is_empty())
            .map(|path| fold_dots(&dir.join(path)))
            .filter(|file| self.segments(file) != Some(Vec::new()));
        let (segments, loads) = by_path.map_or_else(
            || self.by_name(children_dir, &module.name),
            |file| self.loaded_file(file),
        );
        self.chain.push(Step {
            name: module.name.clone(),
            cfgs: module.cfgs.clone(),
        });
        if let Some(segments) = segments.filter(|segments| !segments.is_empty()) {
            self.by_segments
                .entry(segments)
                .or_default()
                .push(self.chain.clone());
        }
        for (file, children) in loads {
            self.declarer(&file, &children);
        }
        self.chain.pop();
    }

    /// The route-file segments and the files a `mod` loads by a `#[path]` of
    /// `file`, each with the directory its own `mod`s sit in.
    fn loaded_file(&self, file: PathBuf) -> (Option<Vec<String>>, Vec<(PathBuf, PathBuf)>) {
        let children = file.parent().map_or_else(PathBuf::new, Path::to_path_buf);
        (self.segments(&file), vec![(file, children)])
    }

    /// The by-name `mod name;` of a declarer whose children sit in
    /// `children_dir`: the route-file segments and both files it may load
    /// (`<name>.rs` or `<name>/mod.rs`, each with the directory `<name>/`).
    fn by_name(
        &self,
        children_dir: &Path,
        name: &str,
    ) -> (Option<Vec<String>>, Vec<(PathBuf, PathBuf)>) {
        let base = children_dir.join(name);
        (
            self.segments(&base),
            vec![
                (sibling_rs_file(&base), base.clone()),
                (base.join("mod.rs"), base),
            ],
        )
    }

    /// The route-file segments of `file` relative to the folder, `None` when it
    /// lies outside the folder (it is never a route file).
    fn segments(&self, file: &Path) -> Option<Vec<String>> {
        file.strip_prefix(self.folder)
            .ok()
            .map(|relative| file_to_segments(relative, Path::new("")))
    }
}

/// A chain no `#[cfg(..)]` gates: it loads the file in every build.
fn ungated(chain: &[Step]) -> bool {
    chain.iter().all(|step| step.cfgs.is_empty())
}

/// The predicates under which the `mod` declarations of one module load it,
/// one list per chain (each chain's predicates are ANDed). An ungated chain
/// loads the module in every build, so nothing gates it. Cfg-disjoint twins
/// are ORed (only one of them is compiled per build): `#[cfg(unix)] mod m;`
/// beside `#[cfg(not(unix))] mod m;` is `any(all(unix), all(not(unix)))`.
fn declared_cfg(chains: &[Vec<String>]) -> Vec<String> {
    if chains.iter().any(Vec::is_empty) {
        return Vec::new();
    }
    match chains {
        [single] => single.clone(),
        many => {
            let twins: Vec<String> = many
                .iter()
                .map(|cfgs| format!("all({})", cfgs.join(", ")))
                .into_list();
            vec![format!("any({})", twins.join(", "))]
        }
    }
}

/// One `mod` a declarer makes: the Rust name it is declared under, its
/// `#[path]` literal (`None` without one), its `#[cfg(..)]` predicates and,
/// for an inline `mod name { .. }` block, the `mod`s inside it.
///
/// A declarer's top-level `mod`s are read once per file version
/// (`file_facts`, none when the file does not parse); its own inner
/// `#![cfg(..)]` gates every `mod` it declares, as an outer `#[cfg(..)]` on
/// each would, so `file_facts` adds those predicates to each.
#[derive(Clone)]
#[cfg_attr(test, derive(Debug, PartialEq))]
pub(super) struct DeclaredMod {
    name: String,
    path: Option<String>,
    pub(super) cfgs: Vec<String>,
    inline: Option<Vec<Self>>,
}

impl DeclaredMod {
    /// Whether it, or a `mod` of its inline block, has a `#[path]`.
    fn has_path(&self) -> bool {
        self.path.is_some() || self.inline.iter().flatten().any(Self::has_path)
    }
}

/// The `mod` items among `items`, each with the `mod`s of its inline block.
pub(super) fn declared_items(items: &[syn::Item]) -> Vec<DeclaredMod> {
    items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Mod(module) => Some(declared_variants(module)),
            _ => None,
        })
        .flatten()
        .into_list()
}

/// The declarations one `mod` item makes. A `#[path]` (direct, or a
/// `cfg_attr(p, path = ..)`) loads the file its path names. Every `cfg_attr`
/// makes the two declarations the cfg-disjoint twins `#[cfg(p)] #[path]` and
/// `#[cfg(not(p))]` would: the file under the path while `p` holds, the file
/// under its own name otherwise (R71-MR1-L1). A `p` this build decides gates
/// only the file it does not load (`gated_path_arms`), which is then mounted
/// under that `#[cfg(..)]` like any gated module; the predicates the build
/// satisfies are dropped (`module_scope::undecided_cfgs`), so the file it does
/// load is declared as before.
fn declared_variants(module: &syn::ItemMod) -> Vec<DeclaredMod> {
    let name = crate::parser::strip_raw_prefix_owned(module.ident.to_string());
    let cfgs = cfg_predicates(&module.attrs);
    let inline = module
        .content
        .as_ref()
        .map(|(_, content)| declared_items(content));
    let declare = |path: Option<String>, cfgs: Vec<String>| DeclaredMod {
        name: name.clone(),
        path,
        cfgs,
        inline: inline.clone(),
    };
    if module.attrs.iter().any(|attr| attr.path().is_ident("path")) {
        return vec![declare(declared_path(module), cfgs)];
    }
    // rustc loads the first `path` its `cfg_attr`s leave (R73-MR1-L1): each
    // arm's file carries the negations of the arms before it, and the
    // own-name file is gated by the negation of every one.
    let arms = gated_path_arms(&module.attrs);
    let mut variants: Vec<DeclaredMod> = arms
        .arms
        .into_iter()
        .map(|arm| {
            declare(
                Some(arm.path),
                [cfgs.clone(), undecided_cfgs(arm.cfgs)].concat(),
            )
        })
        .into_list();
    if let Some(own_name) = arms.own_name {
        variants.push(declare(None, [cfgs, undecided_cfgs(own_name)].concat()));
    }
    variants
}

/// The string literal value of `expr`.
fn literal_string(expr: &syn::Expr) -> Option<String> {
    match expr {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(value),
            ..
        }) => Some(value.value()),
        _ => None,
    }
}

/// The literal `#[path = ".."]` of a `mod` declaration, if it has one.
fn declared_path(module: &syn::ItemMod) -> Option<String> {
    module
        .attrs
        .iter()
        .find(|attr| attr.path().is_ident("path"))
        .and_then(|attr| attr.meta.require_name_value().ok())
        .and_then(|named| literal_string(&named.value))
}

/// `path` with its `.` and `..` components folded away (no filesystem access).
fn fold_dots(path: &Path) -> PathBuf {
    let mut folded = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                folded.pop();
            }
            other => folded.push(other),
        }
    }
    folded
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_budget;
#[cfg(test)]
mod tests_crate_root;
