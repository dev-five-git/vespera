//! Hand-rolled parse of the request wire header's optional `principal`
//! field — the authenticated caller set by the trusted host (see
//! [`crate::Principal`]):
//!
//! ```text
//! "principal": null
//!            | { "name": string,                       (required)
//!                "authorities"?: [string, ...],        (default [])
//!                "attributes"?:  {string: string} }    (default {})
//! ```
//!
//! Same contract as the rest of [`super`]: accept/reject- and
//! value-identical to the serde twin (`bench_serde::de_opt_principal`) —
//! any key order, unknown keys validated then skipped, duplicate known keys
//! rejected, parsed straight into the shared [`crate::Principal`].  One exception, as in [`super`]: inside
//! an **unknown** key's value this parser validates `\u` surrogate pairing
//! and the serde twin's `IgnoredAny` skip does not, so
//! `"principal":{"name":"a","x":"\udc00"}` is rejected here and accepted by
//! the twin (production uses only this parser).  Additionally caps
//! `authorities` and `attributes` at [`MAX_PRINCIPAL_ENTRIES`] each (the serde twin enforces
//! the same cap, `bench_serde`; the property tests stay below it), so a
//! hostile host frame cannot grow them without bound.

use std::collections::BTreeMap;

use super::{Key, Parser, Rejected, keys};
use crate::{Principal, PrincipalData};

/// Maximum number of `authorities` and of `attributes` entries accepted in
/// one `principal` (each).  Exceeding it is a `400` wire parse error.
pub const MAX_PRINCIPAL_ENTRIES: usize = 1024;
const _: () = assert!(
    MAX_PRINCIPAL_ENTRIES == 1024,
    "keep the `too many principal ...` reasons in sync"
);

/// Record the only value of a known field, or reject its second occurrence
/// (serde's derive rejects a repeated known field).
fn reject_duplicate<T>(slot: Option<&T>, duplicate: Rejected) -> Result<(), Rejected> {
    slot.map_or(Ok(()), |_| Err(duplicate))
}

/// A known field of the principal object.
#[derive(Clone, Copy)]
enum Field {
    Name,
    Authorities,
    Attributes,
}

const FIELDS: [(Key, Field); 3] = keys! {
    "name" => Field::Name,
    "authorities" => Field::Authorities,
    "attributes" => Field::Attributes,
};

/// The brackets and reasons of one bounded `principal` container.
struct Bounded {
    open: u8,
    close: u8,
    not_open: Rejected,
    neither: Rejected,
    too_many: Rejected,
}

const AUTHORITIES: Bounded = Bounded {
    open: b'[',
    close: b']',
    not_open: "expected '['",
    neither: "expected ',' or ']' in principal authorities",
    too_many: "too many principal authorities (more than 1024)",
};

const ATTRIBUTES: Bounded = Bounded {
    open: b'{',
    close: b'}',
    not_open: "expected '{'",
    neither: "expected ',' or '}' in principal attributes",
    too_many: "too many principal attributes (more than 1024)",
};

impl Parser<'_> {
    /// Parse the `principal` value: `null` (`None`) or the object above,
    /// straight into the shared [`Principal`] the request extension carries
    /// (a plain string is copied once, an escaped one moved; a repeated
    /// attribute key keeps its last value) — the one `Arc` allocated here is
    /// what every later extraction clones instead of the fields.  Returned with
    /// the position behind the value (see `Parser::parse_header`).
    pub(super) fn read_principal(mut self) -> Result<(Option<Principal>, usize), Rejected> {
        if self.peek() == Some(b'n') {
            self.apart(|parser| parser.expect_literal("null"))?;
            return Ok((None, self.pos));
        }
        self.expect(b'{', "expected '{'")?;
        let mut name: Option<String> = None;
        let mut authorities: Option<Vec<String>> = None;
        let mut attributes: Option<BTreeMap<String, String>> = None;
        if !self.eat(b'}') {
            loop {
                match self.read_key(&FIELDS)? {
                    Some(Field::Name) => {
                        reject_duplicate(name.as_ref(), "duplicate field `name`")?;
                        name = Some(self.read_text()?.into_owned());
                    }
                    Some(Field::Authorities) => {
                        reject_duplicate(authorities.as_ref(), "duplicate field `authorities`")?;
                        authorities = Some(
                            self.read_bounded(&AUTHORITIES, |p| Ok(p.read_text()?.into_owned()))?,
                        );
                    }
                    Some(Field::Attributes) => {
                        reject_duplicate(attributes.as_ref(), "duplicate field `attributes`")?;
                        attributes = Some(self.read_bounded(&ATTRIBUTES, |p| {
                            let key = p.read_text()?.into_owned();
                            p.expect(b':', "expected ':'")?;
                            Ok((key, p.read_text()?.into_owned()))
                        })?);
                    }
                    None => self.apart(Self::skip_value)?,
                }
                if self.closes(b'}', "expected ',' or '}' in principal object")? {
                    break;
                }
            }
        }
        let principal = Principal::new(PrincipalData {
            name: name.ok_or("missing field `name` in `principal`")?,
            authorities: authorities.unwrap_or_default(),
            attributes: attributes.unwrap_or_default(),
        });
        Ok((Some(principal), self.pos))
    }

    /// Parse the container `kind` whose elements `item` reads into `C`,
    /// rejecting more than [`MAX_PRINCIPAL_ENTRIES`] elements (counted as
    /// read, so a repeated attribute key still counts).
    #[expect(clippy::inline_always, reason = "see Parser::open_string")]
    #[inline(always)]
    fn read_bounded<T, C: Default + Extend<T>>(
        &mut self,
        kind: &Bounded,
        mut item: impl FnMut(&mut Self) -> Result<T, Rejected>,
    ) -> Result<C, Rejected> {
        self.expect(kind.open, kind.not_open)?;
        let mut out = C::default();
        if self.eat(kind.close) {
            return Ok(out);
        }
        for _ in 0..MAX_PRINCIPAL_ENTRIES {
            out.extend(std::iter::once(item(self)?));
            if self.closes(kind.close, kind.neither)? {
                return Ok(out);
            }
        }
        Err(kind.too_many)
    }
}
