//! The file a `mod` declaration loads, as its `#[path]` variants (R71-MR1-L1).
//!
//! A direct `#[path = ".."]` and a `cfg_attr(p, path = "..")` whose `p` is
//! statically true name the file. A `cfg_attr` whose `p` is statically false
//! contributes nothing. An undecided `p` makes two declarations, as the
//! cfg-disjoint twins `#[cfg(p)] #[path]` and `#[cfg(not(p))]` would: the file
//! under the path while `p` holds (test-only when `p` is), the file under the
//! module's own name otherwise.

use quote::ToTokens;

use super::is_test_only_predicate;
use crate::{
    collector::module_scope::parse_cfg_attr_args,
    schema_macro::cfg_eval::{Predicate, statically_active, statically_false},
};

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
        return vec![plain(
            attr.meta
                .require_name_value()
                .ok()
                .and_then(|named| literal(&named.value)),
        )];
    }
    match conditional_path(attrs) {
        Some((predicate, path)) if statically_active(&predicate) => vec![plain(Some(path))],
        Some((predicate, path)) if !statically_false(&predicate) => {
            let test_only = is_test_only_predicate(&predicate.to_token_stream().to_string());
            vec![
                PathVariant {
                    path: Some(path),
                    test_only,
                },
                plain(None),
            ]
        }
        _ => vec![plain(None)],
    }
}

/// The file a `mod` definitely names: its only variant's path. `None` when
/// the module loads its own name or its path depends on an undecided `cfg`.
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

/// The `(predicate, path)` of the first `cfg_attr(predicate, path = "..")`.
fn conditional_path(attrs: &[syn::Attribute]) -> Option<(Predicate, String)> {
    attrs.iter().find_map(|attr| {
        if !attr.path().is_ident("cfg_attr") {
            return None;
        }
        let (predicate, metas) = attr
            .meta
            .require_list()
            .ok()?
            .parse_args_with(parse_cfg_attr_args)
            .ok()?;
        let path = metas.iter().find_map(|meta| match meta {
            syn::Meta::NameValue(named) if named.path.is_ident("path") => literal(&named.value),
            _ => None,
        })?;
        Some((predicate, path))
    })
}

/// The string value of a `path = ".."` expression.
fn literal(value: &syn::Expr) -> Option<String> {
    match value {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(text),
            ..
        }) => Some(text.value()),
        _ => None,
    }
}
