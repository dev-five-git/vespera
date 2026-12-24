//! Sidecar of `tests.rs`: the function index a stored job without an inline
//! module reads (round-37 M5-01). A file-level declaration, an inline-module
//! one and a statically dead one must not make such a job look ambiguous.

use super::tests::{crate_with, discover};
use crate::cron_impl::StoredCronInfo;
use crate::metadata::{CronMetadata, CronOptions};

/// A stored entry for `fn_name` in `file` that records no inline module.
fn stored_at(fn_name: &str, file: &std::path::Path, expression: &str) -> StoredCronInfo {
    StoredCronInfo {
        fn_name: fn_name.to_owned(),
        expression: expression.to_owned(),
        file_path: Some(file.display().to_string()),
        inline_module: None,
        macro_call: None,
        options: CronOptions::default(),
    }
}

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

/// A file-level `tick` beside `mod a { tick }`: the inline-less stored entry
/// is the file's own job (module `""`), not an ambiguous pick between the two.
#[test]
fn stored_file_level_job_is_not_ambiguous_with_a_same_named_inline_module_fn() {
    let krate = crate_with(&[(
        "lib.rs",
        r#"
        #[cron("1 * * * * *")] pub async fn tick() {}
        pub mod a { #[cron("2 * * * * *")] pub async fn tick() {} }
        pub fn create_app() {}
        "#,
    )]);
    let src = krate.path().join("src");
    let lib = src.join("lib.rs");
    let storage = [stored_at("tick", &lib, "1 * * * * *")];
    let jobs = discover(&storage, Some(&src), Some(&lib));
    assert_eq!(
        placed(&jobs),
        expected(&[("", "tick", "1 * * * * *"), ("a", "tick", "2 * * * * *")])
    );
}

/// A statically dead `tick` never compiles, so the live one in `b` is the
/// only candidate for the inline-less stored entry (round-37 M5-01).
#[test]
fn statically_dead_same_named_declaration_does_not_make_a_stored_job_ambiguous() {
    let krate = crate_with(&[(
        "lib.rs",
        r#"
        #[cfg(any())] pub mod a { #[cron("1 * * * * *")] pub async fn tick() {} }
        pub mod b { #[cron("2 * * * * *")] pub async fn tick() {} }
        pub fn create_app() {}
        "#,
    )]);
    let src = krate.path().join("src");
    let lib = src.join("lib.rs");
    let storage = [stored_at("tick", &lib, "2 * * * * *")];
    let jobs = discover(&storage, Some(&src), Some(&lib));
    assert_eq!(placed(&jobs), expected(&[("b", "tick", "2 * * * * *")]));
}

/// The only same-named function is in one inline module: the inline-less
/// stored entry is placed there, as before the file-level index split.
#[test]
fn inline_less_stored_job_of_a_single_inline_module_function_is_placed_there() {
    let krate = crate_with(&[(
        "lib.rs",
        r#"
        pub mod a { #[cron("2 * * * * *")] pub async fn tick() {} }
        pub fn create_app() {}
        "#,
    )]);
    let src = krate.path().join("src");
    let lib = src.join("lib.rs");
    let storage = [stored_at("tick", &lib, "2 * * * * *")];
    let jobs = discover(&storage, Some(&src), Some(&lib));
    assert_eq!(placed(&jobs), expected(&[("a", "tick", "2 * * * * *")]));
}

/// Two unscoped entries of one function in one file are two
/// `macro_rules!`-generated functions in sibling inline modules (rustc keeps
/// both, see `macro_storage::register`). The scan names that ambiguity rather
/// than placing both at a module the function is not in (R51-MR2-L1).
#[test]
fn unscoped_twins_of_one_file_are_reported_as_ambiguous() {
    let krate = crate_with(&[(
        "lib.rs",
        "macro_rules! job { ($n:ident) => { #[cron(\"0 * * * * *\")] pub async fn $n() {} } }\n\
         pub mod a { job!(sweep); }\n\
         pub mod b { job!(sweep); }\n\
         pub fn create_app() {}\n",
    )]);
    let src = krate.path().join("src");
    let file = src.join("lib.rs");
    let storage = [
        stored_at("sweep", &file, "0 * * * * *"),
        stored_at("sweep", &file, "0 * * * * *"),
    ];
    let error = super::discover_cron_jobs(&storage, Some(&src), None).unwrap_err();
    assert!(
        error.contains("cron job `sweep`") && error.contains("more than one module path"),
        "{error}"
    );
}

/// A stored entry for `fn_name` in `file` that recorded the inline module it
/// was expanded in (what `cron_inline_module_of` records for a macro-generated
/// function, see the `cron_impl` tests).
fn stored_in_module(
    fn_name: &str,
    file: &std::path::Path,
    expression: &str,
    module: &str,
) -> StoredCronInfo {
    StoredCronInfo {
        inline_module: Some(module.to_owned()),
        ..stored_at(fn_name, file, expression)
    }
}

/// R52-MR5-M1: `job!(sweep)` in `pub mod a` is a `macro_rules!`-generated
/// function with no literal declaration. Its stored entry records `a`, so the
/// job is placed there, not at the crate root where `crate::sweep` does not
/// exist.
#[test]
fn macro_generated_job_is_placed_in_the_module_its_invocation_is_in() {
    let krate = crate_with(&[(
        "lib.rs",
        "macro_rules! job { ($n:ident) => { #[cron(\"0 * * * * *\")] pub async fn $n() {} } }\n\
         pub mod a { job!(sweep); }\n\
         pub fn create_app() {}\n",
    )]);
    let src = krate.path().join("src");
    let lib = src.join("lib.rs");
    let storage = [stored_in_module("sweep", &lib, "0 * * * * *", "a")];
    let jobs = discover(&storage, Some(&src), Some(&lib));
    assert_eq!(placed(&jobs), expected(&[("a", "sweep", "0 * * * * *")]));
}

/// R52-MR5-M1 collision: a macro-generated `a::sweep` beside a literal
/// `b::sweep` keeps both jobs, each in its own module (the stored entry of the
/// macro-generated one names `a`, so it is not taken for `b`'s declaration).
#[test]
fn macro_generated_job_does_not_collide_with_a_same_named_literal_job() {
    let krate = crate_with(&[(
        "lib.rs",
        "macro_rules! job { ($n:ident) => { #[cron(\"0 * * * * *\")] pub async fn $n() {} } }\n\
         pub mod a { job!(sweep); }\n\
         pub mod b { #[cron(\"2 * * * * *\")] pub async fn sweep() {} }\n\
         pub fn create_app() {}\n",
    )]);
    let src = krate.path().join("src");
    let lib = src.join("lib.rs");
    let storage = [
        stored_in_module("sweep", &lib, "0 * * * * *", "a"),
        stored_in_module("sweep", &lib, "2 * * * * *", "b"),
    ];
    let jobs = discover(&storage, Some(&src), Some(&lib));
    assert_eq!(
        placed(&jobs),
        expected(&[("a", "sweep", "0 * * * * *"), ("b", "sweep", "2 * * * * *")])
    );
}
