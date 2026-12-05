//! Sidecar of `tests.rs`: a job spelled through a local alias of vespera's
//! `cron` (`use vespera::cron as job;`) or of the vespera crate (`use vespera
//! as v;`) is found by the module-tree scan, not only spelled `cron` (round-41
//! R41-MR5-L1).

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

#[rstest]
#[case::renamed_cron_import(
    r#"use vespera::cron as job; #[job("1 * * * * *")] pub async fn tick() {}"#,
    &[("", "tick", "1 * * * * *")]
)]
#[case::grouped_renamed_cron_import(
    r#"use vespera::{cron as job}; #[job("1 * * * * *")] pub async fn tick() {}"#,
    &[("", "tick", "1 * * * * *")]
)]
#[case::crate_alias(
    r#"use vespera as v; #[v::cron("1 * * * * *")] pub async fn tick() {}"#,
    &[("", "tick", "1 * * * * *")]
)]
#[case::alias_beats_a_foreign_glob(
    r#"use other::*; use vespera::cron as job; #[job("1 * * * * *")] pub async fn tick() {}"#,
    &[("", "tick", "1 * * * * *")]
)]
#[case::foreign_cron_alias_is_not_claimed(
    r#"use other::cron as job; #[job("1 * * * * *")] pub async fn tick() {}"#,
    &[]
)]
#[case::deeper_path_is_not_the_cron_macro(
    r#"use vespera::inner::cron as job; #[job("1 * * * * *")] pub async fn tick() {}"#,
    &[]
)]
#[case::longer_path_is_not_the_cron_macro(
    r#"#[a::b::cron("1 * * * * *")] pub async fn tick() {}"#,
    &[]
)]
#[case::unbound_crate_name_is_not_an_alias(
    r#"#[v::cron("1 * * * * *")] pub async fn tick() {}"#,
    &[]
)]
fn aliased_cron_attributes_are_claimed(
    #[case] source: &str,
    #[case] expected_jobs: &[(&str, &str, &str)],
) {
    let _externs = with_other_extern();
    let krate = crate_with(&[("lib.rs", source)]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(expected_jobs));
}

/// A `use super::*` / `use crate::*` glob carries the enclosing module's cron
/// alias into a child module (round-42 R42-MR5-M1), inline or in a file. A
/// child that binds the name itself, or that has no such glob, does not see it.
#[rstest]
#[case::inline_child_inherits_the_alias(
    r#"use vespera::cron as job; mod jobs { use super::*; #[job("1 * * * * *")] pub async fn tick() {} }"#,
    &[("jobs", "tick", "1 * * * * *")]
)]
#[case::crate_glob_inherits_the_alias(
    r#"use vespera::cron as job; mod jobs { use crate::*; #[job("1 * * * * *")] pub async fn tick() {} }"#,
    &[("jobs", "tick", "1 * * * * *")]
)]
#[case::crate_alias_is_inherited(
    r#"use vespera as v; mod jobs { use super::*; #[v::cron("1 * * * * *")] pub async fn tick() {} }"#,
    &[("jobs", "tick", "1 * * * * *")]
)]
#[case::grandchild_inherits_through_the_child(
    r#"use vespera::cron as job; mod a { use super::*; mod b { use super::*; #[job("1 * * * * *")] pub async fn tick() {} } }"#,
    &[("a::b", "tick", "1 * * * * *")]
)]
#[case::child_rebinding_the_name_is_not_a_job(
    r#"use vespera::cron as job; mod jobs { use super::*; use other::job; #[job("1 * * * * *")] pub async fn tick() {} }"#,
    &[]
)]
#[case::child_without_a_glob_does_not_see_the_alias(
    r#"use vespera::cron as job; mod jobs { #[job("1 * * * * *")] pub async fn tick() {} }"#,
    &[]
)]
fn inherited_cron_aliases_reach_inline_child_modules(
    #[case] source: &str,
    #[case] expected_jobs: &[(&str, &str, &str)],
) {
    let _externs = with_other_extern();
    let krate = crate_with(&[("lib.rs", source)]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(expected_jobs));
}

/// The same inheritance into a file module, declared by name and by `#[path]`.
#[rstest]
#[case::by_name("mod jobs;", "jobs.rs")]
#[case::by_path("#[path = \"impl/jobs.rs\"] mod jobs;", "impl/jobs.rs")]
fn inherited_cron_alias_reaches_a_file_module(#[case] declaration: &str, #[case] file: &str) {
    let lib = format!("use vespera::cron as job;\n{declaration}\n");
    let krate = crate_with(&[
        ("lib.rs", lib.as_str()),
        (
            file,
            "use super::*;\n#[job(\"1 * * * * *\")]\npub async fn tick() {}\n",
        ),
    ]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(&[("jobs", "tick", "1 * * * * *")]));
}

