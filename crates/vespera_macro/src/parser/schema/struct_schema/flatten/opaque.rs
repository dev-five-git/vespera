//! The schema of an opaque `#[serde(flatten)]` member (its keys cannot be
//! merged, see `FlatPart::Opaque`) for the object `assemble` builds (sidecar of
//! `flatten`).

use std::collections::BTreeSet;

use vespera_core::schema::{Schema, SchemaRef};

use super::super::super::request_view;
use super::{
    ObjectParts,
    combinators::{any_of_branches, both, lenient},
    keyed::{exclusive_enum, needs_another_key},
    leaving::never_present,
    list_keys,
    shadow::{relax_required, shadowed},
};

/// One opaque `#[serde(flatten)]` member.
pub(in super::super) struct OpaqueMember {
    /// The member's schema (a `$ref` or an inline enum schema).
    pub(super) schema: SchemaRef,
    /// serde leaves its keys in the outer buffer (see `leaves_keys`).
    pub(super) leaves: bool,
    /// An externally tagged enum (see `flat_enum`).
    pub(super) variant_keyed: bool,
    /// Keys a deny-closed request view lists (see `list_keys`): the variant
    /// keys, or the tag and content of an adjacently tagged enum.
    pub(super) listed: Vec<(String, SchemaRef)>,
    /// A flattened `Option` (`schema` is then `lenient`).
    pub(super) optional: bool,
    /// The tag key an adjacently or internally tagged enum needs in every
    /// branch (`None` for an externally tagged one).
    pub(super) tag: Option<String>,
    /// The content key of an adjacently tagged enum.
    pub(super) content: Option<String>,
    /// The enum's own schema, before any rewrite: a `$ref` kept as it is (no
    /// inline form) is shadowed through it (see `shadow::shadowed`).
    pub(super) definition: Option<Box<Schema>>,
}

/// Pushes the request or response schema of `member` onto `own.opaque` and
/// returns whether it keeps the object open. `pinned` are the own fields and the
/// keys an earlier member took (serde removed them from the buffer before this
/// enum reads it, R85-P3-1), and `later_required` the keys a later non-optional
/// taker requires (see `assemble`).
pub(super) fn opaque_member(
    own: &mut ObjectParts,
    member: OpaqueMember,
    later_required: &BTreeSet<String>,
    pinned: &BTreeSet<String>,
    deny_unknown_fields: bool,
) -> bool {
    let OpaqueMember {
        mut schema,
        leaves,
        variant_keyed,
        mut listed,
        optional,
        tag,
        content,
        definition,
    } = member;
    let request = request_view::in_request_view();
    // An optional enum takes exactly one key (see `keyed`).
    let enforce = request && deny_unknown_fields && optional && variant_keyed;
    // Whether the enum lists keys at all (before any shadowing).
    let lists_keys = !listed.is_empty();
    // An own field consumes its key before the enum reads the buffer
    // (R84-P2-M1): a non-optional enum left without a variant it can take is
    // unsatisfiable. A later taker REQUIRING a listed key (R84-P3-M3) makes each
    // branch of that key need another listed key too (`relaxed`). An optional
    // enum keeps its branches (`None` when they fail), but not the keys an own
    // field consumes.
    let mut relaxed = false;
    // An adjacently tagged enum takes its tag and content keys whole (serde's
    // `deserialize_struct` path, FlatStructAccess), so a later non-optional
    // taker REQUIRING one of them never sees it and serde refuses every body
    // (serde-proven, R97-P3-L1). An internally tagged or untagged enum borrows
    // its buffered entries instead (serde's `deserialize_any` path,
    // FlatMapAccess), so it takes nothing: its `listed` is empty (flatten.rs).
    // Optional or not, the member is unsatisfiable (and not `lenient`-wrapped
    // below, which would accept every body).
    let taken_by_taker =
        request && !variant_keyed && listed.iter().any(|(key, _)| later_required.contains(key));
    let unsatisfiable = taken_by_taker
        || (request
            && !optional
            && shadowed(
                &mut schema,
                &mut listed,
                tag.as_deref(),
                content.as_deref(),
                pinned,
                definition.as_deref(),
            ));
    if unsatisfiable {
        schema = never_present();
        listed.clear();
    } else {
        if !request || optional {
            listed.retain(|(key, _)| !pinned.contains(key));
        }
        // An optional enum is relaxed too (R96-P3-L1): serde takes the same
        // first key whether or not its payload fails (`None` keeps the key taken).
        if request {
            relaxed = relax_required(&mut schema, &listed, later_required);
        }
    }
    // serde takes the FIRST buffered key naming a variant and leaves any other
    // one to the outer struct, so without the outer `deny_unknown_fields`
    // several branches may match (`{"A": 1, "B": 2}`): `anyOf`. With it, the
    // other key is rejected, so exactly one branch may match: `oneOf`, unless a
    // relaxed branch needs `anyOf` to accept a key set serde takes. This runs
    // before the lenient wrap below, which would hide it.
    if request && variant_keyed && (!deny_unknown_fields || relaxed) {
        any_of_branches(&mut schema);
    }
    // serde turns any failure of an optional member into `None`.
    if optional && !unsatisfiable {
        schema = lenient(schema);
        // Outside the wrap, which would hide it (R96-P3-L1).
        if relaxed && !enforce {
            schema = both(schema, needs_another_key(&listed, later_required));
        }
    }
    schema = exclusive_enum(schema, &listed, enforce, later_required);
    // serde takes ONE of the keys it lists (or the tag and content of an
    // adjacently tagged enum) and leaves the others for the outer
    // `deny_unknown_fields`: the closed request view lists them instead of
    // opening the object.
    let open = !(request && deny_unknown_fields && (leaves || lists_keys));
    if request && deny_unknown_fields {
        list_keys(own, listed);
    }
    own.opaque.push(schema);
    open
}
