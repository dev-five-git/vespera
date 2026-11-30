//! Projections of a type parameter whose bounds rustc accepts, and which the
//! `#[derive(Schema)]` must therefore accept too: two subtraits of `Iterator`
//! name one `Item` (`I: DoubleEndedIterator + ExactSizeIterator`), and a user
//! trait's associated type reached through a supertrait (`T: Base + Child` with
//! `Child: Base`). The instantiated DTO names the projection by a qualified path
//! (`<IntoIter<Entry> as ::core::iter::Iterator>::Item`, the root: a subtrait is
//! not a qualifier of its root's `Item`), which must compile.
#![deny(warnings)]

use std::iter::FusedIterator;

use serde::{Deserialize, Serialize};
use vespera::{Schema, schema_type};

#[derive(Clone, Serialize, Deserialize, Schema)]
pub struct Entry {
    pub id: u32,
}

#[derive(Clone, Schema)]
pub struct Page<I: DoubleEndedIterator + ExactSizeIterator> {
    pub next: I::Item,
}

schema_type!(NextPage from Page<std::vec::IntoIter<Entry>>);

#[derive(Clone, Schema)]
pub enum Pick<I: FusedIterator + ExactSizeIterator> {
    Item(I::Item),
    Empty,
}

pub trait Base {
    type Out;
}

pub trait Child: Base {}

pub struct Thing;

impl Base for Thing {
    type Out = u8;
}

impl Child for Thing {}

#[derive(Clone, Schema)]
pub struct Wrap<T: Base + Child> {
    pub x: T::Out,
}

#[test]
fn shared_iterator_root_projection_instantiates() {
    let page = NextPage {
        next: Entry { id: 7 },
    };
    assert_eq!(page.next.id, 7);
}

#[test]
fn enum_with_a_shared_root_projection_derives() {
    let item: Pick<std::vec::IntoIter<Entry>> = Pick::Item(Entry { id: 7 });
    let empty: Pick<std::vec::IntoIter<Entry>> = Pick::Empty;
    assert!(matches!((item, empty), (Pick::Item(_), Pick::Empty)));
}

#[test]
fn projection_through_a_user_supertrait_derives() {
    let wrap: Wrap<Thing> = Wrap { x: 3 };
    assert_eq!(wrap.x, 3);
}

// A projection written in qualified form (`<T as Base>::Out`) and a qualified
// projection of a std type (`<Vec<u8> as IntoIterator>::Item`) name a type the
// schema does not assert (the conversion documents them as any value), so the
// assertion must not reject the primitive they resolve to.
#[derive(Schema)]
pub struct QualifiedWrap<T: Base + Child> {
    pub x: <T as Base>::Out,
}

#[derive(Schema)]
pub struct QualifiedVec {
    pub x: <Vec<u8> as IntoIterator>::Item,
}

#[derive(Schema)]
pub struct BoundPage<I: DoubleEndedIterator<Item = u8>> {
    pub next: I::Item,
}

schema_type!(NextPageU8 from Page<std::vec::IntoIter<u8>>);
schema_type!(NextPageString from Page<std::vec::IntoIter<String>>);
schema_type!(WrapThing from QualifiedWrap<Thing>);
schema_type!(BoundPageU8 from BoundPage<std::vec::IntoIter<u8>>);

#[test]
fn primitive_resolutions_of_projections_instantiate() {
    let next: NextPageU8 = NextPageU8 { next: 7 };
    let string: NextPageString = NextPageString {
        next: "a".to_string(),
    };
    let wrap: WrapThing = WrapThing { x: 3 };
    let qualified = QualifiedVec { x: 5 };
    let bound = BoundPageU8 { next: 9 };
    assert_eq!(
        (next.next, string.next, wrap.x, qualified.x, bound.next),
        (7, "a".to_string(), 3, 5, 9)
    );
}