/// A path of three or more segments is never vespera's `cron`, whatever the
/// imports bind (the scan itself only passes paths of at most two segments
/// on, see `cron_candidates`; this pins the wildcard arm directly).
#[test]
fn a_path_of_three_segments_is_never_the_cron_macro() {
    use super::imports::CronImports;
    let imports = CronImports::default();
    let segments: Vec<String> = ["vespera", "inner", "cron"]
        .iter()
        .map(ToString::to_string)
        .collect();
    assert!(!imports.is_cron_segments(&segments));
}

/// `use crate::*;` brings the crate ROOT's imports into a module at any depth,
/// not the enclosing module's (round-43 R43-MR5-M1). `use super::*;` keeps the
/// enclosing module's: the root's alias does not reach a grandchild through
/// its parent that does not import it.
#[rstest]
#[case::crate_glob_reaches_the_root_through_a_module(
    r#"use vespera::cron as job; mod a { mod b { use crate::*; #[job("1 * * * * *")] pub async fn tick() {} } }"#,
    &[("a::b", "tick", "1 * * * * *")]
)]
#[case::super_glob_does_not_reach_past_its_parent(
    r#"use vespera::cron as job; mod a { mod b { use super::*; #[job("1 * * * * *")] pub async fn tick() {} } }"#,
    &[]
)]
#[case::crate_glob_reaches_the_root_crate_alias(
    r#"use vespera as v; mod a { mod b { use crate::*; #[v::cron("1 * * * * *")] pub async fn tick() {} } }"#,
    &[("a::b", "tick", "1 * * * * *")]
)]
#[case::crate_glob_keeps_the_root_foreign_cron(
    r#"use other::cron; mod a { mod b { use crate::*; #[cron("1 * * * * *")] pub async fn tick() {} } }"#,
    &[]
)]
fn crate_glob_inherits_the_crate_root_imports(
    #[case] source: &str,
    #[case] expected_jobs: &[(&str, &str, &str)],
) {
    let _externs = with_other_extern();
    let krate = crate_with(&[("lib.rs", source)]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(expected_jobs));
}

/// The R43-MR5-M1 scenario across a file module: `lib.rs` binds the alias and
/// declares `mod a;`, whose inline `mod b` globs the crate root.
#[test]
fn crate_glob_in_a_file_module_reaches_the_root_alias() {
    let krate = crate_with(&[
        ("lib.rs", "use vespera::cron as job;\nmod a;\n"),
        (
            "a.rs",
            "pub mod b { use crate::*; #[job(\"1 * * * * *\")] pub async fn tick() {} }\n",
        ),
    ]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(&[("a::b", "tick", "1 * * * * *")]));
}

/// A child module that imports the parent's cron alias by name (`use
/// super::job;`, `use super::job as j;`, `use crate::job;`) binds it, so its
/// `#[job]` is scheduled (round-45 R45-MR5-M1), inline or in a file.
#[rstest]
#[case::inline_by_name(
    r#"use vespera::cron as job; mod jobs { use super::job; #[job("1 * * * * *")] pub async fn tick() {} }"#,
    &[("jobs", "tick", "1 * * * * *")]
)]
#[case::inline_renamed(
    r#"use vespera::cron as job; mod jobs { use super::job as j; #[j("1 * * * * *")] pub async fn tick() {} }"#,
    &[("jobs", "tick", "1 * * * * *")]
)]
#[case::inline_from_the_crate_root(
    r#"use vespera::cron as job; mod jobs { use crate::job; #[job("1 * * * * *")] pub async fn tick() {} }"#,
    &[("jobs", "tick", "1 * * * * *")]
)]
#[case::foreign_alias_is_not_inherited_by_name(
    r#"use other::cron as job; mod jobs { use super::job; #[job("1 * * * * *")] pub async fn tick() {} }"#,
    &[]
)]
#[case::unknown_name_is_not_an_alias(
    r#"use vespera::cron; mod jobs { use super::missing; #[missing("1 * * * * *")] pub async fn tick() {} }"#,
    &[]
)]
fn parent_alias_imported_by_name_reaches_the_child(
    #[case] source: &str,
    #[case] expected_jobs: &[(&str, &str, &str)],
) {
    let _externs = with_other_extern();
    let krate = crate_with(&[("lib.rs", source)]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(expected_jobs));
}

/// The same by-name import from a file module (`mod jobs;`).
#[rstest]
#[case::by_name("use super::job;", "job")]
#[case::renamed("use super::job as j;", "j")]
#[case::from_the_crate_root("use crate::job;", "job")]
// Whitespace other than a space after the `use` keyword (R55-MR5-L1).
#[case::after_a_newline("use\nsuper::job;", "job")]
#[case::after_a_tab("use\tcrate::job;", "job")]
fn parent_alias_imported_by_name_reaches_a_file_module(#[case] import: &str, #[case] attr: &str) {
    let krate = crate_with(&[
        ("lib.rs", "use vespera::cron as job;\nmod jobs;\n"),
        (
            "jobs.rs",
            &format!("{import}\n#[{attr}(\"1 * * * * *\")]\npub async fn tick() {{}}\n"),
        ),
    ]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(&[("jobs", "tick", "1 * * * * *")]));
}

