//! The bounds of one type-to-schema conversion (a sidecar of `conversion`): how
//! deep it may nest, and how many stored definitions it may resolve. (Those of the
//! generic instances: `generic_instances`.)
//!
//! Neither is reached by a schema a person writes. A definition reached again
//! in one conversion is not resolved again (`struct_schema::flatten::resolve`),
//! so a flatten graph costs one resolution per definition, and
//! [`MAX_DEFINITION_RESOLUTIONS`] is reached by a type that flattens (or holds
//! as tagged payloads) more than a thousand definitions, or by structs that
//! flatten each other in cycles: what a cycle builds depends on where it was
//! entered, so it is resolved once per path.
//!
//! A conversion that does reach a bound documents the type it stopped at as
//! any value, with a description saying so, and records it
//! ([`take_stopped`]): `vespera!` / `export_app!` print one warning naming
//! those types, so a document that leaves part of a type out is never silent.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::fmt;

use vespera_core::schema::Schema;

use crate::parser::schema::type_schema::generic_instances::{
    MAX_GROWING_INSTANCES, MAX_INSTANCES_PER_ROOT,
};

/// Maximum recursion depth for type-to-schema conversion.
/// Prevents stack overflow from deeply nested or circular type references.
pub const MAX_SCHEMA_RECURSION_DEPTH: usize = 32;

/// Definition resolutions one top-level conversion may make
/// ([`resolve_definition`]).
///
/// The definitions of a cyclic flatten graph are resolved once per path, so the
/// work grows exponentially with the size of the cycle (see the module docs;
/// the depth limit alone does not bound it). Past the budget a resolution
/// answers the documented fallback instead.
pub const MAX_DEFINITION_RESOLUTIONS: usize = 1_024;

/// The bounds the warning names by their numbers.
pub struct Limits {
    pub depth: usize,
    pub resolutions: usize,
    pub instances: usize,
}

pub const LIMITS: Limits = Limits {
    depth: MAX_SCHEMA_RECURSION_DEPTH,
    resolutions: MAX_DEFINITION_RESOLUTIONS,
    instances: MAX_INSTANCES_PER_ROOT,
};

/// The bound a conversion stopped at, as the description of what it left out
/// names it.
#[derive(Clone, Copy)]
pub enum Bound {
    /// [`MAX_SCHEMA_RECURSION_DEPTH`].
    Depth,
    /// So many definitions resolved for flattened members and tagged payloads.
    Resolutions(usize),
    /// [`MAX_GROWING_INSTANCES`].
    Growth,
    /// [`MAX_INSTANCES_PER_ROOT`].
    Instances,
}

impl fmt::Display for Bound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Depth => write!(f, "recursion depth limit ({MAX_SCHEMA_RECURSION_DEPTH})"),
            Self::Resolutions(limit) => write!(f, "flatten resolution limit ({limit})"),
            Self::Growth => write!(f, "nested instance limit ({MAX_GROWING_INSTANCES})"),
            Self::Instances => write!(f, "generic instance limit ({MAX_INSTANCES_PER_ROOT})"),
        }
    }
}

/// The types [`take_stopped`] keeps at most: the warning names a few, not
/// every field of a pathological crate.
const MAX_STOPPED: usize = 16;

thread_local! {
    pub static SCHEMA_RECURSION_DEPTH: Cell<usize> = const { Cell::new(0) };
    static DEFINITION_RESOLUTIONS: Cell<usize> = const { Cell::new(0) };
    /// See [`limited_answers`].
    static LIMITED: Cell<usize> = const { Cell::new(0) };
    /// The types this thread's conversions stopped at.
    static STOPPED: RefCell<BTreeSet<String>> = const { RefCell::new(BTreeSet::new()) };
}

