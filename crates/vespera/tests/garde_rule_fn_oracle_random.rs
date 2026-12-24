//! Differential oracle of the rules `schema_type!` carries: every case is a source struct with
//! `#[garde(..)]` rules of all kinds and a chain of types generated from it (`pick`, `omit`,
//! `partial`, `rename`, in other modules, of generated types). For the same random values a
//! generated type reports what its source reports for the fields it keeps: the same paths,
//! under the new names, and the same messages. The cases are a random slice (kinds of rules,
//! how the source module names what they call, field types, options of the generated types)
//! taken from a fixed seed.
#![cfg(feature = "validation")]
#![allow(clippy::all, clippy::pedantic, clippy::nursery, unused)]

use garde::Validate;

/// splitmix64: the values are the same on every run.
pub struct Rng(u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).unwrap()
    }
    pub fn text(&mut self) -> String {
        const POOL: [&str; 12] = [
            "",
            "a",
            "ab",
            "abc",
            "abcd",
            "abcdef",
            "a b",
            "é",
            "한글",
            "u@example.com",
            "x_1",
            "zzzzzzzzz",
        ];
        POOL[self.below(POOL.len())].to_owned()
    }
    pub fn small(&mut self) -> i64 {
        self.below(12) as i64 - 3
    }
    pub fn some<T>(&mut self, f: impl Fn(&mut Rng) -> T) -> Option<T> {
        (self.below(4) != 0).then(|| f(self))
    }
    pub fn many<T>(&mut self, f: impl Fn(&mut Rng) -> T) -> Vec<T> {
        (0..self.below(5)).map(|_| f(self)).collect()
    }
}

/// What the sources of the cases name: by a path, an import, a rename or a glob.
pub mod checks {
    pub const LOW: usize = 1;
    pub const HIGH: usize = 4;
    pub const PREFIX: &str = "a";
    pub static PART: &str = "b";

    pub struct Limits {
        pub most: usize,
    }

    impl Limits {
        pub const WIDE: usize = 6;
        pub fn holds(value: &String, limits: &Limits) -> garde::Result {
            refuse(value.len() > limits.most, "more than the limits")
        }
    }

    pub fn refuse(refused: bool, message: &str) -> garde::Result {
        if refused {
            Err(garde::Error::new(message))
        } else {
            Ok(())
        }
    }
    pub fn short<C: ?Sized>(value: &str, _: &C) -> garde::Result {
        refuse(value.len() > HIGH, "not short")
    }
    pub fn at_most<C: ?Sized>(most: usize) -> impl Fn(&String, &C) -> garde::Result {
        move |value, _| refuse(value.len() > most, "more than at most")
    }
    pub fn even<C: ?Sized>(value: &i64, _: &C) -> garde::Result {
        refuse(value % 2 != 0, "not even")
    }
}

/// The `path: message` lines of a report, sorted.
fn lines<T: Validate>(value: &T, context: &T::Context) -> Vec<(String, String)> {
    let report = value.validate_with(context).err();
    let mut lines: Vec<(String, String)> = report
        .iter()
        .flat_map(|report| {
            report
                .iter()
                .map(|(path, error)| (path.to_string(), error.to_string()))
        })
        .collect();
    lines.sort();
    lines
}

/// What a generated type reports when its source reports `lines`: `kept` holds a name of the
/// source and its new name per field that has a value.
fn carried(lines: &[(String, String)], kept: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut carried: Vec<(String, String)> = lines
        .iter()
        .filter_map(|(path, message)| {
            let end = path.find(['.', '[']).unwrap_or(path.len());
            let (_, name) = kept.iter().find(|(old, _)| *old == &path[..end])?;
            let message = match message
                .strip_prefix("does not match ")
                .and_then(|rest| rest.strip_suffix(" field"))
            {
                Some(peer) => format!(
                    "does not match {} field",
                    kept.iter().find(|(old, _)| *old == peer)?.1
                ),
                None => message.clone(),
            };
            Some((format!("{name}{}", &path[end..]), message))
        })
        .collect();
    carried.sort();
    carried
}