/// `use super::cron;` / `use crate::cron;` bind the parent's (or the crate
/// root's) bare `cron`, so the child's bare `#[cron]` is the same macro: a
/// foreign one is not vespera's (round-45 R45-MR5-L1), a vespera one is.
#[rstest]
#[case::foreign_parent_cron(
    r#"use other::cron; mod jobs { use super::cron; #[cron("1 * * * * *")] pub async fn tick() {} }"#,
    &[]
)]
#[case::foreign_parent_cron_renamed(
    r#"use other::cron; mod jobs { use super::cron as job; #[job("1 * * * * *")] pub async fn tick() {} }"#,
    &[]
)]
#[case::vespera_parent_cron(
    r#"use vespera::cron; mod jobs { use super::cron; #[cron("1 * * * * *")] pub async fn tick() {} }"#,
    &[("jobs", "tick", "1 * * * * *")]
)]
#[case::vespera_parent_cron_renamed_to_itself(
    r#"use vespera::cron; mod jobs { use super::cron as cron; #[cron("1 * * * * *")] pub async fn tick() {} }"#,
    &[("jobs", "tick", "1 * * * * *")]
)]
#[case::vespera_parent_cron_renamed(
    r#"use vespera::cron; mod jobs { use super::cron as job; #[job("1 * * * * *")] pub async fn tick() {} }"#,
    &[("jobs", "tick", "1 * * * * *")]
)]
#[case::foreign_crate_root_cron(
    r#"use other::cron; mod jobs { use crate::cron; #[cron("1 * * * * *")] pub async fn tick() {} }"#,
    &[]
)]
#[case::vespera_crate_root_cron(
    r#"use vespera::cron; mod jobs { use crate::cron; #[cron("1 * * * * *")] pub async fn tick() {} }"#,
    &[("jobs", "tick", "1 * * * * *")]
)]
fn inherited_bare_cron_keeps_the_parents_foreign_state(
    #[case] source: &str,
    #[case] expected_jobs: &[(&str, &str, &str)],
) {
    let _externs = with_other_extern();
    let krate = crate_with(&[("lib.rs", source)]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(expected_jobs));
}

/// A crate alias bound in the parent (`use vespera as v;`) reaches a child that
/// imports it by name (`use super::v;`), so the child's `#[v::cron]` is a job.
#[test]
fn parent_crate_alias_imported_by_name_reaches_the_child() {
    let krate = crate_with(&[(
        "lib.rs",
        r#"use vespera as v; mod jobs { use super::v; #[v::cron("1 * * * * *")] pub async fn tick() {} }"#,
    )]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(&[("jobs", "tick", "1 * * * * *")]));
}

/// A renamed `use super::job as cron;` / `use crate::job as cron;` is an
/// explicit `cron` import, so it shadows a foreign glob beside it (R46-MR5-M1,
/// a round-45 regression: the rooted rename arm swallowed the vespera state).
#[rstest]
#[case::super_rename_beats_a_foreign_glob(
    r#"use vespera::cron as job; mod jobs { use super::job as cron; use other::*; #[cron("1 * * * * *")] pub async fn tick() {} }"#,
    &[("jobs", "tick", "1 * * * * *")]
)]
#[case::crate_rename_beats_a_foreign_glob(
    r#"use vespera::cron as job; mod jobs { use crate::job as cron; use other::*; #[cron("1 * * * * *")] pub async fn tick() {} }"#,
    &[("jobs", "tick", "1 * * * * *")]
)]
#[case::super_rename_beside_a_crate_glob(
    r#"use vespera::cron as job; mod jobs { use super::job as cron; use crate::*; #[cron("1 * * * * *")] pub async fn tick() {} }"#,
    &[("jobs", "tick", "1 * * * * *")]
)]
fn renamed_parent_import_as_cron_beats_a_glob(
    #[case] source: &str,
    #[case] expected_jobs: &[(&str, &str, &str)],
) {
    let _externs = with_other_extern();
    let krate = crate_with(&[("lib.rs", source)]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(expected_jobs));
}

/// `use super::job as cron;` binds the parent's `job` under `cron`: when that
/// `job` is another crate's cron, the child's bare `#[cron]` is not vespera's,
/// so the scan schedules nothing (the rooted rename used to claim it).
#[rstest]
#[case::foreign_parent_alias_renamed_to_cron(
    r#"use other::cron as job; mod jobs { use super::job as cron; #[cron("1 * * * * *")] pub async fn tick() {} }"#,
    &[]
)]
#[case::foreign_crate_root_alias_renamed_to_cron(
    r#"use other::cron as job; mod jobs { use crate::job as cron; #[cron("1 * * * * *")] pub async fn tick() {} }"#,
    &[]
)]
#[case::foreign_parent_alias_renamed_beside_a_vespera_glob(
    r#"use other::cron as job; mod jobs { use super::job as cron; use vespera::*; #[cron("1 * * * * *")] pub async fn tick() {} }"#,
    &[]
)]
fn renamed_parent_import_of_a_foreign_cron_is_not_vespera(
    #[case] source: &str,
    #[case] expected_jobs: &[(&str, &str, &str)],
) {
    let _externs = with_other_extern();
    let krate = crate_with(&[("lib.rs", source)]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(expected_jobs));
}

