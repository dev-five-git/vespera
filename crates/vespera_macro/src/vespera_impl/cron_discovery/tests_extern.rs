//! Sidecar of `tests.rs`: which crate a `use` path names is decided by the
//! compiler's `--extern` list, not by its first segment alone (round-50
//! R50-MR5-M1), and a deeper `super::super::*` glob never inherits the
//! enclosing module's aliases (R50-MR5-L1).

use rstest::rstest;

use super::tests::{crate_with, discover, with_other_extern};
use crate::metadata::CronMetadata;

/// `(module, function, expression)` of each job, sorted.
fn placed(jobs: &[CronMetadata]) -> Vec<(String, String, String)> {
    let mut rows: Vec<_> = jobs
        .iter()
        .map(|job| {
            (
                job.module_path.clone(),
                job.function_name.clone(),
                job.expression.clone(),
            )
        })
        .collect();
    rows.sort();
    rows
}

fn expected(rows: &[(&str, &str, &str)]) -> Vec<(String, String, String)> {
    let mut rows: Vec<_> = rows
        .iter()
        .map(|(module, name, expr)| ((*module).to_owned(), (*name).to_owned(), (*expr).to_owned()))
        .collect();
    rows.sort();
    rows
}

/// `use macros::cron;` names a local module's re-export of vespera's `cron`
/// (`mod macros; pub use vespera::cron;`), which is this crate's, not another
/// crate's: the job a child module declares after `vespera!` is scheduled. The
/// same holds for a glob of a local module (`use prelude::*;`), while a glob of
/// an extern crate (`use other::*;`) keeps the bare form foreign.
#[rstest]
#[case::local_module_import_re_export(
    "mod macros;\nuse macros::cron;\nmod jobs;\n",
    "macros.rs",
    true
)]
#[case::local_module_glob("mod prelude;\nuse prelude::*;\nmod jobs;\n", "prelude.rs", true)]
#[case::extern_glob("mod prelude;\nuse other::*;\nmod jobs;\n", "prelude.rs", false)]
fn local_module_re_exports_of_cron_are_vespera(
    #[case] lib: &str,
    #[case] module_file: &str,
    #[case] scheduled: bool,
) {
    let _externs = with_other_extern();
    let krate = crate_with(&[
        ("lib.rs", lib),
        (module_file, "pub use vespera::cron;\n"),
        (
            "jobs.rs",
            "use super::*;\n#[cron(\"1 * * * * *\")]\npub async fn tick() {}\n",
        ),
    ]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    let want: &[(&str, &str, &str)] = if scheduled {
        &[("jobs", "tick", "1 * * * * *")]
    } else {
        &[]
    };
    assert_eq!(placed(&jobs), expected(want));
}

/// A bare `#[cron]` in `a::b` under `use super::super::*;` is the crate root's
/// names (`use other::cron;` there): it is never scheduled, while the root's own
/// `vespera::cron` job still is. The enclosing module `a` has no `cron` import,
/// so a walk that inherited from `a` instead would have scheduled it.
#[test]
fn a_deeper_super_glob_does_not_inherit_the_enclosing_module() {
    let _externs = with_other_extern();
    let krate = crate_with(&[(
        "lib.rs",
        "use other::cron;\n\
         mod a { mod b { use super::super::*; #[cron(\"1 * * * * *\")] pub async fn tick() {} } }\n\
         #[vespera::cron(\"2 * * * * *\")] pub async fn root() {}\n",
    )]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(&[("", "root", "2 * * * * *")]));
}

/// The same deeper glob still honours an explicit vespera `cron` import in the
/// child, which shadows every glob.
#[test]
fn a_deeper_super_glob_yields_to_an_explicit_vespera_import() {
    let _externs = with_other_extern();
    let krate = crate_with(&[(
        "lib.rs",
        "use other::cron;\n\
         mod a { mod b { use super::super::*; use vespera::cron; #[cron(\"1 * * * * *\")] pub async fn tick() {} } }\n",
    )]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(&[("a::b", "tick", "1 * * * * *")]));
}

/// A glob `use crate::prelude::*;` takes the state of the walked module it
/// names: a `pub use vespera::cron;` there claims the job, a `pub use other::cron;`
/// (an extern) keeps it foreign. A module the tree does not declare brings
/// nothing, so this crate's glob counts as vespera's and the job is claimed.
/// A module declared twice (`#[cfg]` twins) has no single state, so it is
/// conservatively foreign.
#[rstest]
#[case::crate_glob_of_a_vespera_re_export(
    "mod prelude;\nmod jobs;\n",
    "pub use vespera::cron;\n",
    true
)]
#[case::crate_glob_of_an_extern_re_export(
    "mod prelude;\nmod jobs;\n",
    "pub use other::cron;\n",
    false
)]
#[case::crate_glob_of_an_undeclared_module("mod jobs;\n", "pub use other::cron;\n", true)]
#[case::crate_glob_of_cfg_twins(
    "#[cfg(unix)] mod prelude;\n#[cfg(windows)] mod prelude;\nmod jobs;\n",
    "pub use vespera::cron;\n",
    false
)]
#[case::private_extern_re_export_is_not_glob_imported(
    "mod prelude;\nmod jobs;\n",
    "use other::cron;\n",
    true
)]
#[case::pub_crate_extern_re_export_is_visible(
    "mod prelude;\nmod jobs;\n",
    "pub(crate) use other::cron;\n",
    false
)]
#[case::pub_super_extern_re_export_is_visible(
    "mod prelude;\nmod jobs;\n",
    "pub(super) use other::cron;\n",
    false
)]
#[case::pub_self_extern_re_export_is_private(
    "mod prelude;\nmod jobs;\n",
    "pub(self) use other::cron;\n",
    true
)]
#[case::pub_crate_vespera_re_export_is_claimed(
    "mod prelude;\nmod jobs;\n",
    "pub(crate) use vespera::cron;\n",
    true
)]
fn a_glob_of_a_named_module_takes_its_state(
    #[case] lib: &str,
    #[case] prelude: &str,
    #[case] scheduled: bool,
) {
    let _externs = with_other_extern();
    let krate = crate_with(&[
        ("lib.rs", lib),
        ("prelude.rs", prelude),
        (
            "jobs.rs",
            "use crate::prelude::*;\n#[cron(\"1 * * * * *\")]\npub async fn tick() {}\n",
        ),
    ]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    let want: &[(&str, &str, &str)] = if scheduled {
        &[("jobs", "tick", "1 * * * * *")]
    } else {
        &[]
    };
    assert_eq!(placed(&jobs), expected(want));
}

/// `super::super::*` inside inline modules names the crate root: a root
/// `pub use vespera::cron;` claims the job of `a::b`, which the enclosing
/// module's own state would not decide.
#[test]
fn a_deeper_super_glob_takes_the_roots_vespera_cron() {
    let _externs = with_other_extern();
    let krate = crate_with(&[(
        "lib.rs",
        "use vespera::cron;\n\
         mod a { mod b { use super::super::*; #[cron(\"1 * * * * *\")] pub async fn tick() {} } }\n",
    )]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(&[("a::b", "tick", "1 * * * * *")]));
}

/// `self::inner::*` names a child module: its `pub use other::cron;` makes the
/// bare `cron` of the glob's module foreign, its `pub use vespera::cron;` does not.
#[rstest]
#[case::foreign_child("pub use other::cron;\n", &[])]
#[case::vespera_child("pub use vespera::cron;\n", &[("jobs", "tick", "1 * * * * *")])]
fn a_self_glob_of_a_child_module_takes_the_childs_state(
    #[case] inner: &str,
    #[case] want: &[(&str, &str, &str)],
) {
    let _externs = with_other_extern();
    let krate = crate_with(&[
        ("lib.rs", "mod jobs;\n"),
        (
            "jobs.rs",
            "pub mod inner;\nuse self::inner::*;\n#[cron(\"1 * * * * *\")]\npub async fn tick() {}\n",
        ),
        ("jobs/inner.rs", inner),
    ]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(want));
}

/// Two modules that glob each other take nothing from the cycle: the walk
/// terminates, and the bare `cron` of `a` (no foreign source) stays claimed.
#[test]
fn a_glob_cycle_terminates_and_takes_nothing() {
    let _externs = with_other_extern();
    let krate = crate_with(&[(
        "lib.rs",
        "mod a { use crate::b::*; #[cron(\"1 * * * * *\")] pub async fn tick() {} }\n\
         mod b { use crate::a::*; }\n",
    )]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(&[("a", "tick", "1 * * * * *")]));
}

/// A private `use` of an inline module is not glob-imported by a sibling: the
/// glob brings nothing. The `vespera` case imports vespera's `cron` as `job`,
/// so only a glob-imported `job` could schedule the job (none is). The `other`
/// case's bare `cron` falls back to the default (claimed), which a leaked
/// foreign `cron` would take away.
#[rstest]
#[case::vespera("use vespera::cron as job;", "job", &[])]
#[case::other("use other::cron;", "cron", &[("jobs", "tick", "1 * * * * *")])]
fn a_private_use_of_a_named_module_is_not_glob_imported(
    #[case] import: &str,
    #[case] attr: &str,
    #[case] want: &[(&str, &str, &str)],
) {
    let _externs = with_other_extern();
    let source = format!(
        "mod prelude {{ {import} }}\n\
         mod jobs {{ use crate::prelude::*; #[{attr}(\"1 * * * * *\")] pub async fn tick() {{}} }}\n"
    );
    let krate = crate_with(&[("lib.rs", &source)]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(want));
}

/// A glob of a named module follows the module's own glob only when that glob
/// is visible too: a private `use crate::inner::*;` in `prelude` brings nothing
/// of `inner` (its `pub use other::cron;` stays out), a `pub use` brings it.
#[rstest]
#[case::private_glob_is_not_followed("use crate::inner::*;\n", true)]
#[case::public_glob_is_followed("pub use crate::inner::*;\n", false)]
fn a_glob_follows_the_named_modules_glob_only_when_visible(
    #[case] prelude: &str,
    #[case] scheduled: bool,
) {
    let _externs = with_other_extern();
    let krate = crate_with(&[
        ("lib.rs", "mod prelude;\nmod inner;\nmod jobs;\n"),
        ("prelude.rs", prelude),
        ("inner.rs", "pub use other::cron;\n"),
        (
            "jobs.rs",
            "use crate::prelude::*;\n#[cron(\"1 * * * * *\")]\npub async fn tick() {}\n",
        ),
    ]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    let want: &[(&str, &str, &str)] = if scheduled {
        &[("jobs", "tick", "1 * * * * *")]
    } else {
        &[]
    };
    assert_eq!(placed(&jobs), expected(want));
}

/// A child module sees its ancestor's private imports through `use super::*;`
/// (rustc: private items are visible to descendants), so its bare `cron` is
/// the parent's foreign one and the job is not scheduled.
#[test]
fn a_descendant_sees_the_private_imports_of_its_ancestor() {
    let _externs = with_other_extern();
    let krate = crate_with(&[
        ("lib.rs", "mod prelude;\n"),
        ("prelude.rs", "use other::cron;\npub mod child;\n"),
        (
            "prelude/child.rs",
            "use super::*;\n#[cron(\"1 * * * * *\")]\npub async fn tick() {}\n",
        ),
    ]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(&[]));
}

/// With no `--extern` list at all (rust-analyzer's long-lived proc-macro
/// server), the first segment of a `use` path decides by the pre-R50 rule: one
/// the module neither declares nor aliases vespera as is another crate's, so
/// its `cron` is not scheduled. A declared module, `vespera`, and an alias of
/// the vespera crate are this crate's (R51-MR5-L2).
#[rstest]
#[case::undeclared_root_is_another_crate("use other::cron;\nmod jobs;\n", false)]
#[case::declared_module_re_export("mod macros;\nuse macros::cron;\nmod jobs;\n", true)]
#[case::vespera_itself("use vespera::cron;\nmod jobs;\n", true)]
#[case::vespera_alias("use vespera as v;\nuse v::cron;\nmod jobs;\n", true)]
fn without_an_extern_list_an_undeclared_root_is_another_crate(
    #[case] lib: &str,
    #[case] scheduled: bool,
) {
    let _args = crate::env_access::test_env::set_var(crate::env_access::COMPILER_ARGS_KEY, "rustc");
    let krate = crate_with(&[
        ("lib.rs", lib),
        ("macros.rs", "pub use vespera::cron;\n"),
        (
            "jobs.rs",
            "use super::*;\n#[cron(\"1 * * * * *\")]\npub async fn tick() {}\n",
        ),
    ]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    let want: &[(&str, &str, &str)] = if scheduled {
        &[("jobs", "tick", "1 * * * * *")]
    } else {
        &[]
    };
    assert_eq!(placed(&jobs), expected(want));
}
