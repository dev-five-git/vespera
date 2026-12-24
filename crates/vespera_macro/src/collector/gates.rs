//! What a build does with a handler behind `#[cfg(..)]` gates: one rule for the
//! two ways a route file is read (off its stored entries, off its text) and for
//! the route-cache key.

use std::path::Path;

use super::file_facts::{self, FileFacts, RouteFn};
use super::inner_test_only;
use super::module_scope::undecided_cfgs;
use super::test_scope::TestScope;
use crate::schema_macro::cfg_eval::without_and_with_test;

/// What becomes of a handler, by the gates around it this build cannot count on
/// ([`undecided_cfgs`] of its module declarations, of its file and its own).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Served {
    /// There is none: it is mounted and documented.
    Always,
    /// Every build but a test build has it (`not(test)`): it is documented by
    /// all of them, and mounted under its gates.
    OutsideTests,
    /// The compiler decides (`unix`, a disabled feature, `test`): it is mounted
    /// under its gates and not documented.
    Gated,
}

impl Served {
    pub(super) fn behind(gates: &[String]) -> Self {
        if gates.is_empty() {
            Self::Always
        } else if gates.iter().all(|gate| is_production_only(gate)) {
            Self::OutsideTests
        } else {
            Self::Gated
        }
    }

    /// Whether the document lists it.
    pub(super) fn is_documented(self) -> bool {
        self != Self::Gated
    }
}

/// Whether the cfg predicate `predicate` holds in every production build of
/// this feature set and not in every test build: `not(test)`, alone or beside
/// what this build decides (`all(not(test), feature = "on")`,
/// `not(any(test, feature = "off"))`). A predicate a production build is not
/// known to satisfy (`unix`, a disabled feature, a bare `test`, an unparsable
/// one) is not.
pub(super) fn is_production_only(predicate: &str) -> bool {
    let [production, test] = without_and_with_test(predicate);
    production == Some(true) && test != Some(true)
}

/// Whether the route file `file` has a production `#[cfg(..)]` gate this build
/// cannot count on: its module declaration chain (`module_cfg`, already reduced
/// by [`undecided_cfgs`]) or a top-level handler's own `#[cfg(..)]`.
///
/// Such a file never takes the stored fast path. The slow path sends every
/// handler behind such a gate to `cfg_routes` (mounted under the gate, never
/// documented), but a stored entry records neither the gate nor the handler's
/// own `cfg`, so the fast path would document a route the slow path leaves
/// out, and the document would depend on whether `#[route]` ran before
/// `vespera!`. A gate known to hold (an enabled feature) is no gate: both paths
/// document the route. Test-only gates keep the fast path (`test_only_routes`
/// and the test-twin rules): a file that is test-only as a whole is never gated
/// here.
///
/// The `cfg(not(test))` twin of a `cfg(test)` handler (the same fn name twice)
/// is documented through the test-twin machinery (`documented_twins`), which
/// reads the stored entries: such a handler does not gate the file. Twins told
/// apart by anything else (`feature = "a"` / `not(feature = "a")`, `unix` /
/// `windows`) do: the slow path collects the one this build is known to
/// compile and mounts the other under its gate.
pub(super) fn production_gated_route_file(
    file: &Path,
    module_cfg: &[String],
    test_scope: &mut TestScope,
) -> bool {
    if test_scope.file_test_only(file) || inner_test_only(file) {
        return false;
    }
    if !module_cfg.is_empty() {
        return true;
    }
    let gates_file = |facts: &FileFacts, route: &RouteFn| {
        !route.test_only
            && match Served::behind(&undecided_cfgs(route.own_cfg.clone())) {
                Served::Always => false,
                Served::OutsideTests => {
                    let name = route.name.trim_start_matches("r#");
                    facts.fns.iter().filter(|def| def.name == name).count() == 1
                }
                Served::Gated => true,
            }
    };
    file_facts::of(file).is_some_and(|facts| {
        facts
            .route_fns
            .iter()
            .any(|route| gates_file(&facts, route))
    })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::none(&[], Served::Always, true)]
    #[case::not_test(&["not (test)"], Served::OutsideTests, true)]
    #[case::twice(&["not (test)", "all (not (test) , true)"], Served::OutsideTests, true)]
    #[case::beside_a_platform(&["not (test)", "unix"], Served::Gated, false)]
    #[case::the_test_cfg(&["test"], Served::Gated, false)]
    fn what_a_build_does_behind_gates(
        #[case] gates: &[&str],
        #[case] served: Served,
        #[case] documented: bool,
    ) {
        let gates: Vec<String> = gates.iter().map(|gate| (*gate).to_owned()).collect();
        assert_eq!(Served::behind(&gates), served);
        assert_eq!(served.is_documented(), documented);
    }
}