/// R80-M5-L1: an inherited `use super::job as cron;` under an undecided `#[cfg]`
/// is foreign only when nothing else decides the bare `cron`. The vespera
/// import gated by the opposite predicate is in effect in the build where the
/// inherited one is not, so its job is scheduled (the inherited rename used to
/// set `explicit_foreign` unconditionally and dropped it).
#[rstest]
#[case::undecided_inherited_foreign_loses_to_the_opposite_vespera_gate(
    r#"use other::cron as job; mod jobs { #[cfg(feature = "x")] use super::job as cron; #[cfg(not(feature = "x"))] use vespera::cron; #[cron("1 * * * * *")] pub async fn tick() {} }"#,
    &[("jobs", "tick", "1 * * * * *")]
)]
#[case::undecided_inherited_foreign_alone_stays_foreign(
    r#"use other::cron as job; mod jobs { #[cfg(feature = "x")] use super::job as cron; #[cron("1 * * * * *")] pub async fn tick() {} }"#,
    &[]
)]
#[case::ungated_inherited_foreign_beats_an_undecided_vespera_import(
    r#"use other::cron as job; mod jobs { use super::job as cron; #[cfg(feature = "x")] use vespera::cron; #[cron("1 * * * * *")] pub async fn tick() {} }"#,
    &[]
)]
fn undecided_inherited_cron_rename_is_conditionally_foreign(
    #[case] source: &str,
    #[case] expected_jobs: &[(&str, &str, &str)],
) {
    let _externs = with_other_extern();
    let krate = crate_with(&[("lib.rs", source)]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(expected_jobs));
}

/// R63-MR5-L1: a raw spelling of the `cron` name (`as r#cron`) is the same
/// name as the plain one, so each guard compares the unraw identifier.
#[rstest]
#[case::raw_rename_of_vespera_cron(
    r#"use vespera::cron as r#cron; #[cron("1 * * * * *")] pub async fn tick() {}"#,
    &[("", "tick", "1 * * * * *")]
)]
#[case::raw_rename_of_foreign_cron_claims_nothing(
    r#"use other::cron as r#cron; #[cron("1 * * * * *")] pub async fn tick() {}"#,
    &[]
)]
#[case::raw_rename_of_foreign_cron_beats_a_vespera_glob(
    r#"use vespera::*; use other::cron as r#cron; #[cron("1 * * * * *")] pub async fn tick() {}"#,
    &[]
)]
#[case::child_raw_super_cron_inherits_vespera(
    r#"use vespera::cron; mod jobs { use super::cron as r#cron; #[cron("1 * * * * *")] pub async fn tick() {} }"#,
    &[("jobs", "tick", "1 * * * * *")]
)]
#[case::child_raw_crate_cron_inherits_vespera(
    r#"use vespera::cron; mod jobs { use crate::cron as r#cron; #[cron("1 * * * * *")] pub async fn tick() {} }"#,
    &[("jobs", "tick", "1 * * * * *")]
)]
#[case::child_raw_super_cron_of_a_foreign_cron_claims_nothing(
    r#"use other::cron; mod jobs { use super::cron as r#cron; #[cron("1 * * * * *")] pub async fn tick() {} }"#,
    &[]
)]
#[case::child_raw_super_job_beats_a_foreign_glob(
    r#"use vespera::cron as job; mod jobs { use super::job as r#cron; use other::*; #[cron("1 * * * * *")] pub async fn tick() {} }"#,
    &[("jobs", "tick", "1 * * * * *")]
)]
// R64-M5-L1: a raw spelling of the attribute path (`#[r#cron(..)]`) is the same
// attribute, so a late-expanding job spelled that way is still scheduled.
#[case::raw_spelled_bare_attribute(
    r#"use vespera::cron; #[r#cron("1 * * * * *")] pub async fn tick() {}"#,
    &[("", "tick", "1 * * * * *")]
)]
#[case::raw_spelled_alias_attribute(
    r#"use vespera::cron as job; #[r#job("1 * * * * *")] pub async fn tick() {}"#,
    &[("", "tick", "1 * * * * *")]
)]
#[case::raw_spelled_crate_path_attribute(
    r#"use vespera as v; #[r#v::cron("1 * * * * *")] pub async fn tick() {}"#,
    &[("", "tick", "1 * * * * *")]
)]
fn raw_spelled_cron_imports_match_the_plain_spelling(
    #[case] source: &str,
    #[case] expected_jobs: &[(&str, &str, &str)],
) {
    let _externs = with_other_extern();
    let krate = crate_with(&[("lib.rs", source)]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(expected_jobs));
}

