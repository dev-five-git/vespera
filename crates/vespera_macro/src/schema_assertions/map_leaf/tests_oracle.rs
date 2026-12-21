//! The rustc oracle: a differential test of `map_leaf` against rustc itself (test-only).
//!
//! The generator (`tests_oracle/gen.rs`) makes random module layouts around one
//! `Map` / `JsonValue` field, each under a `#[derive(Schema)]`-shaped struct. Per case:
//!
//! - **vespera**: the same classifiers the derive runs for that field (the leaf
//!   push of `schema_assertions`, the inherited-name refusal, the exemption rules),
//!   fed the batch file's real bindings: `Exempt`, `Asserted`, `Plain` (neither
//!   exempt nor asserted: the type conversion documents it) or `Refused`.
//! - **rustc**: the batch is type-checked once per build (`--cfg test` on and off)
//!   against fake `serde_json` / `sea_orm` crates, with a probe that requires the
//!   field to be serde_json's map or value. The probe's `E0308` means `Other`, no
//!   error means `Serde`, any other error in the case means `Invalid` (no constraint).
//!   A build where the derive is `#[cfg]`-gated out is skipped.
//!
//! Rules (owner decision: never silently wrong): an `Exempt` case must be `Serde`
//! and a `Plain` one `Other` in every build where the derive exists, or rustc
//! rejects the case. A `Refused` case that rustc accepts with one meaning in every
//! build is an over-refusal. An `Asserted` case that rustc accepts as `Serde` fails
//! to compile (loud, counted as an over-refusal). Silent disagreements are minimised
//! by greedy node deletion, one rustc batch per round; over-refusals are printed as
//! generated (minimising them only costs time, they never fail the run).
//!
//! Runtime: `VESPERA_ORACLE_CASES` (default [`DEFAULT_CASES`]), `VESPERA_ORACLE_SEED`
//! (decimal), `VESPERA_ORACLE_SKIP=1` (skip; without it a missing rustc
//! fails the test). `RUSTC` names the compiler, else `rustc` on `PATH`.
//! `VESPERA_ORACLE_KEEP=1` keeps the
//! scratch batches of a failed run for inspection.
//!
//! The first hunts found four root causes, all fixed (R111): a crate glob read as bare
//! `Map` / `JsonValue`, a cfg-gated serde_json alias beside a std alias, and a serde_json
//! glob that a fn body shadows a module alias with. Any silent disagreement now fails the run.

mod generate;
mod rustc;

use std::cell::{Cell, LazyCell};
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use proc_macro2::Span;
use syn::Type;

use super::inherited::InheritedNames;
use super::use_tree::module_of;
use super::{
    AliasReader, BareImports, CrateAliasImport, DeriveSite, bare_names_at, drop_generic_aliases,
    expand_std_aliases, is_serde_json_map_leaf, memoized_collector, resolve_bare_leaf,
    through_crate_alias,
};
use crate::schema_assertions::{
    is_bare_json_value_leaf, is_serde_json_value_leaf, push_inherited_errors, push_leaf_assertions,
};
use generate::{Case, CaseLines, Rng};
use rustc::{ErrorAt, Fakes};

/// The cases of a default run. The seed is fixed ([`DEFAULT_SEED`]), so the
/// run is the same on every machine: 400 cases (three rustc batches) are a
/// slice of it that reaches every path of this file. The build in which no
/// error of a batch can be trusted, so each case is judged alone, first
/// appears in the third batch: 200 and 300 cases leave it unrun, which the
/// 100 % line coverage gate does not accept. Measured on a 24-core Windows
/// host: 3 s on its own, about 20 s when the whole unit-test binary runs
/// beside it (its rustc batches then share the cores with 9000 tests). The
/// whole hunt (`VESPERA_ORACLE_CASES=2500`) runs weekly and on demand in the
/// `Fuzz` workflow, which gates nothing.
const DEFAULT_CASES: u64 = 400;
/// The seed of a default run.
const DEFAULT_SEED: u64 = 0x5EED_0A1E;
/// Cases per rustc batch.
const BATCH: usize = 150;
/// Representatives minimised per finding key.
const PER_KEY: usize = 40;

