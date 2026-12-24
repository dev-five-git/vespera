//! `serde_json::to_string` for a library built without optimisation.
//!
//! A proc macro is one in every dev build, and most of a release build's
//! profiles leave it one. There serde_json takes thousands of instructions for a
//! string of the document: it splits the text twice for each byte and calls its
//! formatter, its writer and an error conversion for each quote. The document is
//! strings for the most part, so writing it cost more than building half of it.
//!
//! [`to_string`] writes the same text for every value (held against serde_json
//! by the tests) with one index loop per string and one buffer. A float goes
//! through serde_json, whose shortest digits are not to be had elsewhere.

use std::fmt::Write as _;

use serde::ser::{self, Error as _, Serialize};
use serde_json::{Error, Result};

/// `value` as compact JSON.
pub fn to_string<T: Serialize + ?Sized>(value: &T) -> Result<String> {
    let mut json = Json {
        text: String::new(),
        verbatim: false,
    };
    value.serialize(&mut json)?;
    Ok(json.text)
}

struct Json {
    text: String,
    /// The next string is JSON already (see [`Json::serialize_struct`]).
    verbatim: bool,
}

impl Json {
    fn string(&mut self, value: &str) {
        let bytes = value.as_bytes();
        self.text.push('"');
        // The text from `from` to `at` is still to be copied.
        let (mut from, mut at) = (0, 0);
        while at < bytes.len() {
            let byte = bytes[at];
            if byte < b' ' || byte == b'"' || byte == b'\\' {
                self.text.push_str(&value[from..at]);
                self.escape(byte);
                from = at + 1;
            }
            at += 1;
        }
        self.text.push_str(&value[from..]);
        self.text.push('"');
    }

    fn escape(&mut self, byte: u8) {
        let short = match byte {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            b'\n' => "\\n",
            b'\r' => "\\r",
            b'\t' => "\\t",
            0x08 => "\\b",
            0x0c => "\\f",
            _ => {
                let _ = write!(self.text, "\\u{byte:04x}");
                return;
            }
        };
        self.text.push_str(short);
    }

    /// The items of an array or an object, between `open` and `close`.
    fn items(&mut self, open: &str, close: &'static str) -> Items<'_> {
        self.text.push_str(open);
        Items {
            json: self,
            first: true,
            close,
        }
    }

    /// `{"name":`, what an enum variant with data is written after.
    fn variant(&mut self, name: &str) {
        self.text.push('{');
        self.string(name);
        self.text.push(':');
    }
}

/// An open array or object.
struct Items<'a> {
    json: &'a mut Json,
    first: bool,
    close: &'static str,
}

impl Items<'_> {
    fn separate(&mut self) {
        if !self.first {
            self.json.text.push(',');
        }
        self.first = false;
    }

    fn element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
        self.separate();
        value.serialize(&mut *self.json)
    }

    fn field<T: Serialize + ?Sized>(&mut self, name: &str, value: &T) -> Result<()> {
        if !self.json.verbatim {
            self.separate();
            self.json.string(name);
            self.json.text.push(':');
        }
        value.serialize(&mut *self.json)
    }

    fn close(self) {
        self.json.text.push_str(self.close);
    }
}

/// The methods that write what `Display` does.
macro_rules! displayed {
    ($($method:ident: $type:ty),*) => {
        $(fn $method(self, value: $type) -> Result<()> {
            let _ = write!(self.text, "{value}");
            Ok(())
        })*
    };
}

impl<'a> ser::Serializer for &'a mut Json {
    type Ok = ();
    type Error = Error;
    type SerializeSeq = Items<'a>;
    type SerializeTuple = Items<'a>;
    type SerializeTupleStruct = Items<'a>;
    type SerializeTupleVariant = Items<'a>;
    type SerializeMap = Items<'a>;
    type SerializeStruct = Items<'a>;
    type SerializeStructVariant = Items<'a>;

    displayed!(
        serialize_bool: bool, serialize_i8: i8, serialize_i16: i16, serialize_i32: i32,
        serialize_i64: i64, serialize_i128: i128, serialize_u8: u8, serialize_u16: u16,
        serialize_u32: u32, serialize_u64: u64, serialize_u128: u128
    );

    fn serialize_f32(self, value: f32) -> Result<()> {
        self.text.push_str(&serde_json::to_string(&value)?);
        Ok(())
    }