/// R48-MR5-L1: a `use` item under a `#[cfg]` decides what a bare `#[cron]`
/// names only where that gate can compile it. A statically false gate binds
/// nothing; an undecided one loses to a vespera `cron` import in effect.
#[rstest]
#[case::statically_false_foreign_import_binds_nothing(
    r#"#[cfg(any())] use other::cron; #[cron("1 * * * * *")] pub async fn tick() {}"#,
    &[("", "tick", "1 * * * * *")]
)]
#[case::statically_false_foreign_renamed_binds_nothing(
    r#"#[cfg(any())] use other::job as cron; #[cron("1 * * * * *")] pub async fn tick() {}"#,
    &[("", "tick", "1 * * * * *")]
)]
#[case::undecided_foreign_loses_to_an_ungated_vespera_import(
    r#"#[cfg(feature = "x")] use other::cron; use vespera::cron; #[cron("1 * * * * *")] pub async fn tick() {}"#,
    &[("", "tick", "1 * * * * *")]
)]
#[case::undecided_foreign_and_vespera_gates_pick_vespera(
    r#"#[cfg(feature = "x")] use other::cron; #[cfg(not(feature = "x"))] use vespera::cron; #[cron("1 * * * * *")] pub async fn tick() {}"#,
    &[("", "tick", "1 * * * * *")]
)]
#[case::undecided_foreign_alone_stays_foreign(
    r#"#[cfg(feature = "x")] use other::cron; #[cron("1 * * * * *")] pub async fn tick() {}"#,
    &[]
)]
#[case::ungated_foreign_import_beats_an_undecided_vespera_import(
    r#"use other::cron; #[cfg(feature = "x")] use vespera::cron; #[cron("1 * * * * *")] pub async fn tick() {}"#,
    &[]
)]
#[case::statically_active_gate_is_an_ungated_import(
    r#"#[cfg(all())] use other::cron; use vespera::cron; #[cron("1 * * * * *")] pub async fn tick() {}"#,
    &[]
)]
fn cfg_gated_use_items_decide_the_bare_cron_by_their_gate(
    #[case] source: &str,
    #[case] expected_jobs: &[(&str, &str, &str)],
) {
    let _externs = with_other_extern();
    let krate = crate_with(&[("lib.rs", source)]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(expected_jobs));
}

/// `use v::cron as job;` names vespera's `cron` when `v` is an alias of the
/// vespera crate: in the module itself, or one it inherits (`use super::v;`,
/// `use crate::v;`). Before R51-MR5-L1 the rename was not recorded, so the job
/// was never scheduled.
#[rstest]
#[case::crate_alias_of_this_module(
    r#"use vespera as v; use v::cron as job; #[job("1 * * * * *")] pub async fn tick() {}"#,
    &[("", "tick", "1 * * * * *")]
)]
#[case::crate_alias_inherited_by_name(
    r#"use vespera as v; mod jobs { use super::v; use v::cron as job; #[job("1 * * * * *")] pub async fn tick() {} }"#,
    &[("jobs", "tick", "1 * * * * *")]
)]
#[case::crate_alias_from_the_crate_root(
    r#"use vespera as v; mod jobs { use crate::v; use v::cron as job; #[job("1 * * * * *")] pub async fn tick() {} }"#,
    &[("jobs", "tick", "1 * * * * *")]
)]
#[case::grouped_crate_alias_rename(
    r#"use vespera as v; use v::{cron as job}; #[job("1 * * * * *")] pub async fn tick() {}"#,
    &[("", "tick", "1 * * * * *")]
)]
#[case::unknown_root_is_not_the_crate(
    r#"use w::cron as job; #[job("1 * * * * *")] pub async fn tick() {}"#,
    &[]
)]
#[case::self_rename_of_the_crate(
    r#"use vespera::{self as v}; #[v::cron("1 * * * * *")] pub async fn tick() {}"#,
    &[("", "tick", "1 * * * * *")]
)]
#[case::leading_colon_self_rename_of_the_crate(
    r#"use ::vespera::{self as v}; #[v::cron("1 * * * * *")] pub async fn tick() {}"#,
    &[("", "tick", "1 * * * * *")]
)]
#[case::self_rename_of_a_crate_alias(
    r#"use vespera as v; use v::{self as w}; #[w::cron("1 * * * * *")] pub async fn tick() {}"#,
    &[("", "tick", "1 * * * * *")]
)]
#[case::self_rename_inherited_by_name(
    r#"use vespera::{self as v}; mod jobs { use super::v; #[v::cron("1 * * * * *")] pub async fn tick() {} }"#,
    &[("jobs", "tick", "1 * * * * *")]
)]
#[case::self_rename_of_a_foreign_crate_is_not_vespera(
    r#"use other::{self as o}; #[o::cron("1 * * * * *")] pub async fn tick() {}"#,
    &[]
)]
// R66-MR5-L1: with no `--extern` list an explicit `use v::cron;` through a
// vespera alias (its own or inherited) is vespera's `cron`, as `use v::cron as
// job;` already is.
#[case::explicit_import_through_a_self_rename_of_the_crate(
    r#"use vespera::{self as v}; use v::cron; #[cron("1 * * * * *")] pub async fn tick() {}"#,
    &[("", "tick", "1 * * * * *")]
)]
#[case::explicit_import_through_an_inherited_crate_alias(
    r#"use vespera as v; mod jobs { use super::v; use v::cron; #[cron("1 * * * * *")] pub async fn tick() {} }"#,
    &[("jobs", "tick", "1 * * * * *")]
)]
#[case::explicit_import_through_an_inherited_self_rename(
    r#"use vespera::{self as v}; mod jobs { use super::v; use v::cron; #[cron("1 * * * * *")] pub async fn tick() {} }"#,
    &[("jobs", "tick", "1 * * * * *")]
)]
#[case::explicit_import_of_a_foreign_crate_stays_foreign(
    r#"use other::cron; #[cron("1 * * * * *")] pub async fn tick() {}"#,
    &[]
)]
fn renamed_cron_import_through_a_crate_alias(
    #[case] source: &str,
    #[case] expected_jobs: &[(&str, &str, &str)],
) {
    let krate = crate_with(&[("lib.rs", source)]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(expected_jobs));
}

