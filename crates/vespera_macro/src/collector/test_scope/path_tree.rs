//! The files a `#[path]` module loads, found by walking the module tree from
//! its target file.
//!
//! rustc's directory rules, checked against rustc (`cargo check` of a
//! `#[path = "beside/support.rs"] mod s;` crate whose `support.rs` declares
//! `mod child;`, which resolves to `beside/child.rs`, not
//! `beside/support/child.rs`):
//!
//! - A file loaded through a `#[path]` attribute owns the directory it sits
//!   in for its own `mod`s, whatever its name (`beside/support.rs` ->
//!   `beside/`).
//! - A by-name `mod x;` loads `<dir>/x.rs` or `<dir>/x/mod.rs`, where `<dir>`
//!   is the module's directory: a mod-rs file's directory, or the directory
//!   named after a non-mod-rs file (`routes.rs` -> `routes/`).
//! - A `#[path]` on a module outside inline blocks is relative to the
//!   directory of the file declaring it; inside an inline `mod a { .. }` it is
//!   relative to the module's directory (`<dir>/a/`).
//! - An inline `#[path = "d"] mod h { .. }` names the directory its children
//!   load from (`<dir>/d/`, not `<dir>/h/`): the `#[path]` value replaces the
//!   module name as that block's directory segment. Outside any inline block
//!   `<dir>` is the declaring file's directory, not the directory named after a
//!   non-mod-rs file: `src/routes.rs` holding `#[path = "d"] mod h { mod x; }`
//!   loads `src/d/x.rs` (checked against rustc, `cargo run` of a scratch crate).
//!
//! The tree is walked from the target, so it covers each child module of a
//! path-loaded file, however deep. Ungated edges only, for the modules every
//! build loads ([`Reach::OpenOnly`]).

use crate::gather::Gather as _;
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use syn::Item;

use super::path_variants::path_variants;
use super::{attrs_test_only, lexical, same_spelling_key};
use crate::collector::alias_names::AliasNames;
use crate::schema_macro::file_cache;

/// Which edges of a `#[path]` target's module tree a walk follows.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Reach {
    /// Only the `mod` declarations no `cfg(test)` build can leave out.
    OpenOnly,
    /// Every `mod` declaration the tree holds, gated or not.
    Any,
}

/// One inline `mod name { .. }` block a `mod` declaration sits in.
#[derive(Clone)]
#[cfg_attr(test, derive(Debug, PartialEq))]
struct Block {
    /// Unique within its file (the blocks are numbered in source order).
    id: usize,
    /// The directory segment its children load from: its `#[path]` value, or
    /// its name.
    dir: String,
    /// A top-level block (no enclosing inline module) with a `#[path]`: rustc
    /// resolves that value against the declaring file's directory, not the
    /// directory of its child modules.
    file_relative: bool,
}

/// One `mod` declaration of a file.
#[derive(Clone)]
#[cfg_attr(test, derive(Debug, PartialEq))]
struct ModDecl {
    /// The inline `mod name { .. }` blocks it sits in, outermost first.
    inline: Vec<Block>,
    /// Its own name (unraw).
    name: String,
    /// The value of its `#[path]`, when it is a string literal.
    path: Option<String>,
    /// Gated by a test-only `cfg`, on it or on an enclosing inline module.
    gated: bool,
}

/// An inline module that carries a `#[path]` (`#[path = "d"] mod h { .. }`).
/// It names no file, but the files its own `mod`s load are a tree of their
/// own, walked from it as a [`TreeRoot::Block`].
#[derive(Clone)]
#[cfg_attr(test, derive(Debug, PartialEq))]
struct PathBlock {
    id: usize,
    gated: bool,
}

/// The `mod` declarations of a file.
#[derive(Default)]
#[cfg_attr(test, derive(Debug, PartialEq))]
pub(in crate::collector) struct ModDecls {
    decls: Vec<ModDecl>,
    path_blocks: Vec<PathBlock>,
}

