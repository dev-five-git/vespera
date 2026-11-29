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
