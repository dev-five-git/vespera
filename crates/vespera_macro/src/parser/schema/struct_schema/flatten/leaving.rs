//! The request-view keys of a flattened member that leaves its keys in serde's
//! buffer, and the keys the members around it take (sidecar of `flatten`).
//!
//! A taking member (a known struct without flatten fields of its own, or an
//! adjacently tagged enum) removes its keys from the buffer, so a leaving
//! member declared AFTER it never sees them, and one declared BEFORE it does.
//! An externally tagged enum takes only the FIRST buffered variant key, so a
//! leaving member declared before it may or may not see each variant key.

use std::collections::BTreeSet;

use vespera_core::schema::{Schema, SchemaRef};

use super::{
    FlatPart, ObjectParts,
    combinators::{both, lenient},
    opaque::OpaqueMember,
};

/// The keys the members declared after one member take (see
/// [`later_members`]).
#[derive(Clone, Default)]
pub(super) struct LaterKeys {
    /// Keys a later known member or adjacently tagged enum always takes: a
    /// leaving member declared before it still sees them, so its schema holds.
    pub(super) taken: BTreeSet<String>,
    /// Keys an externally tagged enum may take (a later one, or an earlier one
    /// in [`earlier_keys`]): a leaving member sees them unless that enum takes
    /// them, so they stay lenient.
    pub(super) variant: BTreeSet<String>,
    /// Keys a later NON-optional known member REQUIRES (see [`takes`]): an
    /// externally tagged enum listing one of them must take another key too
    /// (R84-P3-M3), see `shadow::relax_required`.
    pub(super) required: BTreeSet<String>,
}

/// The request-view adjustments of one merged member, in declaration order:
/// - an optional member (a flattened `Option`) is `None` whenever any of its
///   keys fail, so its properties (and map values) reject nothing;
/// - every non-optional map declared EARLIER also reads this member's keys
///   (it borrows the buffered entries before this member takes them), so
///   each of its properties must satisfy those maps' value schema too;
/// - `left`: the member leaves its keys in the buffer (see the module doc):
///   `later_maps` (the value schema of the non-optional maps declared
///   after it) read them too, and the outer `deny_unknown_fields`
///   (`rejected`) rejects them — every property is `{not: {}}`, unless a
///   later member may take the key (`later`): serde then accepts it, so
///   the leaving member's schema stays (`merge` joins it with the taker's,
///   or keeps it lenient for an externally tagged enum's variant key).
///
/// Returns the value schema later members must also satisfy.
pub(super) fn request_member(
    parts: &mut ObjectParts,
    optional: bool,
    earlier_maps: Option<SchemaRef>,
    left: Option<(Option<SchemaRef>, bool)>,
    later: &LaterKeys,
) -> Option<SchemaRef> {
    let (later_maps, rejected) = left.unwrap_or_default();
    let maps = [earlier_maps.clone(), later_maps]
        .into_iter()
        .flatten()
        .reduce(both);
    for (key, schema) in &mut parts.properties {
        let variant = later.variant.contains(key);
        if rejected && !later.taken.contains(key) && !variant {
            *schema = never_present();
            continue;
        }
        let own = std::mem::replace(schema, SchemaRef::Inline(Box::default()));
        let own = if optional || variant {
            lenient(own)
        } else {
            own
        };
        *schema = match &maps {
            Some(map_value) => both(own, map_value.clone()),
            None => own,
        };
    }
    if optional {
        parts.additional = parts.additional.take().map(lenient);
        return earlier_maps;
    }
    match (earlier_maps, parts.additional.clone()) {
        (Some(first), Some(second)) => Some(both(first, second)),
        (first, second) => first.or(second),
    }
}

