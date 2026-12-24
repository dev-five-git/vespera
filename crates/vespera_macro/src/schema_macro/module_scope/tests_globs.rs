//! Modules that glob-import each other: a name is looked for in each module
//! once, and the answer is the one a search of every path through the globs
//! gives.

use super::tests_round92::{segs, temp_crate};
use super::*;

/// The search [`glob_lookup_through`] replaced: only the modules on the way
/// to the current one are skipped, so a module is searched again on every
/// other way to it.
fn every_path(
    scope: &ModuleScope,
    name: &str,
    importer: &[String],
    chain: &mut Vec<Vec<String>>,
) -> Option<Vec<String>> {
    let ns = Namespace::Type;
    for (index, glob) in scope.globs.iter().enumerate() {
        let unreadable = !chain.is_empty() && !scope.glob_admits(index, importer);
        if chain.contains(glob) || unreadable {
            continue;
        }
        let target = module_scope(glob).unwrap();
        if !target.item_readable_in(name, ns, Some(importer)) {
            continue;
        }
        let found = target.lookup(name, glob, ns).or_else(|| {
            chain.push(glob.clone());
            let nested = every_path(&target, name, importer, chain);
            chain.pop();
            nested
        });
        if found.is_some() {
            return found;
        }
    }
    None
}

/// Module `m<index>` of a crate of `count` modules: its globs and structs.
fn module(globs: impl IntoIterator<Item = String>, structs: &str) -> String {
    let globs: Vec<String> = globs.into_iter().collect();
    format!("{}\n{structs}", globs.join("\n"))
}

fn crate_of(modules: &[String]) -> (tempfile::TempDir, impl Drop + use<>) {
    let names: Vec<String> = (0..modules.len()).map(|at| format!("m{at}.rs")).collect();
    let lib: Vec<String> = (0..modules.len())
        .map(|at| format!("pub mod m{at};"))
        .collect();
    let lib = lib.join("\n");
    let mut files = vec![("lib.rs", lib.as_str())];
    files.extend(
        names
            .iter()
            .map(String::as_str)
            .zip(modules.iter().map(String::as_str)),
    );
    temp_crate(&files)
}

/// Twelve modules that each glob-import all the others, and a name none of
/// them defines: twelve searches. A search of every path visits about a
/// billion modules (8.9 million for ten), one build that never ends.
#[test]
fn a_dense_glob_graph_is_searched_once_per_module() {
    const COUNT: usize = 12;
    let modules: Vec<String> = (0..COUNT)
        .map(|at| {
            let others = (0..COUNT).filter(|other| *other != at);
            module(
                others.map(|other| format!("pub use super::m{other}::*;")),
                "",
            )
        })
        .collect();
    let (_dir, _guard) = crate_of(&modules);
    let start = segs("crate::m0");
    let scope = module_scope(&start).unwrap();
    let mut searched = Vec::new();
    let found = glob_lookup_through(&scope, "Missing", &start, Namespace::Type, &mut searched);
    assert_eq!(found, None);
    // Every module but the first is entered once, and the first once as a
    // glob target of the others.
    assert_eq!(searched.len(), COUNT);
    let distinct: std::collections::HashSet<_> = searched.iter().collect();
    assert_eq!(distinct.len(), COUNT);
    assert_eq!(resolve_name(&segs("Missing"), &start), Resolved::Unknown);
}

/// On 200 pseudo-random crates of five modules (public, private and
/// `pub(super)` globs, some modules defining the name, some defining it
/// privately) both searches find the same module.
#[test]
fn a_search_once_per_module_finds_what_every_path_finds() {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = |below: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        usize::try_from(state % below).unwrap()
    };
    let (mut found_some, mut found_none) = (0, 0);
    for _ in 0..200 {
        let modules: Vec<String> = (0..5)
            .map(|at| {
                let mut globs = Vec::new();
                for _ in 0..random(4) {
                    let vis = ["pub ", "", "pub(super) ", "pub(crate) "][random(4)];
                    let target = random(5);
                    if target != at {
                        globs.push(format!("{vis}use crate::m{target}::*;"));
                    }
                }
                let structs = ["", "", "", "pub struct X;", "struct X;"][random(5)];
                module(globs, structs)
            })
            .collect();
        let (_dir, _guard) = crate_of(&modules);
        for at in 0..5 {
            let start = segs(&format!("crate::m{at}"));
            let scope = module_scope(&start).unwrap();
            let expected = every_path(&scope, "X", &start, &mut Vec::new());
            let found = glob_lookup(&scope, "X", &start, Namespace::Type);
            assert_eq!(found, expected, "from m{at} of {modules:#?}");
            *(if found.is_some() {
                &mut found_some
            } else {
                &mut found_none
            }) += 1;
        }
    }
    assert!(
        found_some > 100 && found_none > 100,
        "{found_some} {found_none}"
    );
}