/// The `mod` declarations of `file` (none when it is unreadable or does not
/// parse), read off its `file_facts`.
fn mod_decls(file: &Path) -> std::sync::Arc<crate::collector::file_facts::FileFacts> {
    crate::collector::file_facts::of(file).unwrap_or_default()
}

/// The [`ModDecls`] of a file's `items`. `inner_test_only`: the file's own
/// inner `#![cfg(..)]` is test-only, which gates every `mod` it declares
/// (R93-MR1-M1), as an outer `cfg` on each would.
pub(in crate::collector) fn mod_decls_of(items: &[Item], inner_test_only: bool) -> ModDecls {
    let mut collector = Collector::default();
    collector.items(items, &mut Vec::new(), inner_test_only);
    ModDecls {
        decls: collector.decls,
        path_blocks: collector.path_blocks,
    }
}

/// Gathers a file's [`ModDecls`] while walking its items.
#[derive(Default)]
struct Collector {
    decls: Vec<ModDecl>,
    path_blocks: Vec<PathBlock>,
    /// The inline blocks numbered so far.
    blocks: usize,
}

impl Collector {
    /// Collect the `mod` declarations among `items`, recursing into inline
    /// modules (`inline` names the blocks around `items`; `within_gated` says
    /// they sit in a test-only inline module).
    fn items(&mut self, items: &[Item], inline: &mut Vec<Block>, within_gated: bool) {
        for item in items {
            let Item::Mod(module) = item else { continue };
            let name = syn::ext::IdentExt::unraw(&module.ident).to_string();
            let gated = within_gated || attrs_test_only(&module.attrs);
            match &module.content {
                // One block per variant, as module_tree declares one per
                // variant: an undecided `cfg_attr` path loads the inline
                // block's children from its arm's directory (R81-MR1-L2)
                // and from the module's own name's directory otherwise.
                Some((_, nested)) => {
                    for variant in path_variants(&module.attrs) {
                        let id = self.blocks;
                        self.blocks += 1;
                        let variant_gated = gated || variant.test_only;
                        if variant.path.is_some() {
                            self.path_blocks.push(PathBlock {
                                id,
                                gated: variant_gated,
                            });
                        }
                        inline.push(Block {
                            id,
                            file_relative: inline.is_empty() && variant.path.is_some(),
                            dir: variant.path.unwrap_or_else(|| name.clone()),
                        });
                        self.items(nested, inline, variant_gated);
                        inline.pop();
                    }
                }
                // One declaration per variant: an undecided `cfg_attr` path
                // also keeps the file under the module's own name (R71-MR1-L1).
                None => {
                    for variant in path_variants(&module.attrs) {
                        self.decls.push(ModDecl {
                            inline: inline.clone(),
                            name: name.clone(),
                            path: variant.path,
                            gated: gated || variant.test_only,
                        });
                    }
                }
            }
        }
    }
}

/// Where a module tree walk starts.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum TreeRoot {
    /// A file a `#[path]` attribute loads; its children sit beside it.
    File(PathBuf),
    /// The inline module `id` of `declarer` that carries a `#[path]`: the
    /// files its own `mod`s load (`children_dir` is the directory `declarer`
    /// loads its children from).
    Block {
        declarer: PathBuf,
        children_dir: PathBuf,
        id: usize,
    },
}

/// A file of a module tree and the directory its child modules are loaded
/// from.
struct Node {
    file: PathBuf,
    children_dir: PathBuf,
}

/// The [`same_spelling_key`]s of the files a walk from `root` loads (through
/// the edges `reach` allows). A [`TreeRoot::File`] is taken as loaded by a
/// `#[path]` attribute, so its children sit beside it. Files a `mod` names
/// but which do not exist simply hold no declarations.
pub(super) fn tree_of(root: &TreeRoot, reach: Reach) -> HashSet<PathBuf> {
    let mut pending = start_nodes(root, reach);
    let mut found = HashSet::new();
    // Visited by (file, children_dir): a file reached from two directories
    // loads different by-name children each time (R82-MR1-L1).
    let mut visited = HashSet::new();
    while let Some(Node { file, children_dir }) = pending.pop() {
        let key = same_spelling_key(&file).unwrap_or_else(|| file.clone());
        if visited.insert(visit_key(&key, &children_dir)) {
            found.insert(key);
            pending.extend(children(&file, &children_dir, reach, None));
        }
    }
    found
}