/// The schema a type or definition `bound` stops documents as: any value
/// (`{}`), since the type may be a string or a number. The stop is recorded
/// for [`take_stopped`].
pub fn stopped_schema(what: impl fmt::Display, bound: Bound) -> Schema {
    let what = what.to_string();
    let description = format!("Schema generation stopped after reaching {bound} for `{what}`");
    STOPPED.with(|stopped| {
        let mut stopped = stopped.borrow_mut();
        if stopped.len() < MAX_STOPPED {
            stopped.insert(what);
        }
    });
    Schema {
        description: Some(description),
        ..Schema::default()
    }
}

/// How many answers this thread gave in place of a conversion: a bound stopped
/// it, or its definition was already being resolved. A schema built while the
/// number stands still is what its definition always builds, whatever is open
/// around it.
pub fn limited_answers() -> usize {
    LIMITED.with(Cell::get)
}

/// Counts one of the [`limited_answers`].
pub fn note_limited_answer() {
    LIMITED.with(|count| count.set(count.get().wrapping_add(1)));
}

/// The types this thread's conversions stopped at since the last call (see
/// the module docs), sorted.
pub fn take_stopped() -> BTreeSet<String> {
    STOPPED.with(RefCell::take)
}

/// Add the stops of another thread (a parallel worker's [`take_stopped`]),
/// within the same bound: sixteen workers each at their cap are still one
/// warning naming `MAX_STOPPED` types.
pub fn merge_stopped(stopped: BTreeSet<String>) {
    STOPPED.with(|own| {
        let mut own = own.borrow_mut();
        own.extend(stopped);
        while own.len() > MAX_STOPPED {
            own.pop_last();
        }
    });
}

/// Runs `body` as the resolution of one stored definition inside the current
/// conversion. Counted against [`MAX_DEFINITION_RESOLUTIONS`] and against the
/// recursion limit ([`one_level_deeper`]); past either `stopped` answers
/// instead, told which.
///
/// The count belongs to ONE top-level conversion: it starts over whenever the
/// recursion is entered from depth 0, here or in [`one_level_deeper`] (a type
/// conversion). It must never carry over to the next conversion of the thread:
/// a generic wrapper with a flattened member (`Page<T>`) is resolved inside a
/// type conversion every time it is used, and a count that only a flatten
/// outside any conversion reset ran out after 1024 uses on one thread, after
/// which every further instance on that thread (which one depends on how the
/// routes are spread over the workers) lost its member.
pub fn resolve_definition<T>(body: impl FnOnce() -> T, stopped: impl FnOnce(Bound) -> T) -> T {
    start_over_at_top_level();
    let spent = DEFINITION_RESOLUTIONS.with(|count| {
        let spent = count.get();
        count.set(spent.saturating_add(1));
        spent
    });
    if spent >= MAX_DEFINITION_RESOLUTIONS {
        note_limited_answer();
        return stopped(Bound::Resolutions(MAX_DEFINITION_RESOLUTIONS));
    }
    one_level_deeper(body, stopped)
}

/// Whether the conversion in progress has used up half of one of its bounds.
pub fn halfway_to_a_bound() -> bool {
    SCHEMA_RECURSION_DEPTH.get() >= MAX_SCHEMA_RECURSION_DEPTH / 2
        || DEFINITION_RESOLUTIONS.get() >= MAX_DEFINITION_RESOLUTIONS / 2
}

/// Starts the resolution count of [`resolve_definition`] over when no
/// conversion is in progress on this thread (depth 0): the conversion that
/// begins now gets the whole budget.
fn start_over_at_top_level() {
    if SCHEMA_RECURSION_DEPTH.with(Cell::get) == 0 {
        DEFINITION_RESOLUTIONS.with(|count| count.set(0));
    }
}