/// Runs `case` on random values, some of which its source must refuse.
fn agree(name: &str, seed: u64, case: impl Fn(&mut Rng) -> bool) {
    let mut r = Rng(seed);
    let refused = (0..ROUNDS).filter(|_| !case(&mut r)).count();
    assert!(refused > 0, "{name}: every value passes");
}

const ROUNDS: usize = 100;

mod c0 {
    use super::{Rng, agree, carried, lines};
    pub mod src {
        use crate::Rng;
        use crate::checks::*;
        const OWN: usize = 3;
        type Text = String;
        macro_rules! refuse_if {
            ($refused:expr, $message:expr) => {
                if $refused {
                    return Err(garde::Error::new($message));
                }
            };
        }
        struct Own;
        impl Own {
            const MOST: usize = 5;
            fn check(value: &String, _: &Limits) -> garde::Result {
                refuse(value.starts_with('x'), "an x")
            }
        }
        fn own(value: &String, _: &Limits) -> garde::Result {
            refuse(value.len() == OWN, "own length")
        }
        fn positive(value: &i64, _: &Limits) -> garde::Result {
            refuse(*value <= 0, "not positive")
        }
        #[derive(Clone, serde::Serialize, serde::Deserialize, vespera::Schema, garde::Validate)]
        #[garde(context(Limits as limits))]
        pub struct N0 {
            #[garde(length(max = 2))]
            pub inner: String,
            #[garde(custom(positive))]
            pub level: i64,
        }
        pub fn nested(r: &mut Rng) -> N0 {
            N0 {
                inner: r.text(),
                level: r.small(),
            }
        }
        #[derive(Clone, serde::Serialize, serde::Deserialize, vespera::Schema, garde::Validate)]
        #[garde(context(Limits as limits))]
        #[garde(allow_unvalidated)]
        pub struct S0 {
            #[garde(email)]
            pub tags: String,
            #[garde(inner(inner(range(min = 0))))]
            pub(crate) title: Vec<Option<i64>>,
            #[garde(dive)]
            pub(crate) x1: Option<N0>,
            #[cfg_attr(all(), garde(length(chars, min = LOW, max = HIGH)))]
            pub user_id: Option<String>,
            #[garde(if(cond = LOW > 0, length(bytes, min = LOW, max = HIGH)))]
            pub count: String,
            #[garde(length(max = Limits::WIDE))]
            pub password: String,
            #[garde(matches(password))]
            pub confirm: String,
            pub free: u8,
        }
        pub fn make(r: &mut Rng) -> S0 {
            let tags = r.text();
            let title = r.many(|r| r.some(|r| r.small()));
            let x1 = r.some(nested);
            let user_id = r.some(|r| r.text());
            let count = r.text();
            let password = r.text();
            let confirm = if r.below(2) == 0 {
                password.clone()
            } else {
                r.text()
            };
            let free = 0;
            S0 {
                tags,
                title,
                x1,
                user_id,
                count,
                password,
                confirm,
                free,
            }
        }
    }
    vespera::schema_type!(D0x1 from crate::c0::src::S0, rename = [("user_id", "new_user_id")], partial = ["tags", "title", "count"]);
    pub mod dto {
        use crate::c0::D0x1;
        vespera::schema_type!(D0x2 from D0x1, partial = ["new_user_id"], name = "Case0D0x2");
    }
    #[test]
    fn agrees() {
        let context = crate::checks::Limits { most: 4 };
        agree("c0", 0, |r| {
            let source = src::make(r);
            let expected = lines(&source, &context);
            let mut d1: D0x1 = source.clone().into();
            if r.below(4) == 0 {
                d1.tags = None;
            }
            if r.below(4) == 0 {
                d1.title = None;
            }
            if r.below(4) == 0 {
                d1.count = None;
            }
            let mut kept = vec![
                ("x1", "x1"),
                ("user_id", "new_user_id"),
                ("password", "password"),
                ("confirm", "confirm"),
                ("free", "free"),
            ];
            if d1.tags.is_some() {
                kept.extend([("tags", "tags")]);
            }
            if d1.title.is_some() {
                kept.extend([("title", "title")]);
            }
            if d1.count.is_some() {
                kept.extend([("count", "count")]);
            }
            assert_eq!(lines(&d1, &context), carried(&expected, &kept), "c0 D0x1");
            let d2: dto::D0x2 = d1.clone().into();
            let mut kept = vec![
                ("x1", "x1"),
                ("user_id", "new_user_id"),
                ("password", "password"),
                ("confirm", "confirm"),
                ("free", "free"),
            ];
            if d2.tags.is_some() {
                kept.extend([("tags", "tags")]);
            }
            if d2.title.is_some() {
                kept.extend([("title", "title")]);
            }
            if d2.count.is_some() {
                kept.extend([("count", "count")]);
            }
            assert_eq!(lines(&d2, &context), carried(&expected, &kept), "c0 D0x2");
            expected.is_empty()
        });
    }
}