/// vespera's answer for one field of one derive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    /// Exempt as serde_json's map / value (documented as a bare JSON object or value).
    Exempt,
    /// Not exempt, and asserted as a custom type (`T: Schema`).
    Asserted,
    /// Not exempt and not asserted: the conversion documents the real type.
    Plain,
    /// Refused with a compile error (an inherited name).
    Refused,
}

/// rustc's answer for one field in one build.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Rv {
    Serde,
    Other,
    /// Rejected: the first errors, for the report.
    Invalid(String),
}

/// The two builds: the label and whether `test` is set.
const BUILDS: [(&str, bool); 2] = [("test", true), ("not test", false)];

/// vespera's verdict and rustc's per-build answers for one case.
#[derive(Clone, Debug)]
struct CaseReport {
    verdict: Verdict,
    /// Per build (see [`BUILDS`]); `None` where the derive is `#[cfg]`-gated out.
    builds: [Option<Rv>; 2],
}

/// One finding of a case: a `key` such as `exempt-but-other@test`, and whether it is
/// a silent disagreement (the others are loud or over-refusals).
#[derive(Clone, Debug)]
struct Finding {
    key: String,
    silent: bool,
}

/// vespera's verdict for the field `ty` of the derive `name` in `path`: the same
/// steps as `emit_field_assertions` / `push_leaf_assertions`, with the file's
/// bindings read from `path` (the macro reads them from its call-site file).
fn vespera_verdict(path: &Path, index: usize, field_ty: &Type, is_map: bool) -> Verdict {
    let site = DeriveSite::named(&format!("Page_{index}"));
    // The field type as the derive stores it: its bare names rewritten (`resolve_file_aliases`).
    let ty = &resolve_bare_leaf(field_ty, Some(path), &[], &site);
    let generics: HashSet<String> = HashSet::new();
    let bare: BareImports = {
        let (file, site) = (path.to_path_buf(), site.clone());
        LazyCell::new(Box::new(move || bare_names_at(Some(&file), Some(&site))))
    };
    let aliases: CrateAliasImport = {
        let (file, site, generics) = (path.to_path_buf(), site.clone(), generics.clone());
        LazyCell::new(Box::new(move || {
            let collector = memoized_collector(Some(&file));
            let scopes = collector.scopes_of(&site);
            drop_generic_aliases(collector.crate_aliases(scopes.as_deref()), &generics)
        }) as AliasReader)
    };
    // The derive's inherited names, read as `call_site_inherited` reads them.
    let inherited: InheritedNames = {
        let (file, site) = (path.to_path_buf(), site.clone());
        LazyCell::new(Box::new(move || {
            let collector = memoized_collector(Some(&file));
            let scopes = collector.scopes_of(&site).unwrap_or_default();
            scopes.last().map_or_else(Vec::new, |deepest| {
                collector
                    .inherited_aliases(module_of(deepest))
                    .into_iter()
                    .chain(collector.undecided_glob_names(&scopes))
                    .collect()
            })
        }))
    };
    let mut blocks = Vec::new();
    if push_inherited_errors(ty, &generics, &inherited, &mut blocks) {
        return Verdict::Refused;
    }
    push_leaf_assertions(
        ty,
        Span::call_site(),
        &generics,
        &bare,
        &aliases,
        &mut blocks,
    );
    let expanded = expand_std_aliases(ty, &aliases);
    let resolved = through_crate_alias(&expanded, &aliases);
    let exempt = if is_map {
        is_serde_json_map_leaf(&resolved, &bare)
    } else {
        is_serde_json_value_leaf(&resolved) || is_bare_json_value_leaf(&resolved, &bare)
    };
    if exempt {
        Verdict::Exempt
    } else if blocks.is_empty() {
        Verdict::Plain
    } else {
        Verdict::Asserted
    }
}

/// rustc's answer for one case in one build: `Other` when the only error of the case
/// is the probe's `E0308`, `Serde` when it has no error, `Invalid` otherwise.
fn judge(errors: &[ErrorAt], lines: &CaseLines) -> Rv {
    let inside: Vec<&ErrorAt> = errors
        .iter()
        .filter(|error| (lines.first..=lines.last).contains(&error.line))
        .collect();
    if inside.is_empty() {
        return Rv::Serde;
    }
    if inside
        .iter()
        .all(|error| error.line == lines.probe && error.code.as_deref() == Some("E0308"))
    {
        return Rv::Other;
    }
    Rv::Invalid(
        inside
            .iter()
            .map(|error| {
                format!(
                    "{} line {}: {}",
                    error.code.as_deref().unwrap_or("-"),
                    error.line,
                    error.message
                )
            })
            .collect::<Vec<_>>()
            .join("; "),
    )
}

