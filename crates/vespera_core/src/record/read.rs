//! The one reader of every [`Slot`].

use std::collections::BTreeSet;
use std::fmt;

use serde_core::Deserialize;
use serde_core::de::{
    DeserializeSeed, Deserializer, EnumAccess, Error, IgnoredAny, MapAccess, SeqAccess, Unexpected,
    VariantAccess, Visitor,
};
use serde_json::Value;

use super::{Field, Integer, Items, Named, Optional, Record, Rule, Shape, Slot};
use crate::extensions::{Extensions, is_extension};
use crate::route::StrictValue;

/// Reads one value into its slot.
pub struct Fill<'a> {
    pub slot: Slot<'a>,
    pub rule: Rule,
    /// The input is a `StrictValue` already.
    pub strict: bool,
}

impl<'a> Fill<'a> {
    pub const fn plain(slot: Slot<'a>) -> Self {
        Self {
            slot,
            rule: Rule::Plain,
            strict: false,
        }
    }
}

/// `value` read from the JSON in `text`.
pub fn from_text<T: Field>(text: &str) -> serde_json::Result<T> {
    let mut value = T::blank();
    fill_from_text(value.slot(), text)?;
    Ok(value)
}

fn fill_from_text(slot: Slot<'_>, text: &str) -> serde_json::Result<()> {
    let mut input = serde_json::Deserializer::from_str(text);
    Fill::plain(slot).deserialize(&mut input)?;
    input.end()
}

/// The error for a key written twice in one object.
pub fn duplicate<E: Error>(key: &str) -> E {
    E::custom(format_args!("duplicate field `{key}`"))
}

impl<'de> DeserializeSeed<'de> for Fill<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, input: D) -> Result<(), D::Error> {
        let Self { slot, rule, strict } = self;
        match slot {
            Slot::Text(text) => *text = String::deserialize(input)?,
            Slot::Path(path) => *path = String::deserialize(input)?.into(),
            Slot::Flag(flag) => *flag = bool::deserialize(input)?,
            Slot::Number(number) => *number = f64::deserialize(input)?,
            Slot::Integer(integer) => input.deserialize_u64(IntegerVisitor(integer))?,
            Slot::Name(name) => NameVisitor(name).read(input)?,
            Slot::Json(value) if rule == Rule::Strict => {
                *value = StrictValue::deserialize(input)?.0;
            }
            Slot::Json(value) => *value = Value::deserialize(input)?,
            Slot::Optional(optional) if matches!(rule, Rule::Present | Rule::Strict) => {
                let slot = optional.some();
                Fill { slot, rule, strict }.deserialize(input)?;
            }
            Slot::Optional(place) => input.deserialize_option(OptionalVisitor {
                place,
                rule,
                strict,
            })?,
            Slot::List(items) => input.deserialize_seq(ListVisitor {
                items,
                rule,
                strict,
            })?,
            Slot::Map(items) => input.deserialize_map(MapVisitor {
                items,
                rule,
                strict,
            })?,
            Slot::Schema(schema) => schema.read(input)?,
            Slot::Record(record) if record.shape().inline && !strict => {
                let StrictValue(value) = StrictValue::deserialize(input)?;
                RecordVisitor {
                    record,
                    strict: true,
                }
                .read(value)
                .map_err(D::Error::custom)?;
            }
            Slot::Record(record) => RecordVisitor { record, strict }.read(input)?,
        }
        Ok(())
    }
}

struct IntegerVisitor<'a>(&'a mut dyn Integer);

impl Visitor<'_> for IntegerVisitor<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0.type_name())
    }

    fn visit_u64<E: Error>(self, value: u64) -> Result<(), E> {
        if self.0.set(value) {
            Ok(())
        } else {
            Err(E::invalid_value(Unexpected::Unsigned(value), &self))
        }
    }

    fn visit_i64<E: Error>(self, value: i64) -> Result<(), E> {
        match u64::try_from(value) {
            Ok(value) => self.visit_u64(value),
            Err(_) => Err(E::invalid_value(Unexpected::Signed(value), &self)),
        }
    }
}

struct NameVisitor<'a>(&'a mut dyn Named);

