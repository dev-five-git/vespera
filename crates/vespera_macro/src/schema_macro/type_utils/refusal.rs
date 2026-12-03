//! The spanned refusals for a type or length path the call site cannot read
//! (`E0603` would otherwise surface in the emitted DTO).

use proc_macro2::TokenStream;

use super::super::module_scope::{Namespace, first_unreadable_segment};

/// The spanned refusal for a one-name type that resolved to the crate path
/// `path` (through an import, a glob or the module's own items) when the call
/// site cannot read every item along it (R41-SM3-02, R41-SM4-01): the
/// `path()` rule, which checks each module the path crosses.
pub(super) fn refuse_unreadable(
    ident: &syn::Ident,
    path: &[String],
    ns: Namespace,
    call_site: Option<&[String]>,
) -> Option<TokenStream> {
    let end = first_unreadable_segment(path, ns, call_site)?;
    // The item to make readable is the resolved item `path[end]` or, when a
    // private module on the way holds it (`mod user;` above a `pub enum`), that
    // module (R63-SM3-L1). The written name is not named: under an alias
    // (`use ...::Status as S;`) no item `S` exists (R64-TU-1).
    Some(unreadable_named(ident.span(), &path[end], &path[..end]))
}

/// The error for a name the emitted type cannot read: an item of `owner` that
/// is private there, named from the call site (`E0603`).
pub(super) fn unreadable(ident: &syn::Ident, owner: &[String]) -> TokenStream {
    unreadable_named(ident.span(), &super::strip_raw(ident), owner)
}

/// [`unreadable`] for the item `name` of `owner`, reported at `span`.
fn unreadable_named(span: proc_macro2::Span, name: &str, owner: &[String]) -> TokenStream {
    syn::Error::new(
        span,
        format!(
            "schema_type!: `{name}` is private to `{}`, so the DTO emitted elsewhere cannot name it: make it `pub(crate)` or declare the DTO in that module",
            owner.join("::"),
        ),
    )
    .to_compile_error()
}