/// The findings of one case (see [`Finding`]).
fn findings(report: &CaseReport) -> Vec<Finding> {
    // (vespera's verdict, rustc's class, key prefix, silent): one row per disagreement shape.
    const RULES: &[(Verdict, &str, &str, bool)] = &[
        (Verdict::Exempt, "other", "exempt-but-other", true),
        (Verdict::Plain, "serde", "plain-but-serde", true),
        (Verdict::Asserted, "serde", "asserted-but-serde", false),
    ];
    let per_build = BUILDS.iter().enumerate().flat_map(|(slot, (label, _))| {
        let answer = report.builds[slot].as_ref().map_or("none", class);
        RULES
            .iter()
            .filter(move |(verdict, rv, _, _)| *verdict == report.verdict && *rv == answer)
            .map(move |(_, _, prefix, silent)| Finding {
                key: format!("{prefix}@{label}"),
                silent: *silent,
            })
    });
    // A refusal that rustc accepts with one meaning in every build is an over-refusal.
    let answers: Vec<&str> = report.builds.iter().flatten().map(class).collect();
    let consistent = answers
        .first()
        .copied()
        .filter(|first| *first != "invalid" && answers.iter().all(|answer| answer == first));
    let refused = (report.verdict == Verdict::Refused)
        .then_some(consistent)
        .flatten()
        .map(|meaning| Finding {
            key: format!("over-refused-{meaning}"),
            silent: false,
        });
    per_build.chain(refused).collect()
}

/// The class of rustc's answer, as the [`findings`] rules name it.
fn class(rv: &Rv) -> &'static str {
    match rv {
        Rv::Serde => "serde",
        Rv::Other => "other",
        Rv::Invalid(_) => "invalid",
    }
}

/// The run's counts.
#[derive(Default)]
struct Stats {
    cases: usize,
    invalid_builds: usize,
    exempt: usize,
    asserted: usize,
    plain: usize,
    refused: usize,
    /// Cases a refusal of which rustc accepts one meaning in every build.
    over_refused: usize,
    /// Cases asserted as a custom type that rustc accepts as serde_json's (a compile error).
    loud: usize,
    /// Cases with a silent disagreement in some build.
    silent: usize,
}

impl Stats {
    fn tally(&mut self, report: &CaseReport) {
        self.cases += 1;
        self.invalid_builds += report
            .builds
            .iter()
            .flatten()
            .filter(|rv| matches!(rv, Rv::Invalid(_)))
            .count();
        match report.verdict {
            Verdict::Exempt => self.exempt += 1,
            Verdict::Asserted => self.asserted += 1,
            Verdict::Plain => self.plain += 1,
            Verdict::Refused => self.refused += 1,
        }
        let found = findings(report);
        self.silent += usize::from(found.iter().any(|f| f.silent));
        if found
            .iter()
            .any(|f| !f.silent && f.key.starts_with("over-refused"))
        {
            self.over_refused += 1;
        }
        if found
            .iter()
            .any(|f| !f.silent && !f.key.starts_with("over-refused"))
        {
            self.loud += 1;
        }
    }
}

/// One disagreement, minimised.
struct Disagreement {
    key: String,
    /// The minimised case as vespera sees it (with the derive attribute).
    source: String,
    report: CaseReport,
}

/// The shared state of one run: the compiler, the fake crates, and the scratch root.
struct Oracle {
    rustc: OsString,
    fakes: Fakes,
    root: PathBuf,
    batches: Cell<usize>,
}