mod c1 {
    use super::{Rng, agree, carried, lines};
    pub mod src {
        use crate::Rng;
        use crate::checks::*;
        const OWN: usize = 3;
        type Text = String;
        macro_rules! refuse_if {
            ($refused:expr, $message:expr) => {
                if $refused {
                    return Err(garde::Error::new($message));
                }
            };
        }
        struct Own;
        impl Own {
            const MOST: usize = 5;
            fn check(value: &String, _: &Limits) -> garde::Result {
                refuse(value.starts_with('x'), "an x")
            }
        }
        fn own(value: &String, _: &Limits) -> garde::Result {
            refuse(value.len() == OWN, "own length")
        }
        fn positive(value: &i64, _: &Limits) -> garde::Result {
            refuse(*value <= 0, "not positive")
        }
        #[derive(Clone, serde::Serialize, serde::Deserialize, vespera::Schema, garde::Validate)]
        #[garde(context(Limits))]
        pub struct N1 {
            #[garde(length(max = 2))]
            pub inner: String,
            #[garde(custom(positive))]
            pub level: i64,
        }
        pub fn nested(r: &mut Rng) -> N1 {
            N1 {
                inner: r.text(),
                level: r.small(),
            }
        }
        #[derive(Clone, serde::Serialize, serde::Deserialize, vespera::Schema, garde::Validate)]
        #[garde(context(Limits))]
        #[garde(allow_unvalidated)]
        pub struct S1 {
            #[garde(suffix("b"), rename("renamed"))]
            pub title: String,
            #[garde(inner(email))]
            pub context: [String; 2],
            #[garde(alphanumeric)]
            pub r#type: String,
            #[garde(alphanumeric)]
            #[garde(custom(own))]
            pub count: String,
            #[garde(custom(Own::check))]
            pub(crate) user_id: String,
            #[garde(dive)]
            #[garde(length(max = 3))]
            pub(crate) value: Vec<N1>,
            pub free: u8,
        }
        pub fn make(r: &mut Rng) -> S1 {
            let title = r.text();
            let context = [r.text(), r.text()];
            let r#type = r.text();
            let count = r.text();
            let user_id = r.text();
            let value = r.many(nested);
            let free = 0;
            S1 {
                title,
                context,
                r#type,
                count,
                user_id,
                value,
                free,
            }
        }
    }
    pub mod dto {
        vespera::schema_type!(D1x1 from crate::c1::src::S1, pick = ["context", "user_id"]);
    }
    #[test]
    fn agrees() {
        let context = crate::checks::Limits { most: 4 };
        agree("c1", 1, |r| {
            let source = src::make(r);
            let expected = lines(&source, &context);
            let d1: dto::D1x1 = source.clone().into();
            let mut kept = vec![("context", "context"), ("user_id", "user_id")];
            assert_eq!(lines(&d1, &context), carried(&expected, &kept), "c1 D1x1");
            expected.is_empty()
        });
    }
}