impl NameVisitor<'_> {
    fn read<'de, D: Deserializer<'de>>(self, input: D) -> Result<(), D::Error> {
        let (name, names) = (self.0.type_name(), self.0.names());
        input.deserialize_enum(name, names, self)
    }
}

impl<'de> Visitor<'de> for NameVisitor<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "enum {}", self.0.type_name())
    }

    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<(), A::Error> {
        let (index, variant) = data.variant_seed(VariantName(self.0.names()))?;
        variant.unit_variant()?;
        self.0.set(index);
        Ok(())
    }
}

/// Reads a variant's name: its index.
struct VariantName(&'static [&'static str]);

impl<'de> DeserializeSeed<'de> for VariantName {
    type Value = usize;

    fn deserialize<D: Deserializer<'de>>(self, input: D) -> Result<usize, D::Error> {
        input.deserialize_identifier(self)
    }
}

impl Visitor<'_> for VariantName {
    type Value = usize;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("variant identifier")
    }

    fn visit_str<E: Error>(self, name: &str) -> Result<usize, E> {
        position(self.0, name).ok_or_else(|| E::unknown_variant(name, self.0))
    }
}

fn position(names: &[&str], name: &str) -> Option<usize> {
    names.iter().position(|known| *known == name)
}

struct OptionalVisitor<'a> {
    place: &'a mut dyn Optional,
    rule: Rule,
    strict: bool,
}

impl<'de> Visitor<'de> for OptionalVisitor<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("option")
    }

    fn visit_none<E>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_some<D: Deserializer<'de>>(self, input: D) -> Result<(), D::Error> {
        Fill {
            slot: self.place.some(),
            rule: self.rule,
            strict: self.strict,
        }
        .deserialize(input)
    }
}

struct ListVisitor<'a> {
    items: &'a mut dyn Items,
    rule: Rule,
    strict: bool,
}

impl<'de> Visitor<'de> for ListVisitor<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a sequence")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let rule = match self.rule {
            Rule::StrictItems => Rule::Strict,
            rule => rule,
        };
        let mut last = Ok(None);
        let mut read = |_: &str, slot: Slot<'_>| {
            let strict = self.strict;
            last = seq.next_element_seed(Fill { slot, rule, strict });
            matches!(last, Ok(Some(())))
        };
        while self.items.add(String::new(), false, &mut read) == Ok(true) {}
        last.map(drop)
    }
}

struct MapVisitor<'a> {
    items: &'a mut dyn Items,
    rule: Rule,
    strict: bool,
}

impl<'de> Visitor<'de> for MapVisitor<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a map")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let Self {
            items,
            rule,
            strict,
        } = self;
        let once = rule != Rule::Plain;
        let closed = matches!(rule, Rule::Paths | Rule::Callback);
        // The `x-*` keys left out, kept only to refuse their repetition.
        let mut left_out = BTreeSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if closed && is_extension(&key) {
                if left_out.contains(&key) {
                    return Err(duplicate(&key));
                }
                map.next_value::<StrictValue>()?;
                left_out.insert(key);
                continue;
            }
            if rule == Rule::Callback && key == "$ref" {
                return Err(A::Error::custom(
                    "a Reference Object (`$ref`) is not supported as a Callback Object; inline the referenced Callback",
                ));
            }
            let mut failed = Ok(());
            let added = items.add(key, once, &mut |key, slot| {
                let rule = rule.inside();
                if let Err(error) = map.next_value_seed(Fill { slot, rule, strict }) {
                    failed = Err(if once {
                        A::Error::custom(format_args!("{key}: {error}"))
                    } else {
                        error
                    });
                }
                failed.is_ok()
            });
            failed?;
            if let Err(key) = added {
                return Err(duplicate(&key));
            }
        }
        Ok(())
    }
}

struct RecordVisitor<'a> {
    record: &'a mut dyn Record,
    strict: bool,
}

