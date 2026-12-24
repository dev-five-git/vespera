//! The compact JSON text of a [`Field`], for a library built without
//! optimisation.
//!
//! A proc macro is one in every dev build, and most of a release build's
//! profiles leave it one. There serde_json takes thousands of instructions for a
//! string of the document: it splits the text twice for each byte and calls its
//! formatter, its writer and an error conversion for each quote. The document is
//! strings for the most part, so writing it cost more than building half of it.
//!
//! [`to_string`] writes the same text (held against serde_json by the tests)
//! with one index loop per string, one buffer, and no code of its own per type.

use std::fmt::Write as _;

use serde_json::Value;
use vespera_core::record::{Bound, Field, Parts, View};

/// `value` as compact JSON, or why it has none.
pub fn to_string(value: &dyn Field) -> Result<String, String> {
    let mut json = Json {
        text: String::new(),
        failure: None,
    };
    json.view(value.view());
    json.failure.map_or(Ok(json.text), Err)
}

/// Whether both have the same text, or neither has one.
pub fn same(first: &dyn Field, second: &dyn Field) -> bool {
    to_string(first).ok() == to_string(second).ok()
}

/// `value` as a JSON tree, or `None` when it has none.
pub fn to_value(value: &dyn Field) -> Option<Value> {
    to_string(value).ok()?.parse().ok()
}

struct Json {
    text: String,
    failure: Option<String>,
}

impl Json {
    /// `false` when `value` cannot be written: the text is given up.
    fn view(&mut self, value: View<'_>) -> bool {
        match value {
            View::Null => self.text.push_str("null"),
            View::Flag(flag) => self.text.push_str(if flag { "true" } else { "false" }),
            View::Integer(number) => _ = write!(self.text, "{number}"),
            View::Number(number) => match Bound::of(number) {
                Ok(Bound::Integer(number)) => _ = write!(self.text, "{number}"),
                Ok(Bound::Float(number)) => self.value(&Value::from(number)),
                Err(reason) => return self.fail(reason),
            },
            View::Text(text) => self.string(text),
            View::Path(path) => match path.to_str() {
                Some(text) => self.string(text),
                None => return self.fail("path contains invalid UTF-8 characters".to_owned()),
            },
            View::Json(value) => self.value(value),
            View::Array(parts) => return self.parts(false, parts),
            View::Object(parts) => return self.parts(true, parts),
            View::Schema(schema, nullable) => return self.parts(true, &schema.written(nullable)),
            View::Invalid(reason) => return self.fail(reason.to_owned()),
        }
        true
    }

    fn fail(&mut self, reason: String) -> bool {
        self.failure = Some(reason);
        false
    }

    fn parts(&mut self, object: bool, parts: &dyn Parts) -> bool {
        self.text.push(if object { '{' } else { '[' });
        let mut first = true;
        let written = parts.each(&mut |key, value| {
            self.separate(&mut first);
            if object {
                self.key(key);
            }
            self.view(value)
        });
        self.text.push(if object { '}' } else { ']' });
        written
    }

    fn separate(&mut self, first: &mut bool) {
        if !*first {
            self.text.push(',');
        }
        *first = false;
    }

    fn key(&mut self, key: &str) {
        self.string(key);
        self.text.push(':');
    }

    fn value(&mut self, value: &Value) {
        let mut first = true;
        match value {
            Value::Null => self.text.push_str("null"),
            Value::Bool(flag) => self.text.push_str(if *flag { "true" } else { "false" }),
            Value::Number(number) => _ = write!(self.text, "{number}"),
            Value::String(text) => self.string(text),
            Value::Array(items) => {
                self.text.push('[');
                for item in items {
                    self.separate(&mut first);
                    self.value(item);
                }
                self.text.push(']');
            }
            Value::Object(entries) => {
                self.text.push('{');
                for (key, value) in entries {
                    self.separate(&mut first);
                    self.key(key);
                    self.value(value);
                }
                self.text.push('}');
            }
        }
    }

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
}

#[cfg(test)]
mod tests;