mod c2 {
    use super::{Rng, agree, carried, lines};
    pub mod src {
        use crate::Rng;
        use crate::checks as k;
        const OWN: usize = 3;
        type Text = String;
        macro_rules! refuse_if {
            ($refused:expr, $message:expr) => {
                if $refused {
                    return Err(garde::Error::new($message));
                }
            };
        }
        struct Own;
        impl Own {
            const MOST: usize = 5;
            fn check(value: &String, _: &k::Limits) -> garde::Result {
                k::refuse(value.starts_with('x'), "an x")
            }
        }
        fn own(value: &String, _: &k::Limits) -> garde::Result {
            k::refuse(value.len() == OWN, "own length")
        }
        fn positive(value: &i64, _: &k::Limits) -> garde::Result {
            k::refuse(*value <= 0, "not positive")
        }
        #[derive(Clone, serde::Serialize, serde::Deserialize, vespera::Schema, garde::Validate)]
        #[garde(context(k::Limits))]
        pub struct S2 {
            #[garde(required)]
            pub result: Option<String>,
            #[garde(custom(|value: &i64, _: &k::Limits| k::refuse(*value > k::HIGH as i64, "too much")))]
            pub(crate) r#type: i64,
            #[garde(custom(k::even))]
            pub x1: i64,
            #[garde(ascii)]
            pub(crate) count: String,
            #[garde(custom(|value: &String, limits: &k::Limits| k::refuse(value.len() >= limits.most, "at the limits")))]
            pub context: String,
            #[garde(inner(custom(k::even)))]
            pub title: Option<i64>,
            #[garde(skip)]
            pub free: u8,
        }
        pub fn make(r: &mut Rng) -> S2 {
            let result = r.some(|r| r.text());
            let r#type = r.small();
            let x1 = r.small();
            let count = r.text();
            let context = r.text();
            let title = r.some(|r| r.small());
            let free = 0;
            S2 {
                result,
                r#type,
                x1,
                count,
                context,
                title,
                free,
            }
        }
    }
    pub mod dto_d2x1 {
        vespera::schema_type!(D2x1 from crate::c2::src::S2, rename = [("type", "new_type")], partial = ["result", "x1", "count", "title"]);
    }
    pub mod dto_d2x2 {
        vespera::schema_type!(D2x2 from super::dto_d2x1::D2x1, rename = [("count", "new_count")], name = "Case2D2x2");
    }
    #[test]
    fn agrees() {
        let context = crate::checks::Limits { most: 4 };
        agree("c2", 2, |r| {
            let source = src::make(r);
            let expected = lines(&source, &context);
            let mut d1: dto_d2x1::D2x1 = source.clone().into();
            if r.below(4) == 0 {
                d1.x1 = None;
            }
            if r.below(4) == 0 {
                d1.count = None;
            }
            let mut kept = vec![
                ("result", "result"),
                ("r#type", "new_type"),
                ("type", "new_type"),
                ("context", "context"),
                ("title", "title"),
                ("free", "free"),
            ];
            if d1.x1.is_some() {
                kept.extend([("x1", "x1")]);
            }
            if d1.count.is_some() {
                kept.extend([("count", "count")]);
            }
            assert_eq!(lines(&d1, &context), carried(&expected, &kept), "c2 D2x1");
            let d2: dto_d2x2::D2x2 = d1.clone().into();
            let mut kept = vec![
                ("result", "result"),
                ("r#type", "new_type"),
                ("type", "new_type"),
                ("context", "context"),
                ("title", "title"),
                ("free", "free"),
            ];
            if d2.x1.is_some() {
                kept.extend([("x1", "x1")]);
            }
            if d2.new_count.is_some() {
                kept.extend([("count", "new_count")]);
            }
            assert_eq!(lines(&d2, &context), carried(&expected, &kept), "c2 D2x2");
            expected.is_empty()
        });
    }
}