impl RecordVisitor<'_> {
    fn read<'de, D: Deserializer<'de>>(self, input: D) -> Result<(), D::Error> {
        let shape = self.record.shape();
        if shape.open {
            input.deserialize_map(self)
        } else if shape.keys.is_empty() {
            input.deserialize_tuple(shape.fields.len(), self)
        } else {
            input.deserialize_struct(shape.name, shape.keys, self)
        }
    }

    /// Reads the value of field number `index`; `seen` has one bit per field
    /// already read.
    fn field<'de, A: MapAccess<'de>>(
        &mut self,
        index: usize,
        seen: &mut u64,
        map: &mut A,
    ) -> Result<(), A::Error> {
        let (shape, bit) = (self.record.shape(), 1 << index);
        if *seen & bit != 0 {
            return Err(duplicate(shape.keys[index]));
        }
        *seen |= bit;
        if let Some(slot) = self.record.slot(index) {
            let (rule, strict) = (shape.fields[index].1, self.strict);
            map.next_value_seed(Fill { slot, rule, strict })?;
        }
        Ok(())
    }

    /// Reads the value of the `x-*` key `key`.
    fn extension<'de, A: MapAccess<'de>>(
        &mut self,
        key: String,
        map: &mut A,
    ) -> Result<(), A::Error> {
        let StrictValue(value) = map.next_value()?;
        if let Some(kept) = self.record.extensions()
            && let Some(repeated) = keep(kept, key, value)
        {
            return Err(duplicate(&repeated));
        }
        Ok(())
    }
}

impl<'de> Visitor<'de> for RecordVisitor<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "struct {}", self.record.shape().name)
    }

    /// The parts in their order, without keys; a part that may be absent can be
    /// left out at the end.
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let Self { record, strict } = self;
        let fields = record.shape().fields;
        let mut index = 0;
        while let Some(slot) = record.slot(index) {
            let (required, rule) = fields[index];
            let part = seq.next_element_seed(Fill { slot, rule, strict })?;
            if required && part.is_none() {
                let whole = RecordVisitor { record, strict };
                return Err(A::Error::invalid_length(index, &whole));
            }
            index += 1;
        }
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(mut self, mut map: A) -> Result<(), A::Error> {
        let shape = self.record.shape();
        let mut seen = 0;
        while let Some(key) = map.next_key_seed(Keys(shape))? {
            match key {
                Key::Field(index) => self.field(index, &mut seen, &mut map)?,
                Key::Extension(key) => self.extension(key, &mut map)?,
                Key::Reference => {
                    let name = shape.name;
                    return Err(A::Error::custom(format_args!(
                        "a Reference Object (`$ref`) is not supported as a {name} Object; inline the referenced {name}"
                    )));
                }
                // Read, not skipped: a skipped value may be malformed.
                Key::Unknown if shape.open => _ = map.next_value::<Value>()?,
                Key::Unknown => _ = map.next_value::<IgnoredAny>()?,
            }
        }
        for (index, (required, _)) in shape.fields.iter().enumerate() {
            if *required && seen & (1 << index) == 0 {
                return Err(A::Error::missing_field(shape.keys[index]));
            }
        }
        Ok(())
    }
}

/// Puts `value` in `kept`; the key when it is there already.
fn keep(kept: &mut Extensions, key: String, value: Value) -> Option<String> {
    if kept.contains_key(&key) {
        return Some(key);
    }
    kept.insert(key, value);
    None
}

/// Reads a key of a record.
struct Keys(&'static Shape);

enum Key {
    Field(usize),
    Extension(String),
    Reference,
    Unknown,
}

impl Keys {
    fn key(&self, key: &str) -> Key {
        let shape = self.0;
        match position(shape.keys, key) {
            Some(index) => Key::Field(index),
            None if shape.open && is_extension(key) => Key::Extension(key.to_owned()),
            None if shape.inline && key == "$ref" => Key::Reference,
            None => Key::Unknown,
        }
    }
}

impl<'de> DeserializeSeed<'de> for Keys {
    type Value = Key;

    fn deserialize<D: Deserializer<'de>>(self, input: D) -> Result<Key, D::Error> {
        input.deserialize_identifier(self)
    }
}

impl Visitor<'_> for Keys {
    type Value = Key;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("field identifier")
    }

    fn visit_str<E>(self, key: &str) -> Result<Key, E> {
        Ok(self.key(key))
    }
}
