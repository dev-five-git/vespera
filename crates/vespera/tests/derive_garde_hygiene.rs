//! The `garde::Validate` impl of `#[derive(Schema)]` in a crate that is not kind to it: names
//! in scope that a pattern or a method call would read, lints the crate forbids, no prelude,
//! deprecated fields, fields the crate reads nowhere. The impl reads every field through
//! `self`, spells every path and carries no lint attribute, so none of these reaches it (each
//! was a compile error or a warning).
#![cfg(feature = "validation")]
#![forbid(unused_variables, unused_mut, unused_parens)]
#![deny(warnings)]
// Every spelling of the attribute is meant; the lint is new in Rust 1.101.
#![allow(unknown_lints, clippy::deprecated_attributes_without_since)]

use vespera::__validation::garde::Validate;

/// The report of `value`, one `path: message` per line.
fn report<T: Validate<Context = ()>>(value: &T) -> String {
    value
        .validate()
        .map_or_else(|report| report.to_string(), |()| String::new())
}

/// Unit structs, constants and statics named like fields, as a glob of a query builder's
/// columns brings them into a module of models: a pattern `Self { name }` reads the struct.
mod columns {
    #[allow(non_camel_case_types)]
    mod dsl {
        pub struct id;
        pub struct name;
        pub struct age;
        pub struct tags;
    }

    use dsl::*;

    #[allow(non_upper_case_globals)]
    const ratio: u8 = 1;
    #[allow(non_upper_case_globals)]
    static total: u8 = 2;

    #[derive(vespera::Schema)]
    pub struct User {
        pub id: i64,
        #[schema(min_length = 1)]
        pub name: String,
        #[schema(minimum = 18)]
        pub age: Option<u8>,
        #[schema(max_items = 1)]
        pub tags: Vec<String>,
        #[schema(maximum = 0.5)]
        pub ratio: f32,
        #[schema(maximum = 1)]
        pub total: u8,
    }

    /// The items the fields are named like, used.
    pub fn columns() -> (id, name, age, tags, u8) {
        (id, name, age, tags, ratio + total)
    }
}

#[test]
fn fields_named_like_items_in_scope_are_validated() {
    assert_eq!(columns::columns().4, 3);
    assert_eq!(report(&user(1, "a")), "");
    let refused = columns::User {
        age: Some(17),
        tags: vec![String::new(); 2],
        ratio: 0.75,
        total: 2,
        ..user(1, "")
    };
    assert_eq!(
        report(&refused),
        "name: length is lower than 1\nage: lower than 18\ntags: length is greater than 1\nratio: greater than 0.5\ntotal: greater than 1\n"
    );
}

fn user(id: i64, name: &str) -> columns::User {
    columns::User {
        id,
        name: name.to_owned(),
        age: None,
        tags: Vec::new(),
        ratio: 0.5,
        total: 1,
    }
}

/// Fields called like the impl's own parameters and like the names it once bound.
#[allow(clippy::option_option)]
#[derive(vespera::Schema)]
struct Named {
    #[schema(min_length = 1)]
    __garde_path: String,
    #[schema(min_length = 1)]
    __garde_report: Option<String>,
    #[schema(min_length = 1, pattern = "^a")]
    __garde_value: String,
    #[schema(minimum = 1)]
    __garde_user_ctx: u8,
    #[schema(minimum = 0.5)]
    r#type: Option<Option<f64>>,
}

#[test]
fn fields_named_like_the_parameters_are_validated() {
    let value = Named {
        __garde_path: String::new(),
        __garde_report: Some(String::new()),
        __garde_value: "b".to_owned(),
        __garde_user_ctx: 0,
        r#type: Some(Some(f64::NAN)),
    };
    assert_eq!(
        report(&value),
        "__garde_path: length is lower than 1\n__garde_report: length is lower than 1\n__garde_value: does not match pattern /^a/\n__garde_user_ctx: lower than 1\ntype: not a finite number\n"
    );
}

/// No prelude: `f64::from` is not a function there, `Some` no pattern.
mod bare {
    #![no_implicit_prelude]

    type Ratio = f32;

    #[derive(::vespera::Schema)]
    pub struct Bounds {
        #[schema(minimum = 16777217)]
        pub narrow: f32,
        #[schema(minimum = 0.25, maximum = 2.5)]
        pub wide: ::std::option::Option<f64>,
        #[schema(maximum = 0.5, value_type = f32)]
        pub ratio: Ratio,
        #[schema(min_length = 1, format = "ip")]
        pub address: ::std::string::String,
        #[schema(dive, min_items = 1)]
        pub inner: ::std::vec::Vec<Inner>,
    }

    #[derive(::vespera::Schema)]
    #[serde(transparent)]
    pub struct Inner {
        #[schema(max_length = 1)]
        pub value: ::std::string::String,
    }
}