mod c3 {
    use super::{Rng, agree, carried, lines};
    pub mod src {
        use crate::Rng;
        use crate::checks;
        const OWN: usize = 3;
        type Text = String;
        macro_rules! refuse_if {
            ($refused:expr, $message:expr) => {
                if $refused {
                    return Err(garde::Error::new($message));
                }
            };
        }
        struct Own;
        impl Own {
            const MOST: usize = 5;
            fn check(value: &String, _: &checks::Limits) -> garde::Result {
                checks::refuse(value.starts_with('x'), "an x")
            }
        }
        fn own(value: &String, _: &checks::Limits) -> garde::Result {
            checks::refuse(value.len() == OWN, "own length")
        }
        fn positive(value: &i64, _: &checks::Limits) -> garde::Result {
            checks::refuse(*value <= 0, "not positive")
        }
        #[derive(Clone, serde::Serialize, serde::Deserialize, vespera::Schema, garde::Validate)]
        #[garde(context(checks::Limits))]
        pub struct N3 {
            #[garde(length(max = 2))]
            pub inner: String,
            #[garde(custom(positive))]
            pub level: i64,
        }
        pub fn nested(r: &mut Rng) -> N3 {
            N3 {
                inner: r.text(),
                level: r.small(),
            }
        }
        #[derive(Clone, serde::Serialize, serde::Deserialize, vespera::Schema, garde::Validate)]
        #[garde(context(checks::Limits))]
        pub struct S3 {
            #[garde(if(cond = checks::LOW > 0, length(max = checks::LOW), inner(custom(|value: &Text, _: &checks::Limits| { refuse_if!(value.contains('z'), "a z"); Ok(()) }))))]
            pub r#type: Vec<String>,
            #[garde(pattern("^[a-z ]*$"))]
            pub note: String,
            #[garde(if(cond = checks::LOW > 0, custom(self::own)))]
            pub user_id: String,
            #[garde(inner(custom(self::own)))]
            pub name: [String; 2],
            #[garde(dive)]
            pub title: Box<N3>,
            #[garde(inner(alphanumeric, ascii))]
            pub(crate) value: [String; 2],
            #[garde(skip)]
            pub free: u8,
        }
        pub fn make(r: &mut Rng) -> S3 {
            let r#type = r.many(|r| r.text());
            let note = r.text();
            let user_id = r.text();
            let name = [r.text(), r.text()];
            let title = Box::new(nested(r));
            let value = [r.text(), r.text()];
            let free = 0;
            S3 {
                r#type,
                note,
                user_id,
                name,
                title,
                value,
                free,
            }
        }
    }
    pub mod dto_d3x1 {
        vespera::schema_type!(D3x1 from super::src::S3, rename = [("title", "new_title")]);
    }
    vespera::schema_type!(D3x2 from crate::c3::dto_d3x1::D3x1, omit = ["free"], partial = ["type", "name", "value"]);
    pub mod dto {
        use crate::c3::D3x2;
        vespera::schema_type!(D3x3 from D3x2, partial, name = "Case3D3x3");
    }
    #[test]
    fn agrees() {
        let context = crate::checks::Limits { most: 4 };
        agree("c3", 3, |r| {
            let source = src::make(r);
            let expected = lines(&source, &context);
            let d1: dto_d3x1::D3x1 = source.clone().into();
            let mut kept = vec![
                ("r#type", "r#type"),
                ("type", "type"),
                ("note", "note"),
                ("user_id", "user_id"),
                ("name", "name"),
                ("title", "new_title"),
                ("value", "value"),
                ("free", "free"),
            ];
            assert_eq!(lines(&d1, &context), carried(&expected, &kept), "c3 D3x1");
            let mut d2: D3x2 = d1.clone().into();
            if r.below(4) == 0 {
                d2.r#type = None;
            }
            if r.below(4) == 0 {
                d2.name = None;
            }
            if r.below(4) == 0 {
                d2.value = None;
            }
            let mut kept = vec![
                ("note", "note"),
                ("user_id", "user_id"),
                ("title", "new_title"),
            ];
            if d2.r#type.is_some() {
                kept.extend([("r#type", "r#type"), ("type", "type")]);
            }
            if d2.name.is_some() {
                kept.extend([("name", "name")]);
            }
            if d2.value.is_some() {
                kept.extend([("value", "value")]);
            }
            assert_eq!(lines(&d2, &context), carried(&expected, &kept), "c3 D3x2");
            let mut d3: dto::D3x3 = d2.clone().into();
            if r.below(4) == 0 {
                d3.note = None;
            }
            if r.below(4) == 0 {
                d3.user_id = None;
            }
            if r.below(4) == 0 {
                d3.new_title = None;
            }
            let mut kept = vec![];
            if d3.r#type.is_some() {
                kept.extend([("r#type", "r#type"), ("type", "type")]);
            }
            if d3.note.is_some() {
                kept.extend([("note", "note")]);
            }
            if d3.user_id.is_some() {
                kept.extend([("user_id", "user_id")]);
            }
            if d3.name.is_some() {
                kept.extend([("name", "name")]);
            }
            if d3.new_title.is_some() {
                kept.extend([("title", "new_title")]);
            }
            if d3.value.is_some() {
                kept.extend([("value", "value")]);
            }
            assert_eq!(lines(&d3, &context), carried(&expected, &kept), "c3 D3x3");
            expected.is_empty()
        });
    }
}