/// The cycle-guard key of a visited node: its file and its child directory,
/// both by canonical spelling. A directory link back into the tree (`mod
/// loop_back;` over `loop_back -> routes`) reaches the same file from a new
/// lexical directory each time, so the lexical spelling never repeats; the
/// canonical one does (R83-MR1-L1). A directory with no canonical spelling
/// keeps its lexical one.
fn visit_key(file: &Path, children_dir: &Path) -> (PathBuf, PathBuf) {
    (
        file.to_path_buf(),
        same_spelling_key(children_dir).unwrap_or_else(|| children_dir.to_path_buf()),
    )
}

/// The nodes a walk from `root` starts with.
fn start_nodes(root: &TreeRoot, reach: Reach) -> Vec<Node> {
    match root {
        TreeRoot::File(target) => {
            let start = lexical(target).unwrap_or_else(|| target.clone());
            let start_dir = start.parent().map(Path::to_path_buf).unwrap_or_default();
            vec![Node {
                file: start,
                children_dir: start_dir,
            }]
        }
        TreeRoot::Block {
            declarer,
            children_dir,
            id,
        } => children(declarer, children_dir, reach, Some(*id)),
    }
}

/// The files the `mod` declarations of `file` load (`children_dir` is the
/// directory its child modules are loaded from), through the edges `reach`
/// allows. `within` keeps only the declarations inside the inline block with
/// that id.
fn children(file: &Path, children_dir: &Path, reach: Reach, within: Option<usize>) -> Vec<Node> {
    let mut nodes = Vec::new();
    let facts = mod_decls(file);
    for decl in facts.mod_decls.decls.iter().filter(|decl| {
        (reach == Reach::Any || !decl.gated)
            && within.is_none_or(|id| decl.inline.iter().any(|block| block.id == id))
    }) {
        if decl.path.is_some() {
            if let Some(child) = path_target(file, children_dir, decl) {
                nodes.push(Node {
                    children_dir: child.parent().map(Path::to_path_buf).unwrap_or_default(),
                    file: child,
                });
            }
        } else {
            // A by-name child: `<dir>/<name>.rs` or `<dir>/<name>/mod.rs` (the
            // one that exists is the module; the other holds no declarations).
            let child_dir = inline_dir(file, children_dir, decl).join(&decl.name);
            nodes.push(Node {
                file: child_dir.with_extension("rs"),
                children_dir: child_dir.clone(),
            });
            nodes.push(Node {
                file: child_dir.join("mod.rs"),
                children_dir: child_dir,
            });
        }
    }
    nodes
}

/// The directory a `mod` declaration of a file with child directory
/// `children_dir` is resolved in: its inline blocks nest under it, each by
/// its directory segment (`#[path]` value or name).
fn inline_dir(file: &Path, children_dir: &Path, decl: &ModDecl) -> PathBuf {
    let start = match decl.inline.first() {
        Some(block) if block.file_relative => {
            file.parent().map(Path::to_path_buf).unwrap_or_default()
        }
        _ => children_dir.to_path_buf(),
    };
    decl.inline
        .iter()
        .fold(start, |dir, block| dir.join(&block.dir))
}

/// The file a `#[path]` declaration names, the one rustc resolves: outside
/// inline blocks relative to the declaring file's directory, inside them to
/// the inline module's directory. A declaration with no `#[path]` names none.
fn path_target(file: &Path, children_dir: &Path, decl: &ModDecl) -> Option<PathBuf> {
    let path_value = decl.path.as_deref()?;
    let base = if decl.inline.is_empty() {
        file.parent().map(Path::to_path_buf).unwrap_or_default()
    } else {
        inline_dir(file, children_dir, decl)
    };
    lexical(&base.join(path_value))
}

