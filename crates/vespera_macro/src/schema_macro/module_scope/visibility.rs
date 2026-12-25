//! Whether the items a module defines can be named from the call-site module
//! (the module a `schema_type!` DTO is emitted in). A private item is readable
//! from its module and that module's descendants, `pub(super)` / `pub(in path)`
//! from the module they name.

use super::{ModuleScope, module_scope};
use crate::gather::Gather as _;

/// The namespace a path segment is named in. A type path's last segment is a
/// type or module; a serde `default` / `with` path's last segment is a value
/// (`fn` / `const` / `static`). Two items of one name in different namespaces
/// do not decide each other's visibility (R69-SM3-L1, R70-SM3-L1).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::schema_macro) enum Namespace {
    Type,
    Value,
}

/// A visibility as written: which modules can name an item depends on the one
/// that declares it ([`Self::admits`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Vis {
    Public,
    /// No visibility: the module and its descendants.
    Private,
    /// `pub(in path)` and its short forms, as the path's segments.
    In(Vec<String>),
}

impl Vis {
    pub(super) fn of(vis: &syn::Visibility) -> Self {
        match vis {
            syn::Visibility::Public(_) => Self::Public,
            syn::Visibility::Inherited => Self::Private,
            syn::Visibility::Restricted(restricted) => {
                let segments = restricted.path.segments.iter();
                let names = segments.map(|segment| super::ident_name(&segment.ident));
                Self::In(names.into_list())
            }
        }
    }

    /// Whether an item of this visibility, declared in the module at `module`,
    /// can be named from `call_site` (`None`: unknown, as in unit tests — taken
    /// as readable).
    pub(super) fn admits(&self, module: &[String], call_site: Option<&[String]>) -> bool {
        let Some(call_site) = call_site else {
            return true;
        };
        let path = match self {
            Self::Public => return true,
            Self::Private => return call_site.starts_with(module),
            Self::In(path) => path,
        };
        let mut scope = module.to_vec();
        for segment in path {
            match segment.as_str() {
                "crate" => scope = vec!["crate".to_string()],
                "self" => {}
                "super" => {
                    scope.pop();
                }
                name => scope.push(name.to_string()),
            }
        }
        call_site.starts_with(&scope)
    }
}

/// Whether an item of visibility `vis` declared in `source_module` can be
/// named from `call_site` (`None`: unknown, as in unit tests — taken as
/// readable).
pub(in crate::schema_macro) fn readable_from(
    vis: &syn::Visibility,
    source_module: &[String],
    call_site: Option<&[String]>,
) -> bool {
    Vis::of(vis).admits(source_module, call_site)
}

impl ModuleScope {
    /// Whether the glob import `globs[index]` of this module is readable from
    /// `call_site`: a private `use base::*;` re-exports nothing to a module
    /// outside its scope (R87-SM3-B3-L1).
    pub(super) fn glob_admits(&self, index: usize, call_site: &[String]) -> bool {
        let glob = self.names().globs.get(index);
        glob.is_none_or(|glob| glob.vis.admits(&self.path, Some(call_site)))
    }

    /// Whether the type, module or import `name` this module defines is readable
    /// from `call_site` (the type namespace). Names it does not define (prelude)
    /// are taken as readable: their own module decides.
    pub fn item_readable_from(&self, name: &str, call_site: Option<&[String]>) -> bool {
        self.item_readable_in(name, Namespace::Type, call_site)
    }

    /// Whether `name`, named in `ns`, is readable from `call_site`. The value
    /// namespace uses the value entry of that name (a fn, a const, a static),
    /// or its type entry when it defines no value of that name (a tuple struct,
    /// a `use` import). A same-named item of the other namespace never counts
    /// (R70-SM3-L1). Undefined names are readable, as in
    /// [`Self::item_readable_from`].
    pub(in crate::schema_macro) fn item_readable_in(
        &self,
        name: &str,
        ns: Namespace,
        call_site: Option<&[String]>,
    ) -> bool {
        self.vis_in(name, ns)
            .is_none_or(|vis| vis.admits(&self.path, call_site))
    }