mod c4 {
    use super::{Rng, agree, carried, lines};
    mod src {
        use crate::Rng;
        use crate::checks::{HIGH, LOW, Limits, PART, PREFIX, at_most, even, refuse, short};
        const OWN: usize = 3;
        type Text = String;
        macro_rules! refuse_if {
            ($refused:expr, $message:expr) => {
                if $refused {
                    return Err(garde::Error::new($message));
                }
            };
        }
        struct Own;
        impl Own {
            const MOST: usize = 5;
            fn check(value: &String, _: &Limits) -> garde::Result {
                refuse(value.starts_with('x'), "an x")
            }
        }
        fn own(value: &String, _: &Limits) -> garde::Result {
            refuse(value.len() == OWN, "own length")
        }
        fn positive(value: &i64, _: &Limits) -> garde::Result {
            refuse(*value <= 0, "not positive")
        }
        #[derive(Clone, serde::Serialize, serde::Deserialize, vespera::Schema, garde::Validate)]
        #[garde(context(Limits))]
        pub struct N4 {
            #[garde(length(max = 2))]
            pub inner: String,
            #[garde(custom(positive))]
            pub level: i64,
        }
        pub fn nested(r: &mut Rng) -> N4 {
            N4 {
                inner: r.text(),
                level: r.small(),
            }
        }
        #[derive(Clone, serde::Serialize, serde::Deserialize, vespera::Schema, garde::Validate)]
        #[garde(context(Limits))]
        pub struct S4 {
            #[garde(required, rename("renamed"))]
            pub value: Option<i64>,
            #[garde(custom(at_most(Limits::WIDE)))]
            #[garde(email)]
            pub x1: String,
            #[garde(prefix("a"))]
            pub(crate) tags: String,
            #[garde(required)]
            pub context: Option<String>,
            #[garde(dive)]
            pub title: std::collections::BTreeMap<String, N4>,
            #[garde(skip)]
            pub flag: bool,
            #[garde(if(cond = self.flag, length(bytes, min = LOW, max = 3)))]
            pub flagged: String,
            #[garde(skip)]
            pub free: u8,
        }
        pub fn make(r: &mut Rng) -> S4 {
            let value = r.some(|r| r.small());
            let x1 = r.text();
            let tags = r.text();
            let context = r.some(|r| r.text());
            let title = r.many(|r| (r.text(), nested(r))).into_iter().collect();
            let flag = r.below(2) == 0;
            let flagged = r.text();
            let free = 0;
            S4 {
                value,
                x1,
                tags,
                context,
                title,
                flag,
                flagged,
                free,
            }
        }
    }
    pub mod dto {
        vespera::schema_type!(D4x1 from crate::c4::src::S4, omit = ["title"], partial = ["x1", "tags", "context"]);
    }
    vespera::schema_type!(D4x2 from crate::c4::dto::D4x1, rename = [("value", "new_value")], partial = ["context"]);
    #[test]
    fn agrees() {
        let context = crate::checks::Limits { most: 4 };
        agree("c4", 4, |r| {
            let source = src::make(r);
            let expected = lines(&source, &context);
            let mut d1: dto::D4x1 = source.clone().into();
            if r.below(4) == 0 {
                d1.x1 = None;
            }
            if r.below(4) == 0 {
                d1.tags = None;
            }
            let mut kept = vec![
                ("value", "value"),
                ("context", "context"),
                ("flag", "flag"),
                ("flagged", "flagged"),
                ("free", "free"),
            ];
            if d1.x1.is_some() {
                kept.extend([("x1", "x1")]);
            }
            if d1.tags.is_some() {
                kept.extend([("tags", "tags")]);
            }
            assert_eq!(lines(&d1, &context), carried(&expected, &kept), "c4 D4x1");
            let d2: D4x2 = d1.clone().into();
            let mut kept = vec![
                ("value", "new_value"),
                ("context", "context"),
                ("flag", "flag"),
                ("flagged", "flagged"),
                ("free", "free"),
            ];
            if d2.x1.is_some() {
                kept.extend([("x1", "x1")]);
            }
            if d2.tags.is_some() {
                kept.extend([("tags", "tags")]);
            }
            assert_eq!(lines(&d2, &context), carried(&expected, &kept), "c4 D4x2");
            expected.is_empty()
        });
    }
}

