//! OpenAPI Specification Extensions (`x-*` fields).
//!
//! Objects that support them carry a
//! `#[serde(flatten, with = "crate::extensions")] extensions` map: on
//! deserialize it keeps only the keys starting with `x-` (every other
//! unknown key is ignored as before); on serialize it writes only those
//! keys, so a hand-inserted non-`x-` key can never shadow a real field.
//!
//! The Paths, Responses and Callback objects are plain maps here (path /
//! status code / runtime expression → value), so their `x-*` keys are
//! skipped on deserialize instead ([`skip_extension_keys`]): an extension
//! value is never mistaken for a Path Item / Response, and never comes back
//! as a bogus route or status.
//!
//! **Known limit:** the objects below do not carry the map, so their `x-*`
//! keys are dropped on deserialize (not stored, not re-emitted): `Components`,
//! `Parameter`, `RequestBody`, `Response`, `Header`, `Example`, `Encoding`,
//! `SecurityScheme`, `OAuthFlows`, `OAuthFlow`, `Contact`, `License`,
//! `ServerVariable`, `Server`, `Tag`, `MediaType`, `Schema`, `Discriminator`
//! and `ExternalDocumentation`. Adding the field to them would
//! add a public field to literal-constructible structs (a breaking change for
//! a Patch release), so the limit is kept until the next breaking release.

use crate::route::StrictValue;
use serde::de::{Error, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serializer};
use std::collections::BTreeSet;
use std::collections::btree_map::{BTreeMap, Entry};
use std::fmt;
use std::marker::PhantomData;

/// Specification extensions of one object: `x-*` key → any JSON value.
pub type Extensions = BTreeMap<String, serde_json::Value>;

fn is_extension(key: &str) -> bool {
    key.starts_with("x-")
}

/// The error for a key written twice in one object, worded as serde's derived
/// reads word theirs.
fn duplicate<E: Error>(key: &str) -> E {
    E::custom(format_args!("duplicate field `{key}`"))
}

pub fn serialize<S>(extensions: &Extensions, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    serializer.collect_map(extensions.iter().filter(|(key, _)| is_extension(key)))
}

/// Reads the flattened entries: `x-*` keys are kept, every other key is
/// skipped. A repeated `x-*` key is refused (`duplicate field`), as the
/// Paths / Callback maps refuse one, and so is a repeated key inside an
/// `x-*` value (except a repeated `$ref`, which keeps the last value, see
/// [`StrictValue`]): each value is read as [`StrictValue`], as an Operation's
/// buffered extensions are. The flattened input still carries every entry
/// (serde's flatten buffer keeps repeats), so the check is exact.
pub fn deserialize<'de, D>(deserializer: D) -> Result<Extensions, D::Error>
where
    D: Deserializer<'de>,
{
    deserializer.deserialize_map(ExtensionsVisitor)
}

struct ExtensionsVisitor;

impl<'de> Visitor<'de> for ExtensionsVisitor {
    type Value = Extensions;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a map")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Extensions, A::Error> {
        let mut extensions = Extensions::new();
        while let Some(key) = map.next_key::<String>()? {
            if is_extension(&key) {
                let value = map.next_value::<StrictValue>()?.0;
                match extensions.entry(key) {
                    Entry::Vacant(entry) => {
                        entry.insert(value);
                    }
                    Entry::Occupied(entry) => return Err(duplicate(entry.key())),
                }
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(extensions)
    }
}

/// `deserialize_with` for `Components.links`: each Link Object is read as a
/// [`StrictValue`], so a key repeated at any depth is refused (`duplicate
/// field`) as an inline-only object refuses one, instead of the last
/// duplicate being kept by a plain `serde_json::Value` (a repeated `$ref` is
/// kept as the last value, as `StrictValue` reads every object).
pub fn refuse_duplicate_link_keys<'de, D>(
    deserializer: D,
) -> Result<Option<BTreeMap<String, serde_json::Value>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<UniqueMap<StrictValue>>::deserialize(deserializer).map(|unique| {
        unique.map(|map| {
            map.0
                .into_iter()
                .map(|(key, StrictValue(link))| (key, link))
                .collect()
        })
    })
}

/// `deserialize_with` for a Paths / Responses / Callback map: the `x-*`
/// keys are dropped before the rest is read as `V` (an extension value is
/// never parsed as a Path Item / Response).
///
/// The map is streamed, not buffered through a `Value`: each value is read by
/// its own `Deserialize` (so a repeated key inside a Path Item or Operation
/// is refused by that type's derive), and a repeated map key is refused here.
pub fn skip_extension_keys<'de, D, V>(deserializer: D) -> Result<BTreeMap<String, V>, D::Error>
where
    D: Deserializer<'de>,
    V: Deserialize<'de>,
{
    deserializer.deserialize_map(ObjectMap::<V> {
        refuse_reference: false,
        value: PhantomData,
    })
}

/// `deserialize_with` for an optional Webhooks map (webhook name -> Path
/// Item). Unlike [`skip_extension_keys`] every key is kept, `x-*` included
/// (OAS 3.1 gives the Webhooks Object no extension exemption), but a
/// repeated key is refused (`duplicate field`) as the Paths map refuses one.
pub fn refuse_duplicate_keys<'de, D, V>(
    deserializer: D,
) -> Result<Option<BTreeMap<String, V>>, D::Error>
where
    D: Deserializer<'de>,
    V: Deserialize<'de>,
{
    Option::<UniqueMap<V>>::deserialize(deserializer).map(|unique| unique.map(|map| map.0))
}

