//! The `mcp` flag of `#[route]`: the route is a tool of the app's MCP endpoint
//! (`vespera::mcp`) as well.
//!
//! Only with the cargo feature `mcp`: without it the flag is a compile error, and no
//! expansion has anything of what is below.

use proc_macro2::TokenStream;
use quote::quote;

#[cfg(feature = "mcp-events")]
mod events;
#[cfg(feature = "mcp")]
mod tools;

#[cfg(feature = "mcp-events")]
pub use events::{EventList, event_types};

#[cfg(feature = "mcp")]
pub use tools::{parse_flag, table};

#[cfg(not(feature = "mcp"))]
pub use off::{parse_flag, table};

/// `.mcp(&[..])`: the generated router has the tools of its own routes, `tools` (the
/// text of a [`table`]), and those of the apps merged into it at hand for
/// `vespera::mcp`. `None` when `tools` is empty: then no app has any.
pub fn mount(tools: &str, merge_apps: &[syn::Path]) -> Option<TokenStream> {
    let tables = || quote!(.mcp(&[#tools #(, #merge_apps::__VESPERA_MCP)*]));
    (!tools.is_empty()).then(tables)
}

/// The constant of an exported app that the [`mount`] of its parent names.
pub fn export(tools: &str) -> Option<TokenStream> {
    let constant = || {
        quote! {
            /// The MCP tools of this app, served by the app that merges it.
            #[doc(hidden)]
            pub const __VESPERA_MCP: &'static str = #tools;
        }
    };
    cfg!(feature = "mcp").then(constant)
}

#[cfg(not(feature = "mcp"))]
mod off {
    use crate::{error::MacroResult, metadata::CollectedMetadata};

    /// Nothing serves the tool: refused instead of ignored.
    pub fn parse_flag(_: syn::parse::ParseStream, flag: &syn::Ident) -> syn::Result<String> {
        Err(syn::Error::new_spanned(
            flag,
            "#[route] `mcp` requires the `mcp` feature: \
             vespera = { features = [\"mcp\"] }.",
        ))
    }

    #[allow(clippy::unnecessary_wraps)] // the signature of the one it stands in for
    pub const fn table(
        _: &vespera_core::OpenApi,
        _: &CollectedMetadata,
        _: bool,
    ) -> MacroResult<String> {
        Ok(String::new())
    }
}