    /// The visibility `name` has in `ns`, or `None` when the module does not
    /// define or import it there. A local item of the namespace wins; otherwise
    /// the import `ns` selects (`import_namespace.rs`) decides, read at its own
    /// visibility (R98-SM3-L1). A value name that is only a type here (a tuple
    /// struct's constructor) takes that type's.
    fn vis_in(&self, name: &str, ns: Namespace) -> Option<&Vis> {
        let own = |ns| self.names().items(ns).get(name);
        own(ns)
            .or_else(|| self.import_vis_in(name, ns))
            .or_else(|| own(Namespace::Type))
    }

    /// The visibility of the import `ns` selects for `name`.
    fn import_vis_in(&self, name: &str, ns: Namespace) -> Option<&Vis> {
        let index = self.import_index_in(name, ns)?;
        let imports = self.names().imports.iter();
        let mut named = imports.filter(|import| import.name == name);
        named.nth(index).map(|import| &import.vis)
    }
}

/// The first item along the crate-absolute `path` (`crate::models::memo::
/// Status`: each segment after the first, in the module before it) that is not
/// readable from `call_site`, as its index `end`: the item is `path[end]` and
/// its module `path[..end]`. A module that cannot be found is readable: the
/// compiler reports it. An intermediate segment is always a module or a type
/// (the type namespace); the last one is named in `ns`, so a value of that name
/// (a fn, a const) never stands in for a private type, or the reverse.
pub fn first_unreadable_segment(
    path: &[String],
    ns: Namespace,
    call_site: Option<&[String]>,
) -> Option<usize> {
    first_unreadable_from(1, path, ns, call_site)
}

/// [`first_unreadable_segment`] of the segments from `start` (at least 1) on.
pub(super) fn first_unreadable_from(
    start: usize,
    path: &[String],
    ns: Namespace,
    call_site: Option<&[String]>,
) -> Option<usize> {
    (start..path.len()).find(|&end| {
        module_scope(&path[..end]).is_some_and(|scope| {
            if end + 1 == path.len() {
                !scope.item_readable_in(&path[end], ns, call_site)
            } else {
                !scope.item_readable_from(&path[end], call_site)
            }
        })
    })
}

/// Whether every item along `path` is readable from `call_site` in `ns`
/// ([`first_unreadable_segment`]).
pub fn path_readable_from(path: &[String], ns: Namespace, call_site: Option<&[String]>) -> bool {
    first_unreadable_segment(path, ns, call_site).is_none()
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::public("pub", "crate::routes", true)]
    #[case::crate_visible("pub(crate)", "crate::routes", true)]
    #[case::private_elsewhere("", "crate::routes", false)]
    #[case::private_same_module("", "crate::models::user", true)]
    #[case::private_child_module("", "crate::models::user::dto", true)]
    #[case::super_sibling("pub(super)", "crate::models::post", true)]
    #[case::super_outside("pub(super)", "crate::routes", false)]
    #[case::in_path("pub(in crate::models)", "crate::models::post", true)]
    #[case::in_path_outside("pub(in crate::models)", "crate::routes", false)]
    #[case::self_restricted("pub(self)", "crate::routes", false)]
    #[case::raw_segment("pub(in crate::r#models)", "crate::models", true)]
    fn readable_from_follows_visibility(
        #[case] vis: &str,
        #[case] call_site: &str,
        #[case] expected: bool,
    ) {
        let vis: syn::Visibility = syn::parse_str(vis).unwrap();
        let source = ["crate", "models", "user"].map(String::from);
        let call_site: Vec<String> = call_site.split("::").map(String::from).collect();
        assert_eq!(readable_from(&vis, &source, Some(&call_site)), expected);
        assert!(readable_from(&vis, &source, None), "unknown call site");
    }
}
