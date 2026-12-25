//! The warning of a generation whose type conversions stopped at a bound
//! (`parser::schema::take_stopped`): the recursion limit, or the flatten
//! resolution budget. Such a type is documented as any value, so the document
//! is incomplete: it is said once, on stderr (a proc macro has no other
//! warning channel on a stable compiler), whenever the document is generated.

use crate::gather::Gather as _;
use std::collections::BTreeSet;

/// The warning text for the types `stopped` names; `None` when there is none.
pub(super) fn warning(stopped: &BTreeSet<String>) -> Option<String> {
    if stopped.is_empty() {
        return None;
    }
    let names: Vec<String> = stopped.iter().map(|name| format!("`{name}`")).into_list();
    let crate::parser::schema::Limits {
        depth,
        resolutions,
        instances,
    } = crate::parser::schema::CONVERSION_LIMITS;
    Some(format!(
        "warning: vespera: schema generation stopped at {}: a type nested deeper than {depth} \
         levels or made of more than {instances} generic instances, a generic type that holds \
         itself with ever longer arguments, or one whose `#[serde(flatten)]` members need \
         more than {resolutions} definition resolutions, is documented as any value (`{{}}`). The OpenAPI document is incomplete for it; \
         shorten the nesting or the flatten chain.",
        names.join(", ")
    ))
}

/// Prints [`warning`] for the stops of this generation (taken, so the next one
/// starts clean).
pub(super) fn warn_stopped() {
    if let Some(warning) = warning(&crate::parser::schema::take_stopped()) {
        eprintln!("{warning}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_warning_names_each_stopped_type_once() {
        assert_eq!(warning(&BTreeSet::new()), None);
        let stopped = BTreeSet::from(["Link3".to_string(), "Vec < Deep >".to_string()]);
        let text = warning(&stopped).unwrap();
        assert!(
            text.starts_with(
                "warning: vespera: schema generation stopped at `Link3`, `Vec < Deep >`:"
            ),
            "{text}"
        );
    }

    /// The generation's stops are printed and taken: nothing is left for the
    /// next generation on this thread.
    #[test]
    fn warn_stopped_takes_the_stops() {
        let _ = crate::parser::schema::take_stopped();
        warn_stopped();
        crate::parser::schema::merge_stopped(BTreeSet::from(["Link3".to_string()]));
        warn_stopped();
        assert!(crate::parser::schema::take_stopped().is_empty());
    }
}
