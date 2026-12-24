//! Reading and writing plain data through one compiled reader and writer.
//!
//! `serde_derive` gives each struct a reader and a writer of its own, generic
//! over the format, and every crate that uses them compiles them again. An
//! application waits for `vespera_macro`, compiled unoptimised, before anything
//! of its own can start: a tenth of that crate was such code, and neither it nor
//! this crate could start before the derive itself (another proc macro) was
//! built. Hence no derive below `vespera_macro`, which
//! `crates/vespera/tests/build_units.rs` locks.
//!
//! Here a type only says where its parts are, which [`record!`](crate::record)
//! writes for a struct: a [`Slot`] for each value to read, a [`View`] of each
//! value to write. One reader ([`Fill`]) and one writer ([`View`]'s
//! `Serialize`) per format serve every type. What they accept, refuse and
//! write, and how they word an error, is what the derive did.

mod fields;
mod read;
mod write;

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::extensions::{Extensions, is_extension};
use crate::schema::{Schema, SchemaSlot};

pub(crate) use read::duplicate;
pub use read::{Fill, from_text};
pub use write::Bound;

/// A value a record can hold.
pub trait Field {
    /// What a value is before it is read, and what an absent one stays.
    fn blank() -> Self
    where
        Self: Sized;
    fn slot(&mut self) -> Slot<'_>;
    fn view(&self) -> View<'_>;
}