mod c5 {
    use super::{Rng, agree, carried, lines};
    pub mod src {
        use crate::Rng;
        use crate::checks::{HIGH, LOW, Limits, PART, PREFIX, at_most, even, refuse, short};
        const OWN: usize = 3;
        type Text = String;
        macro_rules! refuse_if {
            ($refused:expr, $message:expr) => {
                if $refused {
                    return Err(garde::Error::new($message));
                }
            };
        }
        struct Own;
        impl Own {
            const MOST: usize = 5;
            fn check(value: &String, _: &Limits) -> garde::Result {
                refuse(value.starts_with('x'), "an x")
            }
        }
        fn own(value: &String, _: &Limits) -> garde::Result {
            refuse(value.len() == OWN, "own length")
        }
        fn positive(value: &i64, _: &Limits) -> garde::Result {
            refuse(*value <= 0, "not positive")
        }
        #[derive(Clone, serde::Serialize, serde::Deserialize, vespera::Schema, garde::Validate)]
        #[garde(context(Limits))]
        pub struct N5 {
            #[garde(length(max = 2))]
            pub inner: String,
            #[garde(custom(positive))]
            pub level: i64,
        }
        pub fn nested(r: &mut Rng) -> N5 {
            N5 {
                inner: r.text(),
                level: r.small(),
            }
        }
        #[derive(Clone, serde::Serialize, serde::Deserialize, vespera::Schema, garde::Validate)]
        #[garde(context(Limits))]
        pub struct S5 {
            #[cfg_attr(all(), garde(custom(short)))]
            pub(crate) note: String,
            #[garde(custom(|value, context| own(value, context)))]
            #[garde(email)]
            pub value: String,
            #[garde(dive)]
            pub(crate) name: N5,
            #[garde(dive)]
            pub title: std::collections::BTreeMap<String, N5>,
            #[garde(skip)]
            pub free: u8,
        }
        pub fn make(r: &mut Rng) -> S5 {
            let note = r.text();
            let value = r.text();
            let name = nested(r);
            let title = r.many(|r| (r.text(), nested(r))).into_iter().collect();
            let free = 0;
            S5 {
                note,
                value,
                name,
                title,
                free,
            }
        }
    }
    pub mod dto {
        vespera::schema_type!(D5x1 from super::src::S5, name = "Case5D5x1");
        vespera::schema_type!(D5x2 from D5x1, omit = ["value", "name", "free"], rename = [("note", "new_note")]);
    }
    #[test]
    fn agrees() {
        let context = crate::checks::Limits { most: 4 };
        agree("c5", 5, |r| {
            let source = src::make(r);
            let expected = lines(&source, &context);
            let d1: dto::D5x1 = source.clone().into();
            let mut kept = vec![
                ("note", "note"),
                ("value", "value"),
                ("name", "name"),
                ("title", "title"),
                ("free", "free"),
            ];
            assert_eq!(lines(&d1, &context), carried(&expected, &kept), "c5 D5x1");
            let d2: dto::D5x2 = d1.clone().into();
            let mut kept = vec![("note", "new_note"), ("title", "title")];
            assert_eq!(lines(&d2, &context), carried(&expected, &kept), "c5 D5x2");
            expected.is_empty()
        });
    }
}
