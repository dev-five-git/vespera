//! OpenAPI Specification Extensions (`x-*` fields).
//!
//! Objects that support them carry an `extensions` map
//! ([`Shape::open`](crate::record::Shape::open)): on deserialize it keeps only
//! the keys starting with `x-` (every other unknown key is ignored); on
//! serialize it writes only those keys, so a hand-inserted non-`x-` key can
//! never shadow a real field. A repeated `x-*` key is refused (`duplicate
//! field`), and so is a repeated key inside an `x-*` value (except a repeated
//! `$ref`, which keeps the last value, see `StrictValue`).
//!
//! The Paths, Responses and Callback objects are plain maps here (path /
//! status code / runtime expression → value), so their `x-*` keys are
//! skipped on deserialize instead ([`Rule::Paths`](crate::record::Rule::Paths)):
//! an extension value is never mistaken for a Path Item / Response, and never
//! comes back as a bogus route or status. The Webhooks Object keeps every key,
//! `x-*` included (OAS 3.1 gives it no extension exemption).
//!
//! **Known limit:** the objects below do not carry the map, so their `x-*`
//! keys are dropped on deserialize (not stored, not re-emitted): `Components`,
//! `Parameter`, `RequestBody`, `Response`, `Header`, `Example`, `Encoding`,
//! `SecurityScheme`, `OAuthFlows`, `OAuthFlow`, `Contact`, `License`,
//! `ServerVariable`, `Server`, `Tag`, `MediaType`, `Schema`, `Discriminator`
//! and `ExternalDocumentation`. Adding the field to them would
//! add a public field to literal-constructible structs (a breaking change for
//! a Patch release), so the limit is kept until the next breaking release.

use std::collections::BTreeMap;

/// Specification extensions of one object: `x-*` key → any JSON value.
pub type Extensions = BTreeMap<String, serde_json::Value>;

pub fn is_extension(key: &str) -> bool {
    key.starts_with("x-")
}
