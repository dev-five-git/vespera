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

/// One report line per counter.
pub fn report_lines() -> impl Iterator<Item = String> {
    std::iter::once("[vespera-profile] Process-wide counters (all threads):".to_string()).chain(
        Counter::ALL
            .iter()
            .map(|counter| format!("  {}: {}", counter.label(), get(*counter))),
    )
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
        assert_eq!(lines.len(), COUNT + 1);
        assert!(lines[0].starts_with("[vespera-profile] Process-wide"));
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with("  crate-root parses (lib_declares_mod): ")),
            "{lines:?}"
        );
    }
}