    fn serialize_f64(self, value: f64) -> Result<()> {
        self.text.push_str(&serde_json::to_string(&value)?);
        Ok(())
    }

    fn serialize_char(self, value: char) -> Result<()> {
        self.serialize_str(value.encode_utf8(&mut [0; 4]))
    }

    fn serialize_str(self, value: &str) -> Result<()> {
        if self.verbatim {
            self.verbatim = false;
            self.text.push_str(value);
        } else {
            self.string(value);
        }
        Ok(())
    }

    fn serialize_bytes(self, value: &[u8]) -> Result<()> {
        self.collect_seq(value)
    }

    fn serialize_none(self) -> Result<()> {
        self.serialize_unit()
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<()> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<()> {
        self.text.push_str("null");
        Ok(())
    }

    fn serialize_unit_struct(self, _: &'static str) -> Result<()> {
        self.serialize_unit()
    }

    fn serialize_unit_variant(self, _: &'static str, _: u32, name: &'static str) -> Result<()> {
        self.serialize_str(name)
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<()> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        _: u32,
        name: &'static str,
        value: &T,
    ) -> Result<()> {
        self.variant(name);
        value.serialize(&mut *self)?;
        self.text.push('}');
        Ok(())
    }

    fn serialize_seq(self, _: Option<usize>) -> Result<Items<'a>> {
        Ok(self.items("[", "]"))
    }

    fn serialize_tuple(self, _: usize) -> Result<Items<'a>> {
        Ok(self.items("[", "]"))
    }

    fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<Items<'a>> {
        Ok(self.items("[", "]"))
    }

    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        name: &'static str,
        _: usize,
    ) -> Result<Items<'a>> {
        self.variant(name);
        Ok(self.items("[", "]}"))
    }

    fn serialize_map(self, _: Option<usize>) -> Result<Items<'a>> {
        Ok(self.items("{", "}"))
    }

    /// Two types of serde_json hand their text over as the one field of a struct
    /// of a private name: a `RawValue`, and a `Number` under the feature
    /// `arbitrary_precision`, which any crate of the user's build can turn on.
    fn serialize_struct(self, name: &'static str, _: usize) -> Result<Items<'a>> {
        self.verbatim = matches!(
            name,
            "$serde_json::private::Number" | "$serde_json::private::RawValue"
        );
        Ok(if self.verbatim {
            self.items("", "")
        } else {
            self.items("{", "}")
        })
    }

    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        name: &'static str,
        _: usize,
    ) -> Result<Items<'a>> {
        self.variant(name);
        Ok(self.items("{", "}}"))
    }
}

/// The traits of the arrays, and those of the objects with named fields.
macro_rules! open {
    ($($trait:ident $method:ident $($name:ident)?),*) => {
        $(impl ser::$trait for Items<'_> {
            type Ok = ();
            type Error = Error;

            fn $method<T: Serialize + ?Sized>(
                &mut self,
                $($name: &'static str,)?
                value: &T,
            ) -> Result<()> {
                open!(@write self value $($name)?)
            }

            fn end(self) -> Result<()> {
                self.close();
                Ok(())
            }
        })*
    };
    (@write $items:ident $value:ident) => { $items.element($value) };
    (@write $items:ident $value:ident $name:ident) => { $items.field($name, $value) };
}

open!(
    SerializeSeq serialize_element,
    SerializeTuple serialize_element,
    SerializeTupleStruct serialize_field,
    SerializeTupleVariant serialize_field,
    SerializeStruct serialize_field name,
    SerializeStructVariant serialize_field name
);

impl ser::SerializeMap for Items<'_> {
    type Ok = ();
    type Error = Error;

    /// A number or a bool is written as the string of it, as serde_json does;
    /// what is neither that nor a string is no key.
    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<()> {
        self.separate();
        let start = self.json.text.len();
        key.serialize(&mut *self.json)?;
        match self.json.text.as_bytes()[start] {
            b'"' => {}
            b'{' | b'[' | b'n' => return Err(Error::custom("key must be a string")),
            _ => {
                self.json.text.insert(start, '"');
                self.json.text.push('"');
            }
        }
        self.json.text.push(':');
        Ok(())
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
        value.serialize(&mut *self.json)
    }

    fn end(self) -> Result<()> {
        self.close();
        Ok(())
    }
}

#[cfg(test)]
mod tests;