/// Runs `body` one level deeper in the schema recursion. At
/// [`MAX_SCHEMA_RECURSION_DEPTH`] it is not run and `stopped` answers instead.
///
/// Every path that parses a definition again (the type conversion, and the
/// flatten resolution of a definition, which re-enters struct parsing for
/// each distinct struct it reaches) goes through this, so a chain of distinct
/// types cannot overflow the macro's stack.
pub fn one_level_deeper<T>(body: impl FnOnce() -> T, stopped: impl FnOnce(Bound) -> T) -> T {
    start_over_at_top_level();
    let current = SCHEMA_RECURSION_DEPTH.with(Cell::get);
    if current >= MAX_SCHEMA_RECURSION_DEPTH {
        note_limited_answer();
        return stopped(Bound::Depth);
    }
    SCHEMA_RECURSION_DEPTH.with(|depth| depth.set(current + 1));
    // Restored on unwind too: a conversion that panics (caught by the worker
    // pool, or by the compiler for one expansion) must not leave this thread
    // a level deeper for every conversion after it.
    let _level = Level(current);
    body()
}

/// Restores the depth a level was entered from.
struct Level(usize);

impl Drop for Level {
    fn drop(&mut self) {
        SCHEMA_RECURSION_DEPTH.with(|depth| depth.set(self.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stop is recorded once per type, up to the cap, and handed over (to
    /// the generator's warning, or from a worker to its caller) exactly once.
    #[test]
    fn stops_are_recorded_bounded_and_taken_once() {
        let _ = take_stopped();
        let schema = stopped_schema("Deep", Bound::Depth);
        assert_eq!(
            schema.description.unwrap(),
            "Schema generation stopped after reaching recursion depth limit (32) for `Deep`"
        );
        let _ = stopped_schema("Deep", Bound::Resolutions(3));
        assert_eq!(take_stopped(), BTreeSet::from(["Deep".to_string()]));
        assert!(take_stopped().is_empty());

        for index in 0..(MAX_STOPPED + 5) {
            let _ = stopped_schema(format!("T{index:02}"), Bound::Depth);
        }
        assert_eq!(take_stopped().len(), MAX_STOPPED);

        merge_stopped(BTreeSet::from(["FromWorker".to_string()]));
        assert_eq!(take_stopped(), BTreeSet::from(["FromWorker".to_string()]));

        let worker = |prefix: &str| -> BTreeSet<String> {
            (0..MAX_STOPPED)
                .map(|index| format!("{prefix}{index:02}"))
                .collect()
        };
        merge_stopped(worker("A"));
        merge_stopped(worker("B"));
        assert_eq!(take_stopped(), worker("A"), "merged within the cap");
    }

    /// Past the depth the fallback answers; a panic inside a level restores
    /// the depth it was entered from, so the thread's later conversions are
    /// not a level deeper for good.
    #[test]
    fn a_level_is_left_on_unwind_too() {
        let depth = || SCHEMA_RECURSION_DEPTH.with(Cell::get);
        let before = depth();
        let caught = std::panic::catch_unwind(|| {
            one_level_deeper(|| one_level_deeper::<()>(|| panic!("boom"), |_| ()), |_| ());
        });
        assert!(caught.is_err());
        assert_eq!(depth(), before);

        SCHEMA_RECURSION_DEPTH.with(|depth| depth.set(MAX_SCHEMA_RECURSION_DEPTH));
        assert_eq!(one_level_deeper(|| "ran", |_| "stopped"), "stopped");
        assert_eq!(resolve_definition(|| "ran", |_| "stopped"), "stopped");
        SCHEMA_RECURSION_DEPTH.with(|depth| depth.set(before));
    }

    /// The budget bounds the resolutions nested in one conversion, and the
    /// next conversion of the thread starts with all of it.
    #[test]
    fn the_budget_is_per_top_level_conversion() {
        fn nest(levels: usize) -> usize {
            // Siblings inside one conversion: each is counted.
            one_level_deeper(
                || {
                    (0..levels)
                        .filter(|_| resolve_definition(|| true, |_| false))
                        .count()
                },
                |_| 0,
            )
        }
        assert_eq!(
            nest(MAX_DEFINITION_RESOLUTIONS + 10),
            MAX_DEFINITION_RESOLUTIONS
        );
        assert_eq!(nest(3), 3, "a new conversion has the whole budget again");
    }
}
