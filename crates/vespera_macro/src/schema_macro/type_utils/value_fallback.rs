//! The value-namespace fallback for a bare name a generic argument writes
//! (`Digest<HASH_LEN>`): `syn` parses such an argument as a type, but a
//! crate-internal glob may supply it only as a `const` (R95-SM4-1).

use proc_macro2::TokenStream;
use quote::quote;
use syn::Type;

use super::super::module_scope::{
    Namespace, Resolved, path_tokens, resolve_name, resolve_value_name,
};
use super::std_names::{is_std_root, is_std_type_constructor};
use super::strip_raw;
use super::{TypeResolver, readable_path};

/// Where a path that names a generic type starts, as far as the std
/// type-only constructors (`Option`, `Vec`, ...) are concerned.
#[derive(Clone, Copy)]
pub(super) enum PathOrigin {
    /// One bare name (`Option<Foo>`): a std constructor unless a local item,
    /// import or glob shadows it.
    Bare,
    /// Rooted at `std` / `core` / `alloc`, written directly or through an
    /// import of one (`use std::collections; collections::HashMap<K, V>`):
    /// always the std constructor.
    Std,
    /// Any other path (`crate::models::other::Cell<HASH_LEN>`): a user type,
    /// whatever its last segment is called.
    Other,
}

impl TypeResolver<'_> {
    /// The [`PathOrigin`] of a path of several segments, or with a leading `::`
    /// (R99-SM4-1: the last segment's name alone does not make a qualified path a
    /// std constructor). The first segment decides, by what it resolves to in
    /// this module (R100-SCHEMA-1), not by its spelling: after `use std::io;`,
    /// `io::Result<T>` is the std constructor. A single bare name is
    /// [`PathOrigin::Bare`], given by `single`.
    pub(super) fn path_origin(&self, path: &syn::Path) -> PathOrigin {
        let resolves_to_std = |name: &str| {
            path.leading_colon.is_none()
                && matches!(
                    resolve_name(&[name.to_string()], self.module),
                    Resolved::Path(resolved) if resolved.first().is_some_and(|root| is_std_root(root))
                )
        };
        match path.segments.first().map(|first| strip_raw(&first.ident)) {
            Some(name) if is_std_root(&name) || resolves_to_std(&name) => PathOrigin::Std,
            _ => PathOrigin::Other,
        }
    }

    /// A generic argument. With `const_arg` a bare name is also judged in the
    /// value namespace (`value_name`, from `single`); every other type is
    /// resolved as a field type is.
    pub(super) fn generic_arg(&self, ty: &Type, const_arg: bool) -> TokenStream {
        match ty {
            Type::Path(type_path) if type_path.qself.is_none() => self
                .path_as(&type_path.path, const_arg)
                .unwrap_or_else(|| quote! { #ty }),
            _ => self.ty(ty),
        }
    }

    /// The generic arguments of `segment` of a path with `origin`. The type
    /// argument of a std type-only constructor (`Option<Foo>`, `Vec<Foo>`) is a
    /// type, so a glob's const of that name is no candidate for it
    /// (R98-SM4-L1); a user type of the same name keeps the value fallback.
    pub(super) fn segment_args(
        &self,
        segment: &syn::PathSegment,
        origin: PathOrigin,
    ) -> TokenStream {
        let name = strip_raw(&segment.ident);
        let std_ctor = is_std_type_constructor(&name)
            && match origin {
                PathOrigin::Std => true,
                PathOrigin::Bare => self.is_unshadowed_bare(&name),
                PathOrigin::Other => false,
            };
        self.args(&segment.arguments, !std_ctor)
    }

    /// `name` is not redefined at the call site: no local item, explicit import
    /// or glob item of that name shadows the std one.
    fn is_unshadowed_bare(&self, name: &str) -> bool {
        self.scope.is_none_or(|scope| {
            !scope.defines(name, Namespace::Type)
                && scope.import_in(name, Namespace::Type).is_none()
        }) && matches!(
            resolve_name(&[name.to_string()], self.module),
            Resolved::Unknown
        )
    }

    /// A single name the type namespace leaves unresolved, judged in the value
    /// namespace: a crate-internal glob supplies it there (R95-SM4-1). `None`
    /// when the value namespace does not resolve it either.
    pub(super) fn value_name(
        &self,
        name: &str,
        ident: &syn::Ident,
        args: &TokenStream,
    ) -> Option<TokenStream> {
        let Resolved::Path(path) = resolve_value_name(&[name.to_string()], self.module) else {
            return None;
        };
        let readable = readable_path(ident, path, Namespace::Value, self.call_site);
        Some(readable.map_or_else(
            |refusal| refusal,
            |path| {
                let path = path_tokens(&path);
                quote! { #path #args }
            },
        ))
    }
}
