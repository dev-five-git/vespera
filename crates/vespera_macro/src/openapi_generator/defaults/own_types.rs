//! The default a bare `#[serde(default)]` field takes from its type, in the file
//! that declares the struct.

use std::cell::OnceCell;
use std::path::Path;

use proc_macro2::LineColumn;

use crate::{
    metadata::StructMetadata,
    parser::strip_raw_prefix_owned,
    schema_assertions::ItemSite,
    schema_macro::{storage_module_path, type_utils::get_type_default},
};

/// The field types of one documented struct, read where it is declared.
pub(in crate::openapi_generator) struct OwnTypes<'a> {
    meta: &'a StructMetadata,
    site: OnceCell<ItemSite>,
    /// The absolute module (`crate::..`) of the struct; empty when unknown.
    module: OnceCell<Vec<String>>,
}

impl<'a> OwnTypes<'a> {
    pub(in crate::openapi_generator) const fn of(meta: &'a StructMetadata) -> Self {
        Self {
            meta,
            site: OnceCell::new(),
            module: OnceCell::new(),
        }
    }

    /// The default of the field type `ty` (see `get_type_default`).
    ///
    /// The scope of the struct's module is made from a parse of its whole file
    /// (40 ms for 100 KB of models), which a derive of `Vec` and `bool` defaults
    /// does without, so such a type does not ask for it here either.
    pub(in crate::openapi_generator) fn default_of(
        &self,
        ty: &syn::Type,
    ) -> Option<serde_json::Value> {
        let module = || storage_module_path(self.meta).unwrap_or_default();
        let module = if self.reads_the_same_anywhere(ty) {
            &[]
        } else {
            self.module.get_or_init(module).as_slice()
        };
        get_type_default(ty, module)
    }

    /// Whether every module gives `ty` the default its spelling has: a prelude
    /// name, or a path from a crate's root, that nothing around the struct is
    /// called. (`Date` is not one: `schema_type!(Date from ..)` is no item the
    /// file shows.)
    fn reads_the_same_anywhere(&self, ty: &syn::Type) -> bool {
        // No other type has a default at all.
        let syn::Type::Path(ty) = ty else {
            return true;
        };
        let segments = &ty.path.segments;
        let root = strip_raw_prefix_owned(segments[0].ident.to_string());
        let prelude = || {
            matches!(
                root.as_str(),
                "Vec"
                    | "Option"
                    | "String"
                    | "bool"
                    | "f32"
                    | "f64"
                    | "i8"
                    | "i16"
                    | "i32"
                    | "i64"
                    | "i128"
                    | "isize"
                    | "u8"
                    | "u16"
                    | "u32"
                    | "u64"
                    | "u128"
                    | "usize"
            )
        };
        !matches!(root.as_str(), "crate" | "self" | "super")
            && (segments.len() > 1 || prelude())
            && self
                .site
                .get_or_init(|| site_of(self.meta))
                .leaves_unbound(&root)
    }
}

/// Where the source identity (`file::Ident@line:column`) of `meta` says it is
/// declared: nowhere known without one.
fn site_of(meta: &StructMetadata) -> ItemSite {
    let parts = || {
        let (located, position) = meta.source_identity.as_deref()?.rsplit_once('@')?;
        let (file, ident) = located.rsplit_once("::")?;
        let (line, column) = position.split_once(':')?;
        let (line, column) = line.parse().ok().zip(column.parse().ok())?;
        Some(ItemSite::of(
            ident,
            Some(LineColumn { line, column }),
            Path::new(file),
        ))
    };
    parts().unwrap_or_default()
}
