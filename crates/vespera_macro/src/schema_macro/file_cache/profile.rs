//! Process-global profiling counters, printed by `VESPERA_PROFILE=1`.
//!
//! The per-thread counters of [`super::FileCache`] see only the thread that
//! prints them: the parallel `vespera!` workers, and every reader outside the
//! file cache (fallback parses, the crate-layout probes, the storage filters),
//! were invisible. These counters are plain relaxed atomics shared by every
//! thread of the process; an increment is the only cost when profiling is off.

use std::sync::atomic::{AtomicUsize, Ordering};

macro_rules! counters {
    ($($name:ident => $label:literal,)*) => {
        /// One profiled event.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Counter {
            $(#[doc = $label] $name,)*
        }

        impl Counter {
            /// Every counter, in report order.
            pub const ALL: &'static [Self] = &[$(Self::$name,)*];

            /// The report label.
            pub const fn label(self) -> &'static str {
                match self {
                    $(Self::$name => $label,)*
                }
            }
        }
    };
}

counters! {
    Stat => "fs::metadata (file fingerprints)",
    Read => "fs::read_to_string (file contents)",
    Canonicalize => "Path::canonicalize",
    CurrentDir => "env::current_dir",
    LocalFile => "Span::local_file (bridge round trips)",
    FullParse => "full AST parses (file cache)",
    ShallowParse => "shallow AST parses (file cache)",
    FallbackParse => "fallback parses (with_fallback_parse)",
    LayoutParse => "crate-root parses (lib_declares_mod)",
    StorageParse => "storage filter parses (macro_storage)",
    StructParse => "struct definition parses",
    DerivedCompute => "derived computes",
    DerivedHit => "derived hits",
    TrackedMiss => "Tracked invalidations",
    CrateFingerprint => "crate fingerprint computes",
    CrateFingerprintHit => "crate fingerprint memo hits",
    LayoutFor => "layout_for computes",
    CrateLayout => "crate_layout calls",
    PathLookupHit => "struct / FK lookup hits",
    PathLookupMiss => "struct / FK lookup misses",
    DepsReplayed => "tracked deps replayed / recorded",
    SharedCompute => "shared tracked values computed (module scopes, declared modules)",
    SharedHit => "shared tracked values served from another thread",
    PersistedHit => "persisted storage verdicts reused",
    PersistedMiss => "persisted storage verdicts recomputed",
}

const COUNT: usize = Counter::ALL.len();

static COUNTS: [AtomicUsize; COUNT] = [const { AtomicUsize::new(0) }; COUNT];

/// Count one `counter` event.
pub fn bump(counter: Counter) {
    add(counter, 1);
}

/// Count `amount` `counter` events.
pub fn add(counter: Counter, amount: usize) {
    COUNTS[counter as usize].fetch_add(amount, Ordering::Relaxed);
}

/// The current value of `counter` (every thread's events so far).
pub fn get(counter: Counter) -> usize {
    COUNTS[counter as usize].load(Ordering::Relaxed)
}

/// `Span::call_site().local_file()`, counted (each call is a round trip
/// through the compiler bridge).
pub fn local_file() -> Option<std::path::PathBuf> {
    bump(Counter::LocalFile);
    proc_macro2::Span::call_site().local_file()
}

/// One macro entry point whose expansions are timed ([`time`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Macro {
    DeriveSchema,
    Route,
    SchemaType,
    Schema,
    Vespera,
    ExportApp,
    Cron,
}

impl Macro {
    const ALL: [Self; 7] = [
        Self::DeriveSchema,
        Self::Route,
        Self::SchemaType,
        Self::Schema,
        Self::Vespera,
        Self::ExportApp,
        Self::Cron,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::DeriveSchema => "#[derive(Schema)]",
            Self::Route => "#[route]",
            Self::SchemaType => "schema_type!",
            Self::Schema => "schema!",
            Self::Vespera => "vespera!",
            Self::ExportApp => "export_app!",
            Self::Cron => "#[cron]",
        }
    }
}

/// Per [`Macro`]: expansions and their summed wall time (nanoseconds).
static EXPANSIONS: [(AtomicUsize, std::sync::atomic::AtomicU64); 7] =
    [const { (AtomicUsize::new(0), std::sync::atomic::AtomicU64::new(0)) }; 7];

/// Whether `VESPERA_PROFILE` is set (read once per process outside tests).
pub fn enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let compute = || crate::env_access::var("VESPERA_PROFILE").is_ok();
    cfg!(test)
        .then(compute)
        .unwrap_or_else(|| *ENABLED.get_or_init(compute))
}

/// Times one expansion of a macro until dropped (nothing when profiling is
/// off: no clock read).
pub struct Timed(Option<(Macro, std::time::Instant)>);

impl Drop for Timed {
    fn drop(&mut self) {
        if let Some((which, start)) = self.0.take() {
            let (calls, nanos) = &EXPANSIONS[which as usize];
            calls.fetch_add(1, Ordering::Relaxed);
            let elapsed = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
            nanos.fetch_add(elapsed, Ordering::Relaxed);
        }
    }
}

/// Start timing one expansion of `which` (see [`Timed`]).
pub fn time(which: Macro) -> Timed {
    Timed(enabled().then(|| (which, std::time::Instant::now())))
}

/// One report line per counter, then the expansion totals per macro.
pub fn report_lines() -> impl Iterator<Item = String> {
    std::iter::once("[vespera-profile] Process-wide counters (all threads):".to_string())
        .chain(
            Counter::ALL
                .iter()
                .map(|counter| format!("  {}: {}", counter.label(), get(*counter))),
        )
        .chain(std::iter::once(
            "[vespera-profile] Macro expansions (calls, total wall ms):".to_string(),
        ))
        .chain(Macro::ALL.iter().map(|which| {
            let (calls, nanos) = &EXPANSIONS[*which as usize];
            #[allow(clippy::cast_precision_loss, reason = "a report figure")]
            let millis = nanos.load(Ordering::Relaxed) as f64 / 1e6;
            format!(
                "  {}: {} calls, {millis:.1} ms",
                which.label(),
                calls.load(Ordering::Relaxed)
            )
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_accumulate_across_threads_and_are_reported() {
        let before = get(Counter::LayoutParse);
        bump(Counter::LayoutParse);
        std::thread::spawn(|| add(Counter::LayoutParse, 2))
            .join()
            .unwrap();
        assert!(get(Counter::LayoutParse) >= before + 3);
        let lines: Vec<String> = report_lines().collect();
        assert_eq!(lines.len(), COUNT + 2 + Macro::ALL.len());
        assert!(lines[0].starts_with("[vespera-profile] Process-wide"));
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with("  crate-root parses (lib_declares_mod): ")),
            "{lines:?}"
        );
    }

    /// An expansion is timed only while `VESPERA_PROFILE` is set, and every
    /// macro gets a report line.
    #[test]
    fn expansions_are_timed_only_when_profiling() {
        let calls = || EXPANSIONS[Macro::Cron as usize].0.load(Ordering::Relaxed);
        let off = time(Macro::Cron);
        assert!(off.0.is_none(), "no clock read when off");
        drop(off);
        let _profile = crate::env_access::test_env::set_var("VESPERA_PROFILE", "1");
        let before = calls();
        drop(time(Macro::Cron));
        assert!(calls() > before);
        let lines: Vec<String> = report_lines().collect();
        for which in Macro::ALL {
            assert!(
                lines
                    .iter()
                    .any(|line| line.starts_with(&format!("  {}: ", which.label()))),
                "{lines:?}"
            );
        }
    }
}
