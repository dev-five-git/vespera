//! The value-namespace fallback for a bare name a generic argument writes
//! (`Digest<HASH_LEN>`): `syn` parses such an argument as a type, but a
//! crate-internal glob may supply it only as a `const` (R95-SM4-1).

use proc_macro2::TokenStream;
use quote::quote;
use syn::Type;

use super::super::module_scope::{
    Namespace, Resolved, path_tokens, resolve_name, resolve_value_name,
};
use super::std_names::is_std_type_constructor;
use super::strip_raw;
use super::{TypeResolver, refuse_unreadable};

impl TypeResolver<'_> {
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

    /// The generic arguments of `segment`. The type argument of a std
    /// type-only constructor (`Option<Foo>`, `Vec<Foo>`) is a type, so a
    /// glob's const of that name is no candidate for it (R98-SM4-L1).
    pub(super) fn segment_args(&self, segment: &syn::PathSegment) -> TokenStream {
        let name = strip_raw(&segment.ident);
        self.args(&segment.arguments, !self.is_std_type_constructor(&name))
    }

    /// `name` is a std type-only constructor the call site has not redefined: no
    /// local item, explicit import or glob item of that name shadows the std one.
    fn is_std_type_constructor(&self, name: &str) -> bool {
        is_std_type_constructor(name)
            && self.scope.is_none_or(|scope| {
                !scope.defines(name, Namespace::Type)
                    && scope.import_in(name, Namespace::Type).is_none()
            })
            && matches!(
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
        let refusal = refuse_unreadable(ident, &path, Namespace::Value, self.call_site.as_deref());
        Some(refusal.unwrap_or_else(|| {
            let path = path_tokens(&path);
            quote! { #path #args }
        }))
    }
}
