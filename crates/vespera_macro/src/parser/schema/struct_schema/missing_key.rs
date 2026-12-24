//! Which fields serde fills in when their key is missing (a sidecar of
//! `struct_schema`): the ones whose type it reads as an `Option`.

use std::{
    borrow::Borrow,
    collections::{HashMap, HashSet},
    hash::Hash,
};

use syn::ext::IdentExt;

use super::super::{
    item_memo::parse_item,
    serde_attrs::{SerdeKeys, SerdeSide, extract_field_codec},
    type_schema::{documented_ident, may_assign},
};
use super::{flatten::local_definition, single_emitted_field};
use crate::parser::type_groups::strip_type_groups;
use crate::schema_macro::type_utils::{first_generic_type_arg, is_option_type};

/// How many documented types [`reads_missing_as_none`] looks through (a bound
/// for `#[serde(transparent)] struct S(Box<S>)`).
const MAX_STEPS: usize = 8;

/// Whether serde reads a missing `ty` (an absent key of a field, the absent
/// content of a newtype variant) as `None`. serde's `missing_field` hands the
/// type a deserializer that answers an `Option` with `None` and any other type
/// with the "missing field" error, and the std wrappers hand it on, so an
/// `Option` counts behind them at any depth (`Box<Mutex<Option<T>>>`).
/// `documented` tells whether a path names a documented type: a user's own
/// `Cell<T>` is read as the struct it is. `read_as` gives the type such a type
/// is read as, if it is another one ([`read_in_place`]).
///
/// Syntactic: only a written `Option<..>` (or a path ending in it) counts. A
/// type alias of `Option` (`type Nick = Option<String>`) is not resolved, so
/// its field stays listed as required although serde accepts it missing (a
/// documented limit, not a spec-accuracy promise). A `$t:ty` fragment or `(T)`
/// is the same `Option`, so it is looked through first.
pub(in crate::parser::schema) fn reads_missing_as_none(
    ty: &syn::Type,
    documented: &dyn Fn(&syn::Path) -> bool,
    read_as: &dyn Fn(&syn::Path) -> Option<syn::Type>,
) -> bool {
    reads(ty, documented, read_as, MAX_STEPS)
}

fn reads(
    ty: &syn::Type,
    documented: &dyn Fn(&syn::Path) -> bool,
    read_as: &dyn Fn(&syn::Path) -> Option<syn::Type>,
    steps: usize,
) -> bool {
    let ty = strip_type_groups(ty);
    if is_option_type(ty) {
        return true;
    }
    let syn::Type::Path(syn::TypePath { path, .. }) = ty else {
        return false;
    };
    let wrapped = path.segments.last().and_then(|segment| {
        first_generic_type_arg(segment).filter(|_| {
            matches!(
                segment.ident.unraw().to_string().as_str(),
                "Box" | "Arc" | "Rc" | "Cow" | "Cell" | "RefCell" | "Mutex" | "RwLock"
            ) && !documented(path)
        })
    });
    wrapped.map_or_else(
        || steps > 0 && read_as(path).is_some_and(|ty| reads(&ty, documented, read_as, steps - 1)),
        |inner| reads(inner, documented, read_as, steps),
    )
}

/// [`reads_missing_as_none`] of a type written in a stored definition.
pub(in crate::parser::schema) fn absent_is_none(
    ty: &syn::Type,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> bool {
    let documented = |path: &syn::Path| documented_ident(path, known_schemas);
    reads_missing_as_none(ty, &documented, &|path| {
        if !documented(path) {
            return None;
        }
        // Few definitions can be read as another type: only those are parsed.
        let definition = local_definition(path, struct_definitions).filter(|definition| {
            definition.contains("transparent")
                || may_assign(definition, "from")
                || may_assign(definition, "try_from")
        })?;
        match &*parse_item(definition)? {
            syn::Item::Struct(item) => {
                read_in_place(&SerdeKeys::of(&item.attrs), Some(&item.fields)).cloned()
            }
            syn::Item::Enum(item) => read_in_place(&SerdeKeys::of(&item.attrs), None).cloned(),
            _ => None,
        }
    })
}

/// The type serde hands its deserializer to in place of a container with the
/// serde `keys` and, for a struct, the `fields`: the `from` / `try_from` type,
/// or the field of a `#[serde(transparent)]` struct (unless a function reads
/// it). A plain newtype asks for its value (`deserialize_newtype_struct`), so
/// it is none.
pub(in crate::parser::schema) fn read_in_place<'a>(
    keys: &'a SerdeKeys,
    fields: Option<&'a syn::Fields>,
) -> Option<&'a syn::Type> {
    keys.conversion(SerdeSide::Deserialize).or_else(|| {
        let fields = fields.filter(|_| keys.transparent)?;
        let field = single_emitted_field(fields.iter(), SerdeSide::Deserialize)?;
        (!extract_field_codec(&field.attrs).deserialize).then_some(&field.ty)
    })
}
