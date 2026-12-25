//! The `mcp` flag of `#[route]`: the route is a tool of the app's MCP endpoint
//! (`vespera::mcp`) as well.
//!
//! All of it is behind the cargo feature `mcp`; without the feature the flag is
//! a compile error and nothing below adds anything to an expansion.

#[cfg(feature = "mcp")]
mod tools;

#[cfg(feature = "mcp")]
pub use tools::{export, mount, parse_flag, table};

#[cfg(not(feature = "mcp"))]
pub use off::{export, mount, parse_flag, table};

#[cfg(not(feature = "mcp"))]
mod off {
    use proc_macro2::TokenStream;

    use crate::{error::MacroResult, metadata::CollectedMetadata};

    /// Nothing serves the tool: refused instead of ignored.
    pub fn parse_flag(_: syn::parse::ParseStream, flag: &syn::Ident) -> syn::Result<String> {
        Err(syn::Error::new_spanned(
            flag,
            "#[route] `mcp` requires the `mcp` feature: \
             vespera = { features = [\"mcp\"] }.",
        ))
    }

    pub const fn table(
        _: &vespera_core::OpenApi,
        _: &CollectedMetadata,
        _: bool,
    ) -> MacroResult<String> {
        Ok(String::new())
    }

    pub const fn mount(_: &str, _: &[syn::Path]) -> Option<TokenStream> {
        None
    }

    pub fn export(_: &str) -> TokenStream {
        TokenStream::new()
    }
}