#[test]
fn a_module_without_a_prelude_validates() {
    let inner = |value: &str| bare::Inner {
        value: value.to_owned(),
    };
    let value = bare::Bounds {
        narrow: 16_777_216.0,
        wide: Some(2.75),
        ratio: 0.75,
        address: "here".to_owned(),
        inner: vec![inner("a"), inner("ab")],
    };
    assert_eq!(
        report(&value),
        "narrow: lower than 16777218\nwide: greater than 2.5\nratio: greater than 0.5\naddress: not a valid IP address\ninner[1]: length is greater than 1\n"
    );
}

/// A deprecated field keeps its rule, and the impl's use of it is not the user's.
#[derive(vespera::Schema)]
struct Outdated {
    #[deprecated]
    #[schema(min_length = 1)]
    old: String,
    #[schema(min_length = 1)]
    new: String,
}

#[test]
fn a_deprecated_field_is_validated_without_a_warning() {
    #[allow(deprecated)]
    let value = Outdated {
        old: String::new(),
        new: "a".to_owned(),
    };
    assert_eq!(value.new, "a");
    assert_eq!(report(&value), "old: length is lower than 1\n");
}

/// Only the impl reads these fields: a rule on one is no reason for a `dead_code` warning
/// about the others. None of a derive's other impls counts as a read.
#[derive(Debug, Clone, vespera::Schema)]
struct Ignored {
    #[schema(min_length = 1)]
    name: String,
    note: Option<String>,
    #[deprecated]
    old: Vec<u8>,
    #[schema(unique_items)]
    tags: Vec<String>,
    #[serde(skip)]
    #[schema(minimum = 1)]
    cache: u8,
}

/// Every rule is on a field serde skips: the impl has no check, and reads the fields.
#[derive(Debug, Clone, vespera::Schema)]
struct IgnoredWhole {
    note: Option<String>,
    #[serde(skip)]
    #[schema(minimum = 1)]
    cache: u8,
}

#[test]
fn a_field_without_a_check_is_no_dead_code() {
    #[allow(deprecated)]
    let ignored = Ignored {
        name: String::new(),
        note: None,
        old: Vec::new(),
        tags: Vec::new(),
        cache: 0,
    };
    let whole = IgnoredWhole {
        note: None,
        cache: 0,
    };
    assert_eq!(report(&ignored), "name: length is lower than 1\n");
    assert_eq!(report(&whole), "");
}

/// Deprecated types, and types whose fields name one with the lint allowed: the items of the
/// derive name both again, which is no use of the user's.
mod outdated {
    /// Read by old clients.
    #[deprecated(note = "use `Current`")]
    #[allow(clippy::use_self)] // the name again, not `Self`
    #[derive(vespera::Schema)]
    pub struct Old {
        #[schema(min_length = 1)]
        pub name: String,
        pub parent: Option<Box<Old>>,
    }

    #[deprecated]
    #[derive(vespera::Schema)]
    pub struct OldPage<T: Clone>
    where
        T: Send,
    {
        pub items: Vec<T>,
    }

    #[deprecated = "use `Current`"]
    #[derive(vespera::Schema)]
    pub enum OldKind {
        A,
        B,
    }

    #[derive(vespera::Schema)]
    pub struct OnTheField {
        #[allow(deprecated)]
        pub old: Old,
        #[expect(deprecated, reason = "read by old clients")]
        pub kind: OldKind,
    }

    #[allow(deprecated)]
    #[derive(vespera::Schema)]
    pub struct OnTheType {
        pub old: Vec<Old>,
        pub kind: Option<OldKind>,
    }

    /// The function the derive writes for the rule takes the field's type.
    #[derive(vespera::Schema, garde::Validate)]
    pub struct Ruled {
        #[allow(deprecated)]
        #[garde(custom(known))]
        pub kind: OldKind,
    }

    #[allow(deprecated)]
    fn known<C>(kind: &OldKind, _: &C) -> garde::Result {
        match kind {
            OldKind::A => Ok(()),
            OldKind::B => Err(garde::Error::new("B is gone")),
        }
    }
}

#[test]
#[allow(deprecated)]
fn deprecated_types_are_documented_and_validated_without_a_warning() {
    let old = |name: &str, parent| outdated::Old {
        name: name.to_owned(),
        parent,
    };
    let page = outdated::OldPage { items: vec![1, 2] };
    let field = outdated::OnTheField {
        old: old("", Some(Box::new(old("a", None)))),
        kind: outdated::OldKind::A,
    };
    let on_type = outdated::OnTheType {
        old: vec![field.old],
        kind: Some(field.kind),
    };
    assert_eq!(page.items.len(), 2);
    assert!(on_type.old[0].parent.is_some());
    assert_eq!(report(&on_type.old[0]), "name: length is lower than 1\n");
    let ruled = |kind| report(&outdated::Ruled { kind });
    assert_eq!(on_type.kind.map(ruled).as_deref(), Some(""));
    assert_eq!(ruled(outdated::OldKind::B), "kind: B is gone\n");
}