/// Where a value that is read goes.
pub enum Slot<'a> {
    Text(&'a mut String),
    Path(&'a mut PathBuf),
    Flag(&'a mut bool),
    Number(&'a mut f64),
    Integer(&'a mut dyn Integer),
    Name(&'a mut dyn Named),
    Json(&'a mut Value),
    /// `null`, or a value.
    Optional(&'a mut dyn Optional),
    List(&'a mut dyn Items),
    Map(&'a mut dyn Items),
    Record(&'a mut dyn Record),
    Schema(SchemaSlot<'a>),
}

/// A value to write.
#[derive(Clone, Copy)]
pub enum View<'a> {
    Null,
    Flag(bool),
    Integer(u64),
    /// A bound of a schema: a whole number is written without a fraction.
    Number(f64),
    Text(&'a str),
    Path(&'a Path),
    Json(&'a Value),
    Array(&'a dyn Parts),
    Object(&'a dyn Parts),
    /// A schema, `nullable` or not whatever it says itself.
    Schema(&'a Schema, bool),
    /// What cannot be written, and why.
    Invalid(&'static str),
}

/// Takes the parts of an array or object one by one, each with its key (which
/// an array ignores); `false` when it wants no more.
pub type Write<'w> = dyn FnMut(&str, View<'_>) -> bool + 'w;

/// What is written as an array or an object.
pub trait Parts {
    /// Hands `write` each part until it answers `false`; its last answer.
    fn each(&self, write: &mut Write<'_>) -> bool;
}

/// Reads one item into its slot; `false` when there was none.
pub type Read<'r> = dyn FnMut(&str, Slot<'_>) -> bool + 'r;

/// A list, or a map with text keys.
pub trait Items: Parts {
    /// Adds the item that `read` fills, if it finds one: what `read` answered.
    /// In a map it replaces the one under `key`, or gives `key` back unread
    /// when each key may come `once`.
    fn add(&mut self, key: String, once: bool, read: &mut Read<'_>) -> Result<bool, String>;
}

/// `Option`.
pub trait Optional {
    /// Makes it `Some`: the slot of what is in it.
    fn some(&mut self) -> Slot<'_>;
}

/// An unsigned integer.
pub trait Integer {
    fn type_name(&self) -> &'static str;
    /// `false` when `value` is too large for it.
    fn set(&mut self, value: u64) -> bool;
}

/// An enum without data, read and written as the name of its variant.
pub trait Named {
    fn type_name(&self) -> &'static str;
    fn names(&self) -> &'static [&'static str];
    /// Makes it the variant of `names()[index]`.
    fn set(&mut self, index: usize);
}

/// A struct (or a tuple: a struct without keys).
pub trait Record: Parts {
    fn shape(&self) -> &'static Shape;
    /// The slot of field number `index`, in the order of [`Shape::keys`].
    fn slot(&mut self, index: usize) -> Option<Slot<'_>>;
    /// Where the `x-*` keys of an [`open`](Shape::open) record go.
    fn extensions(&mut self) -> Option<&mut Extensions> {
        None
    }
}

/// What the reader has to know of a [`Record`].
pub struct Shape {
    /// The type's name for errors, `struct Contact`.
    pub name: &'static str,
    pub keys: &'static [&'static str],
    /// Whether the key must be there, and how its value is read.
    pub fields: &'static [(bool, Rule)],
    /// Keeps its `x-*` keys.
    pub open: bool,
    /// Is not supported as a Reference Object, and read through a buffer that
    /// refuses a repeated key at any depth.
    pub inline: bool,
}

/// How a value is read, where its type alone does not tell.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    Plain,
    /// A `null` is a value, not an absent one.
    Present,
    /// A `null` is a value, and a repeated key in it is refused at any depth.
    Strict,
    /// The items are read as [`Rule::Strict`], `null` is absent.
    StrictItems,
    /// A map (or the maps of a list) with each key at most once. An error in a
    /// value names its key.
    Once,
    /// As [`Rule::Once`], without the `x-*` keys (paths, responses).
    Paths,
    /// [`Rule::Once`] of [`Rule::StrictItems`] (links).
    Links,
    /// [`Rule::Once`] of [`Rule::Callback`].
    Callbacks,
    /// As [`Rule::Paths`], and `$ref` is refused.
    Callback,
}

impl Rule {
    /// The rule of the values in a map read by this one.
    const fn inside(self) -> Self {
        match self {
            Self::Links => Self::Strict,
            Self::Callbacks => Self::Callback,
            _ => Self::Plain,
        }
    }
}

/// The `x-*` entries of an open record (another key a caller put there could
/// shadow a field).
pub fn extension_parts(extensions: &Extensions, write: &mut Write<'_>) -> bool {
    extensions
        .iter()
        .filter(|(key, _)| is_extension(key))
        .all(|(key, value)| write(key, View::Json(value)))
}

/// Makes a struct a [`Record`]: `field: "key" kind`, with `by Rule` for a value
/// not read plainly. The kinds:
///
/// - `required`: must be there, always written;
/// - `always`: may be absent (its blank value), always written;
/// - `some`: may be absent, `None` is not written;
/// - `filled`: may be absent, an empty one is not written;
/// - `set`: may be absent, `false` is not written;
/// - `when(test)`: may be absent, written when `test(&value)`.
///
/// `starts` holds the blank values that differ from the type's, `plus` the
/// fields that are neither read nor written.
#[doc(hidden)]
#[macro_export]
macro_rules! record {
    (
        $type:ident $($form:ident)* {
            $($field:ident: $key:literal $kind:ident $(($test:path))? $(by $rule:ident)?,)*
        }
        $(starts { $($start:ident: $value:expr,)* })?
        $(plus { $($extra:ident: $none:expr,)* })?
    ) => {
        impl $crate::record::Field for $type {
            #[allow(unused_mut)]
            fn blank() -> Self {
                let mut blank = Self {
                    $($field: $crate::record::Field::blank(),)*
                    $($($extra: $none,)*)?
                };
                $($(blank.$start = $value;)*)?
                blank
            }

            fn slot(&mut self) -> $crate::record::Slot<'_> {
                $crate::record::Slot::Record(self)
            }

            fn view(&self) -> $crate::record::View<'_> {
                $crate::record::View::Object(self)
            }
        }

        impl $crate::record::Parts for $type {
            fn each(&self, write: &mut $crate::record::Write<'_>) -> bool {
                true
                    $(&& $crate::record!(@write $kind $(($test))? $key self.$field, write))*
                    $(&& $crate::record!(@parts $form self write))*
            }
        }

        impl $crate::record::Record for $type {
            fn shape(&self) -> &'static $crate::record::Shape {
                const {
                    &$crate::record::Shape {
                        name: stringify!($type),
                        keys: &[$($key),*],
                        fields: &[$((
                            $crate::record!(@required $kind),
                            $crate::record!(@rule $($rule)?),
                        )),*],
                        open: false $(|| $crate::record!(@open $form))*,
                        inline: false $(|| $crate::record!(@inline $form))*,
                    }
                }
            }

            fn slot(&mut self, index: usize) -> Option<$crate::record::Slot<'_>> {
                #[allow(non_camel_case_types, clippy::upper_case_acronyms)]
                enum At {
                    $($field,)*
                }
                match index {
                    $(at if at == At::$field as usize => {
                        Some($crate::record::Field::slot(&mut self.$field))
                    })*
                    _ => None,
                }
            }

            $($crate::record!(@extensions $form);)*
        }
    };
    (@write required $key:literal $value:expr, $write:ident) => {
        $write($key, $crate::record::Field::view(&$value))
    };
    (@write always $key:literal $value:expr, $write:ident) => {
        $write($key, $crate::record::Field::view(&$value))
    };
    (@write some $key:literal $value:expr, $write:ident) => {
        ($value.is_none() || $write($key, $crate::record::Field::view(&$value)))
    };
    (@write filled $key:literal $value:expr, $write:ident) => {
        ($value.is_empty() || $write($key, $crate::record::Field::view(&$value)))
    };
    (@write set $key:literal $value:expr, $write:ident) => {
        (!$value || $write($key, $crate::record::Field::view(&$value)))
    };
    (@write when($test:path) $key:literal $value:expr, $write:ident) => {
        (!$test(&$value) || $write($key, $crate::record::Field::view(&$value)))
    };
    (@parts open $this:ident $write:ident) => {
        $crate::record::extension_parts(&$this.extensions, $write)
    };
    (@parts inline $this:ident $write:ident) => { true };
    (@required required) => { true };
    (@required $kind:ident) => { false };
    (@rule) => { $crate::record::Rule::Plain };
    (@rule $rule:ident) => { $crate::record::Rule::$rule };
    (@open open) => { true };
    (@open inline) => { false };
    (@inline inline) => { true };
    (@inline open) => { false };
    (@extensions inline) => {};
    (@extensions open) => {
        fn extensions(&mut self) -> Option<&mut $crate::Extensions> {
            Some(&mut self.extensions)
        }
    };
}

/// Makes an enum without data a [`Field`] that holds one of its variants' names,
/// `$blank` before it is read. A name can be read `as` another variant.
macro_rules! names {
    ($type:ident = $blank:ident { $($variant:ident: $name:literal $(as $read:ident)?,)* }) => {
        impl $type {
            /// Its name in the document.
            pub(crate) const fn document_name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)*
                }
            }
        }

        impl $crate::record::Named for $type {
            fn type_name(&self) -> &'static str {
                stringify!($type)
            }

            fn names(&self) -> &'static [&'static str] {
                &[$($name),*]
            }

            fn set(&mut self, index: usize) {
                *self = [$($crate::record::names!(@read $variant $($read)?)),*][index];
            }
        }

        impl $crate::record::Field for $type {
            fn blank() -> Self {
                Self::$blank
            }

            fn slot(&mut self) -> $crate::record::Slot<'_> {
                $crate::record::Slot::Name(self)
            }

            fn view(&self) -> $crate::record::View<'_> {
                $crate::record::View::Text(self.document_name())
            }
        }

        $crate::record::serde!($type);
    };
    (@read $variant:ident) => { Self::$variant };
    (@read $variant:ident $read:ident) => { Self::$read };
}
pub(crate) use names;

/// serde's traits for a type, over the shared reader and writer. The caller has
/// `serde_core` in its dependencies.
#[doc(hidden)]
#[macro_export]
macro_rules! record_serde {
    ($($type:ident)*) => {
        $(
            impl serde_core::Serialize for $type {
                fn serialize<S: serde_core::Serializer>(
                    &self,
                    output: S,
                ) -> Result<S::Ok, S::Error> {
                    serde_core::Serialize::serialize(&$crate::record::Field::view(self), output)
                }
            }

            impl<'de> serde_core::Deserialize<'de> for $type {
                fn deserialize<D: serde_core::Deserializer<'de>>(
                    input: D,
                ) -> Result<Self, D::Error> {
                    let mut value = <Self as $crate::record::Field>::blank();
                    let slot = $crate::record::Field::slot(&mut value);
                    serde_core::de::DeserializeSeed::deserialize(
                        $crate::record::Fill::plain(slot),
                        input,
                    )?;
                    Ok(value)
                }
            }
        )*
    };
}
pub(crate) use record_serde as serde;

#[cfg(test)]
mod tests;
