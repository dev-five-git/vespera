//! The value-namespace fallback for a bare name a generic argument writes
//! (`Digest<HASH_LEN>`): `syn` parses such an argument as a type, but a
//! crate-internal glob may supply it only as a `const` (R95-SM4-1).

use proc_macro2::TokenStream;
use quote::quote;
use syn::Type;

use super::super::module_scope::{Namespace, Resolved, path_tokens, resolve_value_name};
use super::{TypeResolver, refuse_unreadable};

impl TypeResolver<'_> {
    /// A generic argument. A bare name is also judged in the value namespace
    /// (`value_name`, from `single`); every other type is resolved as a field
    /// type is.
    pub(super) fn generic_arg(&self, ty: &Type) -> TokenStream {
        match ty {
            Type::Path(type_path) if type_path.qself.is_none() => self
                .path_as(&type_path.path, true)
                .unwrap_or_else(|| quote! { #ty }),
            _ => self.ty(ty),
        }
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
