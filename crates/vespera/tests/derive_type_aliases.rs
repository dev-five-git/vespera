//! `type` aliases beside a derive, read by a build.
//!
//! A derive reads off its file which names are imported and declared there. An item with
//! others inside is parsed for them with proc-macro2's fallback forced, and no token of that
//! parse may meet one of the compiler's: an alias in a function made every derive of its file
//! panic ("compiler/fallback mismatch"). The unit tests of the macros run on the fallback
//! alone and cannot tell. That this file compiles is the test.
#![deny(warnings)]
#![allow(dead_code)]

use vespera::Schema;

type Id = i64;
type Names = Vec<Name>;

#[derive(Schema)]
struct Name {
    text: String,
}

#[derive(Schema)]
struct User {
    id: Id,
    names: Names,
}

/// Aliases that take a lifetime. What each stands for is asserted at the top of the file, where
/// the names of their lifetimes mean nothing (E0261).
type Text<'a> = Borrowed<'a>;
type Texts<'a, T = Text<'a>> = (Vec<Text<'a>>, Option<T>);

#[derive(Schema)]
struct Borrowed<'a> {
    text: std::borrow::Cow<'a, str>,
}

#[derive(Schema)]
struct Page {
    title: Text<'static>,
    lines: Texts<'static>,
}

/// The lifetime of the item itself, through the same aliases.
#[derive(Schema)]
struct Excerpt<'a> {
    title: Text<'a>,
    lines: Texts<'a>,
}

/// Stands for the `Name` of the file, whatever has that name beside a derive.
type Shown = Name;

fn beside_another_type_of_its_name() -> usize {
    struct Name;
    #[derive(Schema)]
    struct Beside {
        shown: Shown,
    }
    size_of::<Name>()
}

fn in_a_function() -> usize {
    type Row = (Id, String);
    type Rows<T = Row> = Vec<T>;
    type Text<'a> = std::borrow::Cow<'a, str>;
    #[cfg(windows)]
    type Gated = u8;
    #[cfg_attr(windows, cfg(windows))]
    type Conditional = u8;
    #[cfg_attr(windows, cfg_attr(unix, cfg(test)))]
    struct Nested(u8);

    let rows: Rows = vec![(1, Text::from("a").into_owned())];
    rows.len()
}

const IN_A_CONSTANT: usize = {
    type Bytes = [u8; 3];
    size_of::<Bytes>()
};

trait Shape {
    fn area(&self) -> f64 {
        type Area = f64;
        Area::MAX
    }
}

impl Shape for Name {
    fn area(&self) -> f64 {
        type Area = f64;
        Area::MIN
    }
}

mod inner {
    pub fn in_a_module() -> u8 {
        type Small = u8;
        Small::MAX
    }
}

#[test]
fn an_alias_of_a_body_is_read_beside_a_derive() {
    type Tag = String;
    #[derive(Schema)]
    struct Local {
        tag: Tag,
        user: User,
    }

    let schema = vespera::schema!(User);
    let properties = schema.properties.expect("properties");
    assert_eq!(properties.len(), 2);
    assert_eq!((in_a_function(), IN_A_CONSTANT), (1, 3));
    assert_eq!(inner::in_a_module(), 255);
    assert!(size_of::<Local>() > 0);
}