/// R53-MR5-L1: a renamed `cron` import through a local module (or through a
/// `crate::` path into one) binds the alias the way the unrenamed form
/// (`use macros::cron;`) already did, so the job is scheduled.
#[rstest]
#[case::local_module_path("use macros::cron as job;")]
#[case::crate_rooted_module_path("use crate::macros::cron as job;")]
fn renamed_cron_import_through_a_local_module_is_vespera(#[case] import: &str) {
    let lib = format!("mod macros;\n{import}\n#[job(\"1 * * * * *\")]\npub async fn tick() {{}}\n");
    let krate = crate_with(&[
        ("lib.rs", lib.as_str()),
        ("macros.rs", "pub use vespera::cron;\n"),
    ]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(&[("", "tick", "1 * * * * *")]));
}

/// R54-MR5-L1: a crate alias of another crate (`use other as v;`,
/// `use other::{self as v};`, `use other::sub as v;`) is foreign, so
/// `use v::cron as job;` through it names that crate's `cron` and is not a
/// job. These run with the compiler's `--extern` list (the real build), so
/// the foreign test is the extern one rather than the empty-list fallback.
#[rstest]
#[case::crate_alias_of_another_crate(
    r#"use other as v; use v::cron as job; #[job("1 * * * * *")] pub async fn tick() {}"#,
    &[]
)]
#[case::grouped_self_alias_of_another_crate(
    r#"use other::{self as o}; use o::cron as job; #[job("1 * * * * *")] pub async fn tick() {}"#,
    &[]
)]
#[case::module_alias_of_another_crate(
    r#"use other::sub as v; use v::cron as job; #[job("1 * * * * *")] pub async fn tick() {}"#,
    &[]
)]
#[case::foreign_crate_alias_inherited_by_name(
    r#"use other as v; mod jobs { use super::v; use v::cron as job; #[job("1 * * * * *")] pub async fn tick() {} }"#,
    &[]
)]
#[case::self_rename_of_a_foreign_crate_is_not_vespera(
    r#"use other::{self as o}; #[o::cron("1 * * * * *")] pub async fn tick() {}"#,
    &[]
)]
fn foreign_crate_alias_rename_is_not_vespera_cron(
    #[case] source: &str,
    #[case] expected_jobs: &[(&str, &str, &str)],
) {
    let _externs = with_other_extern();
    let krate = crate_with(&[("lib.rs", source)]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(expected_jobs));
}

/// R54-MR5-L1 (real-build twin of `unknown_root_is_not_the_crate`): under the
/// `--extern` list a first segment that no extern names and the module
/// declares (`mod w;`) is this crate's, so its re-exported `cron` is vespera's.
#[test]
fn local_module_root_under_the_extern_list_is_the_crate() {
    let _externs = with_other_extern();
    let lib = "mod w;\nuse w::cron as job;\n#[job(\"1 * * * * *\")]\npub async fn tick() {}\n";
    let krate = crate_with(&[("lib.rs", lib), ("w.rs", "pub use vespera::cron;\n")]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(&[("", "tick", "1 * * * * *")]));
}

