//! The bare `Map` / `JsonValue` of a derive whose own module binds serde_json's or
//! SeaORM's item of that name, stored as the full path (sidecar of `map_leaf`,
//! R100-SCOPE-1, R101-SCOPE-3).

use syn::Type;
use syn::visit_mut::{self, VisitMut};

use crate::parser::schema::rewrite_attribute_types;

/// Rewrites every bare type path `bare` (a single segment, not a type parameter
/// of the derived item of the same name) to `target`, keeping its generic arguments.
#[derive(Clone, Copy)]
pub(super) struct BareRewriter<'a> {
    /// The type parameters of the derived item.
    pub(super) params: &'a [String],
    /// The bare name rewritten (`Map`, `JsonValue`).
    pub(super) bare: &'a str,
    /// The full path it becomes.
    pub(super) target: &'a syn::Path,
}

impl VisitMut for BareRewriter<'_> {
    fn visit_type_path_mut(&mut self, type_path: &mut syn::TypePath) {
        let bare = type_path.qself.is_none()
            && type_path.path.leading_colon.is_none()
            && type_path.path.segments.len() == 1
            && type_path.path.segments[0].ident == self.bare
            && !self.params.iter().any(|param| param == self.bare);
        if bare {
            let arguments = type_path.path.segments[0].arguments.clone();
            let mut path = self.target.clone();
            if let Some(last) = path.segments.last_mut() {
                last.arguments = arguments;
            }
            type_path.path = path;
        }
        visit_mut::visit_type_path_mut(self, type_path);
    }

    /// The types a `#[schema(..)]` / `#[serde(..)]` list carries are stored as
    /// tokens, so they are rewritten like the type tree (see `AliasRewriter`).
    fn visit_attribute_mut(&mut self, attr: &mut syn::Attribute) {
        let rewriter = *self;
        rewrite_attribute_types(std::slice::from_mut(attr), &|ty: &Type| {
            let mut ty = ty.clone();
            let mut rewriter = rewriter;
            rewriter.visit_type_mut(&mut ty);
            ty
        });
    }
}
