//! The file a `mod` declaration loads, as its `#[path]` variants (R71-MR1-L1).
//!
//! A direct `#[path = ".."]` and a `cfg_attr(p, path = "..")` whose `p` is
//! statically true name the file (the first such one is the only path). A
//! `cfg_attr` whose `p` is statically false contributes nothing. Each
//! undecided `p` makes a declaration, as the cfg-disjoint twins
//! `#[cfg(p)] #[path]` and `#[cfg(not(p))]` would: the file under its path
//! while `p` holds (test-only when `p` is). The file under the module's own
//! name is the one left over, while no undecided `p` holds (R72-MR1-L1: every
//! `cfg_attr` of the `mod` counts, not only the first). R73-MR1-L1: an arm
//! after an undecided one only loads while that one does not hold, so it is
//! never definite; the arms come from [`path_arms`], shared with the
//! declaration walk.

use crate::collector::module_scope::path_arms;
use crate::gather::Gather as _;

/// One way a `mod` loads its file: `path` names the file (`None` = the
/// module's own name, or a non-literal `#[path]` that names nothing), and
/// `test_only` says a test-only predicate gates that variant.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct PathVariant {
    pub(super) path: Option<String>,
    pub(super) test_only: bool,
}

/// The variants of a `mod` carrying `attrs` (see the module docs).
pub(super) fn path_variants(attrs: &[syn::Attribute]) -> Vec<PathVariant> {
    if let Some(attr) = attrs.iter().find(|attr| attr.path().is_ident("path")) {
        return vec![plain(attr.meta.require_name_value().ok().and_then(
            |named| match &named.value {
                syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(text),
                    ..
                }) => Some(text.value()),
                _ => None,
            },
        ))];
    }
    let arms = path_arms(attrs);
    let mut variants: Vec<PathVariant> = arms
        .arms
        .into_iter()
        .map(|arm| PathVariant {
            path: Some(arm.path),
            test_only: arm.test_only,
        })
        .into_list();
    if arms.own_name.is_some() {
        variants.push(plain(None));
    }
    variants
}

/// The file a `mod` definitely names: its only variant's path. `None` when
/// the module loads its own name or its path depends on an undecided `cfg`
/// (an undecided arm followed by a true one has two variants).
pub(super) fn definite_path(attrs: &[syn::Attribute]) -> Option<String> {
    let mut variants = path_variants(attrs);
    match variants.len() {
        1 => variants.swap_remove(0).path,
        _ => None,
    }
}

fn plain(path: Option<String>) -> PathVariant {
    PathVariant {
        path,
        test_only: false,
    }
}
