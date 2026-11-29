//! The type forms [`TypeResolver`] re-roots beyond paths and containers: fn
//! pointers, raw pointers, trait objects and the associated-type / constraint
//! generic arguments (R57-SM4-L3). Each recurses into the types it holds, so a
//! module-local item they name is written by its absolute path, as a plain
//! field type is (`PhantomData<fn() -> Status>` was copied verbatim).

use proc_macro2::TokenStream;
use quote::quote;
use syn::punctuated::Punctuated;
use syn::{ReturnType, Token, TypeParamBound};

use super::TypeResolver;

impl TypeResolver<'_> {
    /// `unsafe extern "C" fn(name: A, ...) -> B` (a `for<'a>` binder kept as written).
    pub(super) fn fn_pointer(&self, fn_type: &syn::TypeFnPtr) -> TokenStream {
        let lifetimes = &fn_type.lifetimes;
        let unsafety = &fn_type.unsafety;
        let abi = &fn_type.abi;
        let inputs = fn_type.inputs.iter().map(|arg| {
            let name = arg
                .name
                .as_ref()
                .map(|(ident, colon)| quote! { #ident #colon });
            let ty = self.ty(&arg.ty);
            quote! { #name #ty , }
        });
        let variadic = &fn_type.variadic;
        let output = match &fn_type.output {
            ReturnType::Default => TokenStream::new(),
            ReturnType::Type(arrow, ty) => {
                let ty = self.ty(ty);
                quote! { #arrow #ty }
            }
        };
        quote! { #lifetimes #unsafety #abi fn ( #(#inputs)* #variadic ) #output }
    }

    /// `*const T` / `*mut T`.
    pub(super) fn pointer(&self, ptr: &syn::TypePtr) -> TokenStream {
        let star = &ptr.star_token;
        let mutability = &ptr.mutability;
        let elem = self.ty(&ptr.elem);
        quote! { #star #mutability #elem }
    }

    /// `dyn A + B + 'a`: every trait bound's path is re-rooted.
    pub(super) fn trait_object(&self, object: &syn::TypeTraitObject) -> TokenStream {
        let dyn_token = &object.dyn_token;
        let bounds = self.bounds(&object.bounds);
        quote! { #dyn_token #bounds }
    }

    /// `Item = T` in a generic argument list.
    pub(super) fn assoc_type(&self, assoc: &syn::AssocType) -> TokenStream {
        let ident = &assoc.ident;
        let generics = &assoc.generics;
        let ty = self.ty(&assoc.ty);
        quote! { #ident #generics = #ty }
    }

    /// `Item: Bound` in a generic argument list.
    pub(super) fn constraint(&self, constraint: &syn::Constraint) -> TokenStream {
        let ident = &constraint.ident;
        let generics = &constraint.generics;
        let bounds = self.bounds(&constraint.bounds);
        quote! { #ident #generics : #bounds }
    }

    fn bounds(&self, bounds: &Punctuated<TypeParamBound, Token![+]>) -> TokenStream {
        let bounds = bounds.iter().map(|bound| match bound {
            TypeParamBound::Trait(bound) => {
                let lifetimes = &bound.lifetimes;
                let maybe = &bound.maybe;
                let raw = &bound.path;
                let path = self.path(raw).unwrap_or_else(|| quote! { #raw });
                let trait_bound = quote! { #lifetimes #maybe #path };
                if bound.paren_token.is_some() {
                    quote! { ( #trait_bound ) }
                } else {
                    trait_bound
                }
            }
            other => quote! { #other },
        });
        quote! { #(#bounds)+* }
    }
}
