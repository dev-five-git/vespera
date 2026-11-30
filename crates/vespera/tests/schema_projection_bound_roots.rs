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
