//! What a field can be: text, numbers, JSON, and what is made of them.

use std::collections::{BTreeMap, HashMap};
use std::hash::BuildHasher;
use std::path::PathBuf;
use std::rc::Rc;

use serde_json::Value;

use super::{Field, Integer, Items, Optional, Parts, Read, Record, Rule, Shape, Slot, View, Write};

/// The fields that are one slot and one view.
macro_rules! fields {
    ($($type:ty: $blank:expr, $slot:ident, |$value:ident| $view:expr;)*) => {
        $(impl Field for $type {
            fn blank() -> Self {
                $blank
            }

            fn slot(&mut self) -> Slot<'_> {
                Slot::$slot(self)
            }

            fn view(&self) -> View<'_> {
                let $value = self;
                $view
            }
        })*
    };
}

fields! {
    String: Self::new(), Text, |text| View::Text(text);
    PathBuf: Self::new(), Path, |path| View::Path(path);
    bool: false, Flag, |flag| View::Flag(*flag);
    f64: 0.0, Number, |number| View::Number(*number);
    Value: Self::Null, Json, |value| View::Json(value);
    u16: 0, Integer, |number| View::Integer(u64::from(*number));
    u32: 0, Integer, |number| View::Integer(u64::from(*number));
    u64: 0, Integer, |number| View::Integer(*number);
    usize: 0, Integer, |number| View::Integer(*number as u64);
}

macro_rules! integers {
    ($($type:ident)*) => {
        $(impl Integer for $type {
            fn type_name(&self) -> &'static str {
                stringify!($type)
            }

            fn set(&mut self, value: u64) -> bool {
                Self::try_from(value).map(|value| *self = value).is_ok()
            }
        })*
    };
}

integers!(u16 u32 u64 usize);

impl<T: Field> Field for Option<T> {
    fn blank() -> Self {
        None
    }

    fn slot(&mut self) -> Slot<'_> {
        Slot::Optional(self)
    }

    fn view(&self) -> View<'_> {
        self.as_ref().map_or(View::Null, Field::view)
    }
}

impl<T: Field> Optional for Option<T> {
    fn some(&mut self) -> Slot<'_> {
        self.insert(T::blank()).slot()
    }
}

/// The owners of one value.
macro_rules! owners {
    ($($owner:ident |$value:ident| $only:expr;)*) => {
        $(impl<T: Field> Field for $owner<T> {
            fn blank() -> Self {
                Self::new(T::blank())
            }

            fn slot(&mut self) -> Slot<'_> {
                let $value = self;
                $only.slot()
            }

            fn view(&self) -> View<'_> {
                (**self).view()
            }
        })*
    };
}

owners! {
    Box |value| (**value);
    Rc |value| Rc::get_mut(value).expect("a value that is read has one owner");
}

/// The collections of values.
macro_rules! collections {
    ($(
        [$($generic:tt)*] $type:ty: $slot:ident $view:ident,
        each |$all:ident, $each:ident| for $part:pat in $parts:ident { $name_of:expr, $item:ident },
        add |$items:ident, $key:ident, $value:ident| $add:expr $(, unless $has:ident)?;
    )*) => {
        $(
            impl<$($generic)*> Field for $type {
                fn blank() -> Self {
                    Self::default()
                }

                fn slot(&mut self) -> Slot<'_> {
                    Slot::$slot(self)
                }

                fn view(&self) -> View<'_> {
                    View::$view(self)
                }
            }

            impl<$($generic)*> Parts for $type {
                fn each(&self, $each: &mut Write<'_>) -> bool {
                    let $all = self;
                    for $part in $parts {
                        if !$each($name_of, $item.view()) {
                            return false;
                        }
                    }
                    true
                }
            }

            impl<$($generic)*> Items for $type {
                fn add(
                    &mut self,
                    $key: String,
                    _once: bool,
                    read: &mut Read<'_>,
                ) -> Result<bool, String> {
                    $(if _once && self.$has(&$key) {
                        return Err($key);
                    })?
                    let mut $value = T::blank();
                    let found = read(&$key, $value.slot());
                    if found {
                        let $items = self;
                        $add;
                    }
                    Ok(found)
                }
            }
        )*
    };
}

collections! {
    [T: Field] Vec<T>: List Array,
        each |items, write| for item in items { "", item },
        add |items, _key, item| items.push(item);
    [T: Field] BTreeMap<String, T>: Map Object,
        each |items, write| for (key, item) in items { key, item },
        add |items, key, item| items.insert(key, item), unless contains_key;
    [T: Field, S: BuildHasher + Default] HashMap<String, T, S>: Map Object,
        each |items, write| for (key, item) in items { key, item },
        add |items, key, item| items.insert(key, item), unless contains_key;
}

/// An array of two values, written in place.
impl Parts for [View<'_>; 2] {
    fn each(&self, write: &mut Write<'_>) -> bool {
        write("", self[0]) && write("", self[1])
    }
}

/// An object with one key, written in place.
impl Parts for (&str, View<'_>) {
    fn each(&self, write: &mut Write<'_>) -> bool {
        write(self.0, self.1)
    }
}

macro_rules! tuples {
    ($($length:literal: $($part:ident $at:tt)+;)*) => {
        $(
            impl<$($part: Field),+> Field for ($($part,)+) {
                fn blank() -> Self {
                    ($($part::blank(),)+)
                }

                fn slot(&mut self) -> Slot<'_> {
                    Slot::Record(self)
                }

                fn view(&self) -> View<'_> {
                    View::Array(self)
                }
            }

            impl<$($part: Field),+> Parts for ($($part,)+) {
                fn each(&self, write: &mut Write<'_>) -> bool {
                    $(write("", self.$at.view()))&&+
                }
            }

            impl<$($part: Field),+> Record for ($($part,)+) {
                fn shape(&self) -> &'static Shape {
                    const {
                        &Shape {
                            name: "tuple",
                            keys: &[],
                            fields: &[(true, Rule::Plain); $length],
                            open: false,
                            inline: false,
                        }
                    }
                }

                fn slot(&mut self, index: usize) -> Option<Slot<'_>> {
                    match index {
                        $($at => Some(self.$at.slot()),)+
                        _ => None,
                    }
                }
            }
        )*
    };
}

tuples! {
    2: A 0 B 1;
    3: A 0 B 1 C 2;
    5: A 0 B 1 C 2 D 3 E 4;
}