/// Drops the keys an earlier member took from serde's buffer from a known
/// member's request-view properties: serde has removed them before this member
/// reads the buffer, so it never sees them (R82-P3-M1). A REQUIRED key of a
/// non-optional member (taking or leaving: a leaver borrows the buffer, so it
/// never gets a key an earlier taker removed, R83-P3-1) can then never be
/// present for it: serde reports a missing field, so it stays as `{not: {}}` (a
/// request holding the key is rejected) instead of being dropped, which would
/// accept bodies serde refuses. An OPTIONAL member is `None` when such a key
/// fails (a flattened `Option`, R84-P3-M2), so every taken key is only removed
/// (see `request_member`).
pub(super) fn drop_taken(parts: &mut ObjectParts, taken: &BTreeSet<String>, optional: bool) {
    let required = &parts.required;
    let kept = |key: &String| !optional && required.contains(key);
    parts
        .properties
        .retain(|key, _| !taken.contains(key) || kept(key));
    for (key, schema) in &mut parts.properties {
        if taken.contains(key) {
            *schema = never_present();
        }
    }
}

/// `{not: {}}`: a key whose every value is rejected.
pub(super) fn never_present() -> SchemaRef {
    SchemaRef::Inline(Box::new(Schema {
        not: Some(SchemaRef::Inline(Box::default())),
        ..Schema::default()
    }))
}

/// The keys one member takes from serde's buffer: a known member that does not
/// leave its keys (its keys are known, see [`request_member`]), an adjacently tagged
/// enum's tag and content, and the variant keys of an externally tagged enum.
/// A non-optional known member REQUIRES its keys whether it leaves them or
/// takes them (R87-P3-L1: a leaver borrows the buffer, so an earlier enum that
/// took a required key leaves the leaver without it too).
fn takes(part: &FlatPart) -> LaterKeys {
    let mut keys = LaterKeys::default();
    match part {
        FlatPart::Known {
            parts,
            leaves,
            optional,
            ..
        } => {
            if !*leaves {
                keys.taken.extend(parts.properties.keys().cloned());
            }
            if !*optional {
                keys.required.extend(parts.required.iter().cloned());
            }
        }
        FlatPart::Opaque(OpaqueMember {
            variant_keyed: true,
            listed,
            ..
        }) => keys
            .variant
            .extend(listed.iter().map(|(key, _)| key.clone())),
        FlatPart::Opaque(OpaqueMember {
            variant_keyed: false,
            listed,
            ..
        }) => keys.taken.extend(listed.iter().map(|(key, _)| key.clone())),
    }
    keys
}

/// Per member, in declaration order: the value schema of the non-optional maps
/// declared after it, and the keys the members after it take (see
/// [`LaterKeys`]). A taking member removes its keys from serde's buffer, so a
/// member that leaves them only sees the keys no later member takes (see
/// [`request_member`]).
pub(super) fn later_members(flattened: &[FlatPart]) -> Vec<(Option<SchemaRef>, LaterKeys)> {
    let mut later = Vec::with_capacity(flattened.len());
    let mut maps_after: Option<SchemaRef> = None;
    let mut keys_after = LaterKeys::default();
    for part in flattened.iter().rev() {
        later.push((maps_after.clone(), keys_after.clone()));
        if let FlatPart::Known {
            parts:
                ObjectParts {
                    additional: Some(value),
                    ..
                },
            optional: false,
            ..
        } = part
        {
            maps_after =
                Some(maps_after.map_or_else(|| value.clone(), |after| both(value.clone(), after)));
        }
        let keys = takes(part);
        keys_after.taken.extend(keys.taken);
        keys_after.variant.extend(keys.variant);
        keys_after.required.extend(keys.required);
    }
    later.reverse();
    later
}

/// Per member, in declaration order: the keys the members declared before it
/// take. `taken` is what serde has already removed from the buffer when the
/// member reads it, so a member that leaves its keys never sees them (see
/// `assemble`). `variant` are the variant keys of earlier externally tagged
/// enums: such an enum takes only the FIRST buffered variant key (R83-P3-3), so
/// a leaver after it may still see the others, and they stay lenient (as for a
/// later enum, see [`LaterKeys`]). A later member sharing one stays lenient too:
/// the enum may take the key first (R83-P3-3).
pub(super) fn earlier_keys(flattened: &[FlatPart]) -> Vec<LaterKeys> {
    let mut taken = LaterKeys::default();
    let mut earlier = Vec::with_capacity(flattened.len());
    for part in flattened {
        earlier.push(taken.clone());
        let keys = takes(part);
        taken.taken.extend(keys.taken);
        taken.variant.extend(keys.variant);
    }
    earlier
}