/// R60-MR5-L1: a crate alias chained through another one is bound whatever the
/// `use` order (rustc accepts both). The reversed chain used to drop the job
/// from the scan, and so did the IDE variant (no `--extern` list) of a cron
/// alias of a crate alias defined by a later `use`.
#[rstest]
#[case::reversed_crate_alias_chain(
    r#"use v::{self as w}; use vespera::{self as v}; #[w::cron("1 * * * * *")] pub async fn tick() {}"#,
    true,
    &[("", "tick", "1 * * * * *")]
)]
#[case::cron_alias_of_a_later_crate_alias(
    r#"use vespera::{self as v}; use v::cron as job; #[job("1 * * * * *")] pub async fn tick() {}"#,
    false,
    &[("", "tick", "1 * * * * *")]
)]
#[case::cron_alias_of_a_later_crate_alias_under_externs(
    r#"use vespera::{self as v}; use v::cron as job; #[job("1 * * * * *")] pub async fn tick() {}"#,
    true,
    &[("", "tick", "1 * * * * *")]
)]
#[case::chain_through_a_foreign_crate_stays_foreign(
    r#"use other::{self as o}; use o::{self as p}; use p::cron as job; #[job("1 * * * * *")] pub async fn tick() {}"#,
    true,
    &[]
)]
#[case::chain_through_a_foreign_crate_stays_foreign_bare(
    r#"use other::{self as o}; use o::{self as p}; use p::cron; #[cron("1 * * * * *")] pub async fn tick() {}"#,
    true,
    &[]
)]
#[case::path_through_a_foreign_crate_alias_is_not_a_job(
    r#"use other::{self as o}; use o::{self as p}; #[p::cron("1 * * * * *")] pub async fn tick() {}"#,
    true,
    &[]
)]
#[case::foreign_alias_of_alias_renamed_cron_is_not_vespera(
    r#"use other as v; use v as w; use w::cron as job; #[job("1 * * * * *")] pub async fn tick() {}"#,
    true,
    &[]
)]
#[case::foreign_alias_of_alias_bare_cron_is_foreign(
    r#"use other as v; use v as w; use w::cron; #[cron("1 * * * * *")] pub async fn tick() {}"#,
    true,
    &[]
)]
#[case::foreign_alias_of_alias_path_is_not_a_job(
    r#"use other as v; use v as w; #[w::cron("1 * * * * *")] pub async fn tick() {}"#,
    true,
    &[]
)]
#[case::crate_alias_of_alias_path_is_a_job(
    r#"use vespera as v; use v as w; #[w::cron("1 * * * * *")] pub async fn tick() {}"#,
    false,
    &[("", "tick", "1 * * * * *")]
)]
#[case::crate_alias_of_alias_bare_cron_is_a_job(
    r#"use vespera as v; use v as w; use w::cron; #[cron("1 * * * * *")] pub async fn tick() {}"#,
    false,
    &[("", "tick", "1 * * * * *")]
)]
#[case::self_rename_of_a_foreign_alias_is_not_vespera(
    r#"use other as v; use v::{self as w}; use w::cron as job; #[job("1 * * * * *")] pub async fn tick() {}"#,
    true,
    &[]
)]
fn crate_alias_chains_resolve_in_any_use_order(
    #[case] source: &str,
    #[case] under_externs: bool,
    #[case] expected_jobs: &[(&str, &str, &str)],
) {
    let _externs = under_externs.then(with_other_extern);
    let krate = crate_with(&[("lib.rs", source)]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(expected_jobs));
}

/// `v = { package = "vespera" }`: the compiler gets `--extern v=libvespera`, so
/// `#[v::cron(..)]` in a module the scan reads is vespera's `cron` with no `use`
/// item binding `v` (R65-MR5-L2). A `v` that is not the vespera crate is not.
#[rstest]
#[case::renamed_vespera_dependency("v=/deps/libvespera.rlib", true)]
#[case::renamed_foreign_dependency("v=/deps/libother.rlib", false)]
fn renamed_vespera_dependency_names_the_cron_macro(
    #[case] extern_arg: &str,
    #[case] vespera: bool,
) {
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        format!("rustc\n--extern\n{extern_arg}"),
    );
    let krate = crate_with(&[
        ("lib.rs", "mod jobs;\n"),
        (
            "jobs.rs",
            "#[v::cron(\"1 * * * * *\")]\npub async fn tick() {}\n",
        ),
    ]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    let expected_jobs: &[(&str, &str, &str)] = if vespera {
        &[("jobs", "tick", "1 * * * * *")]
    } else {
        &[]
    };
    assert_eq!(placed(&jobs), expected(expected_jobs));
}

