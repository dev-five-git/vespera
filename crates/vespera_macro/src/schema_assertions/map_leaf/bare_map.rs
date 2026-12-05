//! The bare `Map` of a derive whose own module imports serde_json's `Map`, stored
//! as the full `vespera::serde_json::Map` path (sidecar of `map_leaf`, R100-SCOPE-1).

use syn::Type;
use syn::visit_mut::{self, VisitMut};

use crate::parser::schema::rewrite_attribute_types;

/// Rewrites every bare `Map` type path (not a type parameter named `Map` of the
/// derived item) to `vespera::serde_json::Map`, keeping its generic arguments.
pub(super) struct BareMapRewriter<'a>(pub(super) &'a [String]);

impl VisitMut for BareMapRewriter<'_> {
    fn visit_type_path_mut(&mut self, type_path: &mut syn::TypePath) {
        let bare = type_path.qself.is_none()
            && type_path.path.leading_colon.is_none()
            && type_path.path.segments.len() == 1
            && type_path.path.segments[0].ident == "Map"
            && !self.0.iter().any(|param| param == "Map");
        if bare {
            let arguments = type_path.path.segments[0].arguments.clone();
            let mut path: syn::Path = syn::parse_quote!(vespera::serde_json::Map);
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
        let params = self.0;
        rewrite_attribute_types(std::slice::from_mut(attr), &|ty: &Type| {
            let mut ty = ty.clone();
            BareMapRewriter(params).visit_type_mut(&mut ty);
            ty
        });
    }
}
