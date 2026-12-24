//! The path another module can write for an item a private module holds: `mod status;
//! pub use status::Status;` gives `crate::models::status::Status` the name
//! `crate::models::Status`, the only one there is outside `crate::models`.

use std::ops::Range;

use super::visibility::first_unreadable_from;
use super::{Namespace, first_unreadable_segment, glob_lookup_through, module_scope};
use crate::schema_macro::file_lookup::{reexported_item, reexported_value};

/// The segments of the crate-absolute `path` the module `call_site` leaves out to name
/// what `path` names, its last segment in `ns`: none when it can read every item along
/// the path; else the private modules between a module it reads and what a `use` of
/// that module re-exports from behind them, under the name it has there.
///
/// # Errors
///
/// No such `use`: `call_site` cannot read the item `path[end]` of the module `path[..end]`.
pub fn readable_through(
    path: &[String],
    ns: Namespace,
    call_site: Option<&[String]>,
) -> Result<Range<usize>, usize> {
    let end = first_unreadable_segment(path, ns, call_site);
    let (Some(end), Some(reader)) = (end, call_site) else {
        return Ok(0..0);
    };
    let reexported = |kept: &usize| {
        let (item, rest) = (&path[..=*kept], kept + 1);
        let ns_of_item = if rest == path.len() {
            ns
        } else {
            Namespace::Type
        };
        names(&path[..end], item, ns_of_item, reader)
            && first_unreadable_from(rest, path, ns, call_site).is_none()
    };
    // The whole item first, then a module on the way to it (`pub use status::kind;`).
    let kept = (end + 1..path.len()).rev().find(reexported);
    kept.map(|kept| end..kept).ok_or(end)
}

/// Whether the name of `item` is `item` in the module at `module` too, for the module
/// `reader`: by a `use` of that module, or a glob import, `reader` can read.
fn names(module: &[String], item: &[String], ns: Namespace, reader: &[String]) -> bool {
    let named = |name: &String| {
        let scope = module_scope(module)?;
        if !scope.item_readable_in(name, ns, Some(reader)) {
            return None;
        }
        let named = scope.lookup(name, module, ns);
        named.or_else(|| glob_lookup_through(&scope, name, reader, ns, &mut vec![module.to_vec()]))
    };
    let named = item.last().and_then(named);
    named.is_some_and(|named| named == item || defined_as(&named, ns) == defined_as(item, ns))
}

/// The path `item` is defined under, through the `use`s that hand it on.
fn defined_as(item: &[String], ns: Namespace) -> Option<(Vec<String>, String)> {
    let (name, module) = item.split_last()?;
    let handed_on = match ns {
        Namespace::Type => reexported_item(module, name),
        Namespace::Value => reexported_value(module, name),
    };
    Some(handed_on.unwrap_or_else(|| (module.to_vec(), name.clone())))
}
