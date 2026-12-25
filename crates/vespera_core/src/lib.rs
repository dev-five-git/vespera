//! Vespera Core - `OpenAPI` structure definitions
//!
//! Provides structures conforming to the `OpenAPI` 3.1 specification.
//!
//! This is an internal building block of [`vespera`](https://docs.rs/vespera);
//! applications should depend on `vespera`, which re-exports these types.

#![cfg_attr(docsrs, feature(doc_cfg))]

#[cfg(feature = "cron")]
#[cfg_attr(docsrs, doc(cfg(feature = "cron")))]
pub mod cron;
pub mod docs;
mod extensions;
pub mod gzip;
pub mod openapi;
pub mod pattern;
#[doc(hidden)]
pub mod record;
pub mod route;
pub mod schema;

pub use extensions::Extensions;
pub use openapi::*;
pub use route::*;
pub use schema::*;