/// `deserialize_with` for the document-level `security` list: every Security
/// Requirement Object is read with the [`UniqueMap`] guard, so a repeated
/// scheme name is refused (`duplicate field`) instead of the last one winning.
/// (The Operation's own `security` list is read inside its buffered,
/// inline-only object, which already refuses a repeated key.)
pub fn refuse_duplicate_requirements<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<crate::schema::SecurityRequirement>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<Vec<UniqueMap<Vec<String>>>>::deserialize(deserializer).map(|list| {
        list.map(|requirements| {
            requirements
                .into_iter()
                .map(|requirement| requirement.0)
                .collect()
        })
    })
}

/// Reads the value of `key`, an error in it prefixed with the key:
/// `/users: 200: ...`.
fn keyed_value<'de, A: MapAccess<'de>, V: Deserialize<'de>>(
    map: &mut A,
    key: &str,
) -> Result<V, A::Error> {
    map.next_value()
        .map_err(|err| A::Error::custom(format_args!("{key}: {err}")))
}

/// A JSON object read entry by entry into `BTreeMap<String, V>` with every
/// key kept: a repeated key is refused, the value is read as `V`.
pub struct UniqueMap<V>(pub BTreeMap<String, V>);

impl<'de, V: Deserialize<'de>> Deserialize<'de> for UniqueMap<V> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer
            .deserialize_map(UniqueMapVisitor(PhantomData))
            .map(Self)
    }
}

struct UniqueMapVisitor<V>(PhantomData<V>);

impl<'de, V: Deserialize<'de>> Visitor<'de> for UniqueMapVisitor<V> {
    type Value = BTreeMap<String, V>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a map")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut entries = BTreeMap::new();
        while let Some(key) = map.next_key::<String>()? {
            match entries.entry(key) {
                Entry::Vacant(entry) => {
                    let value = keyed_value(&mut map, entry.key())?;
                    entry.insert(value);
                }
                Entry::Occupied(entry) => return Err(duplicate(entry.key())),
            }
        }
        Ok(entries)
    }
}

/// `deserialize_with` for an optional `callbacks` map (callback name ->
/// Callback Object): every Callback's `x-*` extension keys are skipped, and
/// a Callback that is a Reference Object (`$ref`) is refused.
pub fn skip_callback_extension_keys<'de, D>(
    deserializer: D,
) -> Result<Option<BTreeMap<String, crate::route::Callback>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<Callbacks>::deserialize(deserializer).map(|callbacks| callbacks.map(|c| c.0))
}

/// The `callbacks` object: callback name (any string) → Callback Object.
struct Callbacks(BTreeMap<String, crate::route::Callback>);

impl<'de> Deserialize<'de> for Callbacks {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(CallbacksVisitor).map(Self)
    }
}

/// One Callback Object: a runtime expression → Path Item map. A Callback
/// takes no Reference Object (route docs), so a `$ref` key is refused
/// (bare or with siblings) instead of being read as a runtime expression
/// (`{"$ref": {}}` would load as an empty Path Item).
struct CallbackObject(crate::route::Callback);

impl<'de> Deserialize<'de> for CallbackObject {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer
            .deserialize_map(ObjectMap::<crate::route::PathItem> {
                refuse_reference: true,
                value: PhantomData,
            })
            .map(Self)
    }
}

struct CallbacksVisitor;

impl<'de> Visitor<'de> for CallbacksVisitor {
    type Value = BTreeMap<String, crate::route::Callback>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a map")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut callbacks = BTreeMap::new();
        while let Some(name) = map.next_key::<String>()? {
            match callbacks.entry(name) {
                // The error names the callback as well as the runtime
                // expression (the inner Path Item error carries it):
                // `onEvent: {$url}: ...`.
                Entry::Vacant(entry) => {
                    let CallbackObject(callback) = keyed_value(&mut map, entry.key())?;
                    entry.insert(callback);
                }
                Entry::Occupied(entry) => return Err(duplicate(entry.key())),
            }
        }
        Ok(callbacks)
    }
}

/// A JSON object read entry by entry into `BTreeMap<String, V>`: `x-*` keys
/// are read and dropped, every other value is read as `V` straight from the
/// input. A repeated key is refused (`duplicate field`), `x-*` keys
/// included, as the derived reads refuse one.
struct ObjectMap<V> {
    refuse_reference: bool,
    value: PhantomData<V>,
}

impl<'de, V: Deserialize<'de>> Visitor<'de> for ObjectMap<V> {
    type Value = BTreeMap<String, V>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a map")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut entries = BTreeMap::new();
        // The `x-*` keys, kept only to refuse their repetition.
        let mut extensions = BTreeSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if is_extension(&key) {
                if extensions.contains(&key) {
                    return Err(duplicate(&key));
                }
                // Read as a `StrictValue` (as the flattened `x-*` maps read
                // theirs), so a key repeated inside it is refused too.
                map.next_value::<StrictValue>()?;
                extensions.insert(key);
                continue;
            }
            match entries.entry(key) {
                Entry::Vacant(entry) if self.refuse_reference && entry.key() == "$ref" => {
                    return Err(A::Error::custom(
                        "a Reference Object (`$ref`) is not supported as a Callback Object; inline the referenced Callback",
                    ));
                }
                Entry::Vacant(entry) => {
                    let value = keyed_value(&mut map, entry.key())?;
                    entry.insert(value);
                }
                Entry::Occupied(entry) => return Err(duplicate(entry.key())),
            }
        }
        Ok(entries)
    }
}