impl Drop for Oracle {
    fn drop(&mut self) {
        if std::env::var_os("VESPERA_ORACLE_KEEP").is_none() {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

/// A fresh scratch directory of `oracle`.
fn next_dir(oracle: &Oracle) -> Result<PathBuf, String> {
    let number = oracle.batches.get();
    oracle.batches.set(number + 1);
    let dir = oracle.root.join(format!("batch-{number}"));
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

/// The error codes that cannot hide other name errors. rustc stops reporting name
/// errors once an import fails (`E0432`, `E0364`, ...), so a batch with any other
/// error is not judged as a whole (see [`judge_build`]).
const TRUSTED: &[&str] = &["E0308", "E0425", "E0412"];

fn in_case(error: &ErrorAt, lines: &CaseLines) -> bool {
    (lines.first..=lines.last).contains(&error.line)
}

fn is_trusted(error: &ErrorAt) -> bool {
    error
        .code
        .as_deref()
        .is_some_and(|code| TRUSTED.contains(&code))
}

/// Fails unless the batch was type-checked as a whole: its sentinel error is there (rustc
/// reached type checking) and no error lies outside the cases (a generator bug).
fn require_sentinel(errors: &[ErrorAt], spans: &[CaseLines], dir: &Path) -> Result<(), String> {
    let sentinel = errors
        .iter()
        .any(|e| e.line == generate::SENTINEL_LINE && e.code.as_deref() == Some("E0308"));
    let stray: Vec<&str> = errors
        .iter()
        .filter(|e| e.line != generate::SENTINEL_LINE && !spans.iter().any(|l| in_case(e, l)))
        .map(|e| e.message.as_str())
        .collect();
    let summary: Vec<String> = errors
        .iter()
        .map(|e| format!("{:?} line {}: {}", e.code, e.line, e.message))
        .collect();
    let problem = format!(
        "rustc did not check a batch cleanly (sentinel found: {sentinel}; stray errors: {stray:?}; kept in {}): {}",
        dir.display(),
        summary.join(" | ")
    );
    (sentinel && stray.is_empty()).then_some(()).ok_or(problem)
}

/// rustc's answer for each of `indices` (cases of `cases`) in one build.
///
/// The cases are type-checked together. When every error of the batch is a trusted
/// one, each case is judged from it. Otherwise the cases with an untrusted error are
/// judged apart (recursively, one by one when all of them are), and the rest are
/// checked again without them: rustc's suppression of name errors after a failed
/// import is then no longer able to hide a result.
fn judge_build(
    oracle: &Oracle,
    cases: &[Case],
    mut pending: Vec<usize>,
    test_build: bool,
) -> Result<BTreeMap<usize, Rv>, String> {
    let mut results = BTreeMap::new();
    while !pending.is_empty() {
        let subset: Vec<Case> = pending.iter().map(|&index| cases[index].clone()).collect();
        let (text, spans) = generate::render_batch(&subset, false);
        let dir = next_dir(oracle)?;
        let src = dir.join("batch.rs");
        fs::write(&src, text).map_err(|e| e.to_string())?;
        let errors = rustc::compile(&oracle.rustc, &dir, &src, &oracle.fakes, test_build)?;
        require_sentinel(&errors, &spans, &dir)?;
        let untrusted: Vec<usize> = pending
            .iter()
            .zip(&spans)
            .filter(|(_, lines)| {
                errors
                    .iter()
                    .any(|error| in_case(error, lines) && !is_trusted(error))
            })
            .map(|(&index, _)| index)
            .collect();
        if untrusted.is_empty() {
            for (&index, lines) in pending.iter().zip(&spans) {
                results.insert(index, judge(&errors, lines));
            }
            break;
        }
        if untrusted.len() == pending.len() {
            for &index in &pending {
                let alone = judge_alone(oracle, &cases[index], test_build)?;
                results.insert(index, alone);
            }
            break;
        }
        results.extend(judge_build(oracle, cases, untrusted.clone(), test_build)?);
        pending.retain(|index| !untrusted.contains(index));
    }
    Ok(results)
}

/// rustc's answer for one case compiled on its own (no other case can hide an error).
fn judge_alone(oracle: &Oracle, case: &Case, test_build: bool) -> Result<Rv, String> {
    let (text, spans) = generate::render_batch(std::slice::from_ref(case), false);
    let dir = next_dir(oracle)?;
    let src = dir.join("batch.rs");
    fs::write(&src, text).map_err(|e| e.to_string())?;
    let errors = rustc::compile(&oracle.rustc, &dir, &src, &oracle.fakes, test_build)?;
    require_sentinel(&errors, &spans, &dir)?;
    Ok(judge(&errors, &spans[0]))
}

/// Checks `cases` and reports vespera's and rustc's verdicts for each.
fn check_batch(oracle: &Oracle, cases: &[Case]) -> Result<Vec<CaseReport>, String> {
    let dir = next_dir(oracle)?;
    let (vespera_text, _) = generate::render_batch(cases, true);
    let vespera_src: &Path = &dir.join("vespera.rs");
    fs::write(vespera_src, vespera_text).map_err(|e| e.to_string())?;
    let mut builds: Vec<[Option<Rv>; 2]> = vec![[None, None]; cases.len()];
    for (slot, (_, test_build)) in BUILDS.iter().enumerate() {
        let active: Vec<usize> = (0..cases.len())
            .filter(|&index| cases[index].derive_active(*test_build))
            .collect();
        for (index, rv) in judge_build(oracle, cases, active, *test_build)? {
            builds[index][slot] = Some(rv);
        }
    }
    let mut reports = Vec::with_capacity(cases.len());
    for (index, case) in cases.iter().enumerate() {
        let ty: Type = syn::parse_str(case.field.ty()).expect("a generated field type parses");
        let is_map = case.field.is_map();
        reports.push(CaseReport {
            verdict: vespera_verdict(vespera_src, index, &ty, is_map),
            builds: builds[index].clone(),
        });
    }
    Ok(reports)
}

/// Greedy minimisation: while some single node deletion keeps `key`, take the first
/// one. Each round checks every deletion in one batch.
/// The batch checker is a parameter (a test seam: a passing run never has a silent
/// disagreement to minimise, so the rustc-backed caller is never run by the tests).
fn minimise_by(
    case: &Case,
    key: &str,
    mut check: impl FnMut(&[Case]) -> Result<Vec<CaseReport>, String>,
) -> Result<(Case, CaseReport), String> {
    let mut current = case.clone();
    let mut report = check(std::slice::from_ref(&current))?.remove(0);
    loop {
        let mut paths = Vec::new();
        generate::removal_paths(&current.root, &mut Vec::new(), &mut paths);
        let candidates: Vec<Case> = paths
            .iter()
            .map(|path| {
                let mut candidate = current.clone();
                generate::remove_at(&mut candidate.root, path);
                candidate
            })
            .collect();
        let reports = check(&candidates)?;
        let hit = reports
            .iter()
            .position(|candidate| findings(candidate).iter().any(|f| f.key == key));
        let Some(hit) = hit else {
            break;
        };
        current = candidates[hit].clone();
        report = reports[hit].clone();
    }
    Ok((current, report))
}

/// The whole run: generate, check in batches, tally, and minimise the representatives.
struct Outcome {
    stats: Stats,
    /// Silent disagreements, one per distinct minimised source.
    silent: Vec<Disagreement>,
    /// A few minimised over-refusals per key.
    over_refusals: Vec<Disagreement>,
}

/// The case a finding reports: a silent disagreement is minimised (`minimise`
/// runs rustc once per node deletion), an over-refusal is reported as generated.
fn reported<C: Clone, R: Clone>(
    is_silent: bool,
    case: &C,
    case_report: &R,
    minimise: impl FnOnce() -> Result<(C, R), String>,
) -> Result<(C, R), String> {
    if is_silent {
        minimise()
    } else {
        Ok((case.clone(), case_report.clone()))
    }
}

/// [`reported`] of one finding, minimised through `oracle` when it is silent.
fn reported_case(
    oracle: &Oracle,
    key: &str,
    is_silent: bool,
    case: &Case,
    case_report: &CaseReport,
) -> Result<(Case, CaseReport), String> {
    reported(is_silent, case, case_report, || {
        minimise_by(case, key, |cases| check_batch(oracle, cases))
    })
}

fn hunt(seed: u64, count: u64) -> Result<Outcome, String> {
    let rustc = std::env::var_os("RUSTC").unwrap_or(OsString::from("rustc"));
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let root = std::env::temp_dir().join(format!("vespera-oracle-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let fakes = rustc::build_fakes(&rustc, &root.join("fakes"))?;
    let oracle = Oracle {
        rustc,
        fakes,
        root,
        batches: Cell::new(0),
    };
    let mut rng = Rng::new(seed);
    let cases: Vec<Case> = (0..count).map(|_| generate::gen_case(&mut rng)).collect();
    let mut stats = Stats::default();
    let mut representatives: BTreeMap<String, Vec<(Case, CaseReport)>> = BTreeMap::new();
    for chunk in cases.chunks(BATCH) {
        let reports = check_batch(&oracle, chunk)?;
        for (case, report) in chunk.iter().zip(reports) {
            stats.tally(&report);
            for finding in findings(&report) {
                let reps = representatives.entry(finding.key).or_default();
                if reps.len() < PER_KEY {
                    reps.push((case.clone(), report.clone()));
                }
            }
        }
    }
    let mut silent: Vec<Disagreement> = Vec::new();
    let mut over_refusals: Vec<Disagreement> = Vec::new();
    for (key, seen) in &representatives {
        let is_silent = findings_silent(key);
        for (case, case_report) in seen.iter().take(if is_silent { PER_KEY } else { 3 }) {
            // Only a silent disagreement fails the run, so only it is minimised
            // (one rustc round per node deletion, several per representative). An
            // over-refusal is printed as generated: the agreement check is the same.
            let (minimal, report) = reported_case(&oracle, key, is_silent, case, case_report)?;
            let source = generate::render_case(&minimal, 0, true).join("\n");
            let found = Disagreement {
                key: key.clone(),
                source,
                report,
            };
            let (bucket, cap) = if is_silent {
                (&mut silent, usize::MAX)
            } else {
                (&mut over_refusals, 3)
            };
            if bucket.iter().filter(|o| o.key == *key).count() < cap
                && !bucket.iter().any(|known| known.source == found.source)
            {
                bucket.push(found);
            }
        }
    }
    Ok(Outcome {
        stats,
        silent,
        over_refusals,
    })
}

/// Whether a finding key is a silent disagreement (see [`Finding::silent`]).
fn findings_silent(key: &str) -> bool {
    key.starts_with("exempt-but-other") || key.starts_with("plain-but-serde")
}

fn describe(found: &Disagreement) -> String {
    format!(
        "{} (verdict {:?}; rustc test-build {:?}, plain-build {:?})\n{}",
        found.key,
        found.report.verdict,
        found.report.builds[0],
        found.report.builds[1],
        found.source
    )
}

/// A decimal env var, `default` when unset or unparsable.
fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .unwrap_or_default()
        .trim()
        .parse()
        .unwrap_or(default)
}

#[test]
fn map_leaf_agrees_with_rustc_on_generated_cases() {
    let count = env_u64("VESPERA_ORACLE_CASES", DEFAULT_CASES);
    let seed = env_u64("VESPERA_ORACLE_SEED", DEFAULT_SEED);
    let skip = std::env::var("VESPERA_ORACLE_SKIP").unwrap_or_default() == "1";
    let outcome = (!skip).then(|| {
        hunt(seed, count)
            .expect("the rustc oracle could not run (set VESPERA_ORACLE_SKIP=1 to skip)")
    });
    if let Some(outcome) = outcome {
        check_outcome(seed, &outcome);
    }
}

/// Prints the run's counts and over-refusals, and fails on any silent disagreement.
fn check_outcome(seed: u64, outcome: &Outcome) {
    let stats = &outcome.stats;
    println!(
        "rustc oracle: seed {seed:#x}, {} cases, {} invalid builds; vespera exempt {}, asserted {}, plain {}, refused {}; over-refused cases {} (asserted-but-serde cases {}); cases with a silent disagreement {}",
        stats.cases,
        stats.invalid_builds,
        stats.exempt,
        stats.asserted,
        stats.plain,
        stats.refused,
        stats.over_refused,
        stats.loud,
        stats.silent,
    );
    for found in &outcome.over_refusals {
        println!("over-refusal {}", describe(found));
    }
    let silent: Vec<String> = outcome.silent.iter().map(describe).collect();
    assert!(
        outcome.silent.is_empty(),
        "{} silent disagreement(s) with rustc:\n{}",
        silent.len(),
        silent.join("\n\n")
    );
}

#[test]
fn both_renderings_of_a_batch_share_their_lines() {
    let mut rng = Rng::new(DEFAULT_SEED);
    let cases: Vec<Case> = (0..200).map(|_| generate::gen_case(&mut rng)).collect();
    let (vespera, spans) = generate::render_batch(&cases, true);
    let (rustc, rustc_spans) = generate::render_batch(&cases, false);
    assert_eq!(vespera.lines().count(), rustc.lines().count());
    assert_eq!(spans.len(), rustc_spans.len());
    for (index, (lines, rustc_lines)) in spans.iter().zip(&rustc_spans).enumerate() {
        assert_eq!(
            (lines.first, lines.last, lines.probe),
            (rustc_lines.first, rustc_lines.last, rustc_lines.probe)
        );
        assert!(
            lines.probe > lines.first && lines.probe <= lines.last,
            "case {index}"
        );
        let probe = vespera.lines().nth(lines.probe - 1).unwrap_or_default();
        assert!(
            probe.contains(&format!("fn __probe_{index}(")),
            "case {index}: {probe}"
        );
        assert!(
            !rustc
                .lines()
                .nth(lines.probe - 1)
                .unwrap_or_default()
                .contains("derive(Schema)")
        );
    }
}

/// A silent disagreement is the one case minimised; an over-refusal keeps the
/// case it was generated as, and the minimiser is never asked for it.
#[test]
fn only_a_silent_disagreement_is_minimised() {
    use std::cell::Cell;
    let asked = Cell::new(false);
    let minimised = reported(true, &"generated", &1, || {
        asked.set(true);
        Ok(("minimal", 2))
    });
    assert_eq!(minimised, Ok(("minimal", 2)));
    assert!(asked.get());

    asked.set(false);
    let kept = reported(false, &"generated", &1, || panic!("minimised"));
    assert_eq!(kept, Ok(("generated", 1)));
    assert!(!asked.get());
}

/// Whether a line with `text` is in `nodes` (or in a nested scope of them).
fn holds_line(nodes: &[generate::Node], text: &str) -> bool {
    nodes.iter().any(|node| match node {
        generate::Node::Line { text: line, .. } => *line == text,
        generate::Node::Mod { body, .. } | generate::Node::Block { body, .. } => {
            holds_line(body, text)
        }
        generate::Node::Derive { .. } => false,
    })
}

/// The minimiser deletes every node whose deletion keeps the key, one batch per
/// round, and stops at the first round where no single deletion keeps it. The
/// fake checker keeps the key while the `JsonValue` line is in the case.
#[test]
fn minimise_deletes_every_node_that_keeps_the_key() {
    use generate::{Field, Gate, Node};
    const KEEP: &str = "pub struct JsonValue;";
    let line = |text: &'static str, binds: &'static [&'static str]| Node::Line {
        gate: Gate::Always,
        text,
        binds,
        glob: false,
    };
    let case = Case {
        field: Field::Json,
        root: vec![
            line("pub struct Map<K, V>(pub K, pub V);", &["Map"]),
            Node::Mod {
                gate: Gate::Always,
                body: vec![line(KEEP, &["JsonValue"]), line("use self::inner::*;", &[])],
            },
            Node::Derive { gate: Gate::Always },
        ],
    };

    let keeps = CaseReport {
        verdict: Verdict::Exempt,
        builds: [Some(Rv::Other), None],
    };
    let passes = CaseReport {
        verdict: Verdict::Plain,
        builds: [None, None],
    };
    let mut rounds = 0;
    let (minimal, report) = minimise_by(&case, "exempt-but-other@test", |cases| {
        rounds += 1;
        Ok(cases
            .iter()
            .map(|candidate| {
                if holds_line(&candidate.root, KEEP) {
                    keeps.clone()
                } else {
                    passes.clone()
                }
            })
            .collect())
    })
    .unwrap();

    // Round 1 deletes the `Map` line (the first candidate that keeps the key), round 2
    // the glob, round 3 finds no deletion that keeps it: the `Mod` with the
    // `JsonValue` line and the derive remain.
    assert_eq!(minimal.root.len(), 2);
    assert!(matches!(&minimal.root[0], Node::Mod { body, .. } if body.len() == 1));
    assert!(holds_line(&minimal.root, KEEP));
    assert!(minimal.derive_active(true), "the derive is never deleted");
    assert!(
        findings(&report)
            .iter()
            .any(|f| f.key == "exempt-but-other@test" && f.silent)
    );
    assert_eq!(
        rounds, 4,
        "the case itself, then three rounds of candidates"
    );
}

/// A checker error ends the minimisation with that error.
#[test]
fn minimise_reports_a_checker_failure() {
    let case = Case {
        field: generate::Field::Json,
        root: vec![generate::Node::Derive {
            gate: generate::Gate::Always,
        }],
    };
    let failed = minimise_by(&case, "exempt-but-other@test", |_| {
        Err("rustc missing".to_owned())
    });
    assert_eq!(failed.err().as_deref(), Some("rustc missing"));
}