/// R67-M5-L1: `use <root>::{self as cron};` binds a module named `cron` (the
/// type namespace), not the `cron` macro, so it neither shadows a glob's
/// `cron` nor makes a bare `#[cron]` vespera's.
#[rstest]
#[case::inherited_module_alias_keeps_the_glob_cron(
    "use vespera::cron;\nmod jobs {\n    use super::{self as cron};\n    use super::*;\n    #[cron(\"1 * * * * *\")]\n    pub async fn tick() {}\n}\n",
    &[("jobs", "tick", "1 * * * * *")]
)]
#[case::vespera_module_alias_keeps_a_foreign_glob_cron(
    "use other::*;\nuse vespera::{self as cron};\n#[cron(\"1 * * * * *\")]\npub async fn tick() {}\n",
    &[]
)]
fn self_module_alias_named_cron_is_not_a_cron_import(
    #[case] source: &str,
    #[case] expected_rows: &[(&str, &str, &str)],
) {
    let krate = crate_with(&[("lib.rs", source)]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(expected_rows));
}

/// R94-MR5-M1: `#[macros::cron(..)]` names vespera's `cron` when the crate-local
/// module `macros` re-exports it (`pub use vespera::cron;`), at the root, in a
/// child module and in a file module. A module that re-exports another crate's
/// `cron` claims nothing, and so does a path whose module the crate does not
/// declare.
#[rstest]
#[case::root_module(
    "mod macros { pub use vespera::cron; }\n#[macros::cron(\"1 * * * * *\")]\npub async fn tick() {}\n",
    &[("", "tick", "1 * * * * *")]
)]
#[case::root_module_renamed_reexport(
    "mod macros { pub use vespera::cron as job; }\n#[macros::cron(\"1 * * * * *\")]\npub async fn tick() {}\n",
    &[]
)]
#[case::root_module_renamed_reexport_used_by_new_name(
    "mod macros { pub use vespera::cron as job; }\n#[macros::job(\"1 * * * * *\")]\npub async fn tick() {}\n",
    &[("", "tick", "1 * * * * *")]
)]
#[case::named_import_of_a_module_alias_is_a_documented_limit(
    "mod macros { pub use vespera::cron as job; }\nuse macros::job;\n#[job(\"1 * * * * *\")]\npub async fn tick() {}\n",
    &[]
)]
#[case::root_module_reexport_of_inherited_cron(
    "use vespera::cron;\nmod macros { pub use super::cron; }\n#[macros::cron(\"1 * * * * *\")]\npub async fn tick() {}\n",
    &[("", "tick", "1 * * * * *")]
)]
#[case::root_module_reexport_of_inherited_foreign_cron_is_not_vespera(
    "use other::cron;\nmod macros { pub use super::cron; }\n#[macros::cron(\"1 * * * * *\")]\npub async fn tick() {}\n",
    &[]
)]
#[case::self_path_to_cron_import(
    "use vespera::cron;\n#[self::cron(\"1 * * * * *\")]\npub async fn tick() {}\n",
    &[("", "tick", "1 * * * * *")]
)]
#[case::self_path_to_renamed_cron_import(
    "use vespera::cron as job;\n#[self::job(\"1 * * * * *\")]\npub async fn tick() {}\n",
    &[("", "tick", "1 * * * * *")]
)]
#[case::crate_path_at_the_root(
    "use vespera::cron;\n#[crate::cron(\"1 * * * * *\")]\npub async fn tick() {}\n",
    &[("", "tick", "1 * * * * *")]
)]
#[case::crate_path_from_a_child_module(
    "use vespera::cron;\nmod jobs {\n    #[crate::cron(\"1 * * * * *\")]\n    pub async fn tick() {}\n}\n",
    &[("jobs", "tick", "1 * * * * *")]
)]
#[case::child_module(
    "mod jobs { pub mod macros { pub use vespera::cron; } #[macros::cron(\"1 * * * * *\")] pub async fn tick() {} }\n",
    &[("jobs", "tick", "1 * * * * *")]
)]
#[case::foreign_reexport_is_not_vespera(
    "mod macros { pub use other::cron; }\n#[macros::cron(\"1 * * * * *\")]\npub async fn tick() {}\n",
    &[]
)]
#[case::undeclared_module_claims_nothing(
    "#[macros::cron(\"1 * * * * *\")]\npub async fn tick() {}\n",
    &[]
)]
#[case::self_module_is_not_resolved_here(
    "use other::cron;\n#[self::cron(\"1 * * * * *\")]\npub async fn tick() {}\n",
    &[]
)]
fn cron_through_a_crate_local_module_follows_its_reexport(
    #[case] source: &str,
    #[case] expected_rows: &[(&str, &str, &str)],
) {
    let _externs = with_other_extern();
    let krate = crate_with(&[("lib.rs", source)]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(expected_rows));
}

/// The file-module form of the root positive case (`mod macros;`).
#[test]
fn cron_through_a_file_module_macros_follows_its_reexport() {
    let _externs = with_other_extern();
    let krate = crate_with(&[
        (
            "lib.rs",
            "mod macros;\n#[macros::cron(\"1 * * * * *\")]\npub async fn tick() {}\n",
        ),
        ("macros.rs", "pub use vespera::cron;\n"),
    ]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(placed(&jobs), expected(&[("", "tick", "1 * * * * *")]));
}