/// A `#[path]` declaration of the crate: the file declaring it, what it names
/// ([`TreeRoot::File`] for a `mod` with a `#[path]`, [`TreeRoot::Block`] for
/// an inline module with one), and whether a test-only `cfg` gates it.
pub(super) struct PathDecl {
    pub(super) declarer: PathBuf,
    pub(super) target: TreeRoot,
    pub(super) gated: bool,
}

/// What the module files of a crate hold that is asked of the crate as a whole.
#[derive(Default)]
pub(in crate::collector) struct CrateWalk {
    /// Every `#[path]` declaration.
    pub(super) path_decls: Vec<PathDecl>,
    /// What its `type` aliases are called.
    pub(in crate::collector) aliases: std::rc::Rc<AliasNames>,
}

/// The [`CrateWalk`] of the crate whose sources are under `src_dir`. The
/// module tree is walked from `lib.rs` / `main.rs` / the
/// [`super::compiled_root`] `root` with rustc's directory rules and every
/// `cfg` ignored (a gated declaration is listed with `gated`). A file no
/// declaration reaches is not compiled, so its declarations are not listed.
///
/// The walk reads every module file of the crate, and each `vespera!`
/// expansion classifies files through several scopes (the route cache key,
/// the collector, the documented view): it is kept while none of the files
/// it read changed (`file_cache::Tracked`, confirmed once per epoch).
pub(in crate::collector) fn crate_walk(
    src_dir: &Path,
    root: Option<&Path>,
) -> std::rc::Rc<CrateWalk> {
    type Key = (PathBuf, Option<PathBuf>);
    type Memo = file_cache::TrackedMemo<Key, std::rc::Rc<CrateWalk>>;
    thread_local! {
        // Swept like every path-keyed cache (`file_cache::sweep`).
        static MEMO: RefCell<Memo> = RefCell::new(Memo::new());
    }
    let key = (src_dir.to_path_buf(), root.map(Path::to_path_buf));
    if let Some(found) = MEMO.with(|memo| memo.borrow_mut().get(&key)) {
        return found;
    }
    let walk = || std::rc::Rc::new(walk_crate(src_dir, root));
    let entry = file_cache::Tracked::compute(walk);
    let found = std::rc::Rc::clone(entry.peek());
    MEMO.with(|memo| memo.borrow_mut().insert(key, entry));
    found
}

/// [`crate_walk`], walked.
fn walk_crate(src_dir: &Path, root: Option<&Path>) -> CrateWalk {
    let mut decls = Vec::new();
    let mut aliases = AliasNames::default();
    // Visited by (file, children_dir), as in `tree_of` (R82-MR1-L1, canonical
    // directories R83-MR1-L1).
    let mut visited = HashSet::new();
    let mut pending: Vec<Node> = [src_dir.join("lib.rs"), src_dir.join("main.rs")]
        .into_iter()
        .chain(root.map(Path::to_path_buf))
        .map(|file| Node {
            children_dir: file.parent().map(Path::to_path_buf).unwrap_or_default(),
            file,
        })
        .into_list();
    while let Some(Node { file, children_dir }) = pending.pop() {
        let key = same_spelling_key(&file).unwrap_or_else(|| file.clone());
        if visited.insert(visit_key(&key, &children_dir)) {
            let facts = mod_decls(&file);
            aliases.read(&file, &facts.names);
            let mods = &facts.mod_decls;
            for decl in &mods.decls {
                if let Some(target) = path_target(&file, &children_dir, decl) {
                    decls.push(PathDecl {
                        declarer: file.clone(),
                        target: TreeRoot::File(target),
                        gated: decl.gated,
                    });
                }
            }
            for block in &mods.path_blocks {
                decls.push(PathDecl {
                    declarer: file.clone(),
                    target: TreeRoot::Block {
                        declarer: file.clone(),
                        children_dir: children_dir.clone(),
                        id: block.id,
                    },
                    gated: block.gated,
                });
            }
            pending.extend(children(&file, &children_dir, Reach::Any, None));
        }
    }
    CrateWalk {
        path_decls: decls,
        aliases: std::rc::Rc::new(aliases),
    }
}

#[cfg(test)]
pub(in crate::collector) mod tests;
