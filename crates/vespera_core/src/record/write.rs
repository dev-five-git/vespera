//! The one writer of every [`View`].

use serde_core::Serialize;
use serde_core::ser::{Error as _, SerializeMap, SerializeSeq, Serializer};

use super::View;

/// A bound of a schema as it is written: a whole number without a fraction.
pub enum Bound {
    Integer(i64),
    Float(f64),
}

impl Bound {
    /// An error for a number that is not finite: `serde_json` would write it as
    /// `null`, which is no JSON Schema number.
    pub fn of(number: f64) -> Result<Self, String> {
        if !number.is_finite() {
            return Err(format!(
                "invalid Schema: numeric constraint must be finite, got {number}"
            ));
        }
        Ok(lossless_integer_form(number).map_or(Self::Float(number), Self::Integer))
    }
}

impl Serialize for View<'_> {
    fn serialize<S: Serializer>(&self, output: S) -> Result<S::Ok, S::Error> {
        match *self {
            View::Null => output.serialize_unit(),
            View::Flag(flag) => output.serialize_bool(flag),
            View::Integer(number) => output.serialize_u64(number),
            View::Number(number) => match Bound::of(number).map_err(S::Error::custom)? {
                Bound::Integer(number) => output.serialize_i64(number),
                Bound::Float(number) => output.serialize_f64(number),
            },
            View::Text(text) => output.serialize_str(text),
            View::Path(path) => path.serialize(output),
            View::Json(value) => value.serialize(output),
            View::Array(parts) => {
                let mut array = output.serialize_seq(None)?;
                let mut written = Ok(());
                parts.each(&mut |_, view| {
                    written = array.serialize_element(&view);
                    written.is_ok()
                });
                written?;
                array.end()
            }
            View::Object(parts) => {
                let mut object = output.serialize_map(None)?;
                let mut written = Ok(());
                parts.each(&mut |key, view| {
                    written = object.serialize_entry(key, &view);
                    written.is_ok()
                });
                written?;
                object.end()
            }
            View::Schema(schema, nullable) => {
                View::Object(&schema.written(nullable)).serialize(output)
            }
            View::Invalid(reason) => Err(S::Error::custom(reason)),
        }
    }
}

/// The `i64` rendering of `value`, or `None` when `value` is not a whole number
/// that survives the `f64 → i64 → f64` round trip.
///
/// Float→int casts SATURATE in Rust, so an out-of-range constraint (`1e20`,
/// or exactly `2^63`, whose saturated `i64::MAX` rounds back to `2^63` as an
/// `f64`) would silently become `i64::MAX` and corrupt the generated spec.
/// Only whole numbers in `[-2^63, 2^63)` take the integer form; every such
/// `f64` converts to `i64` exactly.
#[allow(clippy::cast_possible_truncation)]
fn lossless_integer_form(value: f64) -> Option<i64> {
    /// `2^63` — the first whole `f64` beyond `i64::MAX`.
    const I64_BOUND: f64 = 9_223_372_036_854_775_808.0;
    if value.fract() != 0.0 || !(-I64_BOUND..I64_BOUND).contains(&value) {
        return None;
    }
    Some(value as i64)
}
