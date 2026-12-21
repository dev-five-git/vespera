//! Ceilings of the JNI DIRECT overflow stash (`vespera_jni`): how many
//! finished responses it keeps for a later fetch, how many bytes they may
//! hold together, and how long an unredeemed one is kept.  The stash itself
//! lives in `vespera_jni` (it is a JNI-only mechanism); its knobs live here
//! so they follow the same resolution policy as every other knob in `config`
//! (setter > env var > default, then process-fixed via `OnceLock`; an
//! invalid env value warns once and falls back to the default).

use std::sync::OnceLock;
use std::time::Duration;

use super::read_env_clamped;

/// Default ceiling on the number of stashed responses (4096).
pub const DEFAULT_DIRECT_STASH_MAX_ENTRIES: usize = 4096;
/// Largest accepted entry ceiling (`2^20`); larger values are clamped.
const DIRECT_STASH_MAX_ENTRIES_LIMIT: usize = 1 << 20;

/// The default byte ceiling is this many buffered responses
/// ([`super::max_buffered_response_bytes`]): a handful of maximal responses
/// may wait for their fetch at once, and the stash never holds more than
/// that multiple of the largest response the host is willing to buffer.
/// With the native 256 MiB response cap this is 1 GiB (the old fixed
/// ceiling); with Spring's default 64 MiB cap it is 256 MiB.
pub const DIRECT_STASH_BUFFERED_RESPONSES: usize = 4;
/// Default byte ceiling when the buffered-response cap is `0` (unlimited):
/// 1 GiB, the ceiling before it became configurable.
pub const DIRECT_STASH_FALLBACK_MAX_BYTES: usize = 1024 * 1024 * 1024;

/// Default time an unredeemed stashed response is kept (30 s).
pub const DEFAULT_DIRECT_STASH_TTL: Duration = Duration::from_secs(30);
/// Accepted TTL range in milliseconds: 100 ms to 10 minutes (clamped).
const DIRECT_STASH_TTL_MIN_MS: usize = 100;
const DIRECT_STASH_TTL_MAX_MS: usize = 10 * 60 * 1000;
const DEFAULT_DIRECT_STASH_TTL_MS: usize = 30_000;

static MAX_ENTRIES: OnceLock<usize> = OnceLock::new();
static MAX_BYTES: OnceLock<usize> = OnceLock::new();
static TTL_MS: OnceLock<usize> = OnceLock::new();

/// Ceiling on the number of responses the DIRECT overflow stash holds at
/// once (live entries are never evicted early: past it a fresh overflow is
/// refused).
///
/// Resolution: [`set_direct_stash_max_entries`] >
/// `VESPERA_DIRECT_STASH_MAX_ENTRIES` env var >
/// [`DEFAULT_DIRECT_STASH_MAX_ENTRIES`]; clamped to `1..=2^20`.
#[must_use]
#[inline]
pub fn direct_stash_max_entries() -> usize {
    *MAX_ENTRIES.get_or_init(|| {
        read_env_clamped(
            "VESPERA_DIRECT_STASH_MAX_ENTRIES",
            DEFAULT_DIRECT_STASH_MAX_ENTRIES,
            1,
            DIRECT_STASH_MAX_ENTRIES_LIMIT,
        )
    })
}

/// Override [`direct_stash_max_entries`] before its first use (clamped like
/// the env var).  Returns `false` when the value was already fixed.
pub fn set_direct_stash_max_entries(entries: usize) -> bool {
    MAX_ENTRIES
        .set(entries.clamp(1, DIRECT_STASH_MAX_ENTRIES_LIMIT))
        .is_ok()
}

/// The default byte ceiling for a buffered-response cap of `buffered_cap`
/// (see [`DIRECT_STASH_BUFFERED_RESPONSES`]; `0` = unlimited →
/// [`DIRECT_STASH_FALLBACK_MAX_BYTES`]).
#[must_use]
pub const fn default_direct_stash_max_bytes(buffered_cap: usize) -> usize {
    if buffered_cap == 0 {
        DIRECT_STASH_FALLBACK_MAX_BYTES
    } else {
        buffered_cap.saturating_mul(DIRECT_STASH_BUFFERED_RESPONSES)
    }
}

/// Ceiling on the bytes the stashed responses hold together (a response is
/// counted at its full size when its length is exact).  One response larger
/// than the ceiling is still kept when the stash is otherwise empty.
///
/// Resolution: [`set_direct_stash_max_bytes`] >
/// `VESPERA_DIRECT_STASH_MAX_BYTES` env var >
/// [`default_direct_stash_max_bytes`] of the process's
/// [`super::max_buffered_response_bytes`] (which this reads, and so fixes);
/// at least `1`.
#[must_use]
#[inline]
pub fn direct_stash_max_bytes() -> usize {
    *MAX_BYTES.get_or_init(|| {
        read_env_clamped(
            "VESPERA_DIRECT_STASH_MAX_BYTES",
            default_direct_stash_max_bytes(super::max_buffered_response_bytes()),
            1,
            usize::MAX,
        )
    })
}

/// Override [`direct_stash_max_bytes`] before its first use (`0` counts as
/// `1`).  Returns `false` when the value was already fixed.
pub fn set_direct_stash_max_bytes(bytes: usize) -> bool {
    MAX_BYTES.set(bytes.max(1)).is_ok()
}

/// How long an unredeemed stashed response is kept before it is dropped.
///
/// Resolution: [`set_direct_stash_ttl`] > `VESPERA_DIRECT_STASH_TTL_MS` env
/// var (milliseconds) > [`DEFAULT_DIRECT_STASH_TTL`] (30 s); clamped to
/// 100 ms – 10 min.
#[must_use]
#[inline]
pub fn direct_stash_ttl() -> Duration {
    let ms = *TTL_MS.get_or_init(|| {
        read_env_clamped(
            "VESPERA_DIRECT_STASH_TTL_MS",
            DEFAULT_DIRECT_STASH_TTL_MS,
            DIRECT_STASH_TTL_MIN_MS,
            DIRECT_STASH_TTL_MAX_MS,
        )
    });
    Duration::from_millis(u64::try_from(ms).unwrap_or(u64::MAX))
}

/// Override [`direct_stash_ttl`] before its first use (clamped like the env
/// var, sub-millisecond precision truncated).  Returns `false` when the
/// value was already fixed.
pub fn set_direct_stash_ttl(ttl: Duration) -> bool {
    let ms = usize::try_from(ttl.as_millis())
        .unwrap_or(usize::MAX)
        .clamp(DIRECT_STASH_TTL_MIN_MS, DIRECT_STASH_TTL_MAX_MS);
    TTL_MS.set(ms).is_ok()
}

#[cfg(test)]
mod tests {
    use super::super::parse_config_value;
    use super::*;
    use rstest::rstest;

    #[test]
    fn the_duration_and_the_millisecond_defaults_agree() {
        assert_eq!(
            Duration::from_millis(u64::try_from(DEFAULT_DIRECT_STASH_TTL_MS).unwrap()),
            DEFAULT_DIRECT_STASH_TTL
        );
    }

    #[rstest]
    #[case::unlimited(0, DIRECT_STASH_FALLBACK_MAX_BYTES)]
    #[case::native_default(256 * 1024 * 1024, 1024 * 1024 * 1024)]
    #[case::spring_default(64 * 1024 * 1024, 256 * 1024 * 1024)]
    #[case::saturates(usize::MAX, usize::MAX)]
    fn default_byte_ceiling_follows_the_buffered_response_cap(
        #[case] cap: usize,
        #[case] expected: usize,
    ) {
        assert_eq!(default_direct_stash_max_bytes(cap), expected);
    }

    #[rstest]
    #[case::absent(None, DEFAULT_DIRECT_STASH_MAX_ENTRIES)]
    #[case::invalid(Some("4k"), DEFAULT_DIRECT_STASH_MAX_ENTRIES)]
    #[case::zero(Some("0"), 1)]
    #[case::explicit(Some(" 64 "), 64)]
    #[case::clamped(Some("4000000000"), DIRECT_STASH_MAX_ENTRIES_LIMIT)]
    fn entry_ceiling_policy(#[case] raw: Option<&str>, #[case] expected: usize) {
        assert_eq!(
            parse_config_value(
                "VESPERA_DIRECT_STASH_MAX_ENTRIES",
                raw,
                DEFAULT_DIRECT_STASH_MAX_ENTRIES,
                1,
                DIRECT_STASH_MAX_ENTRIES_LIMIT
            ),
            expected
        );
    }

    /// Process-global `OnceLock`s: run in a child process so the setters
    /// cannot race other unit tests.
    #[test]
    #[cfg_attr(miri, ignore = "re-executes the test binary as a child process")]
    fn setters_are_first_wins_clamped_and_feed_the_getters() {
        const CHILD_ENV: &str = "VESPERA_DIRECT_STASH_SETTER_TEST_CHILD";
        if std::env::var_os(CHILD_ENV).is_none() {
            crate::test_child::run_isolated(
                "config::direct_stash::tests::setters_are_first_wins_clamped_and_feed_the_getters",
                CHILD_ENV,
                &[
                    ("VESPERA_DIRECT_STASH_MAX_ENTRIES", "7"),
                    ("VESPERA_DIRECT_STASH_TTL_MS", "1000"),
                ],
                &[],
            );
            return;
        }
        assert!(set_direct_stash_max_entries(0), "clamped to 1, applied");
        assert_eq!(
            direct_stash_max_entries(),
            1,
            "the setter beats the env var"
        );
        assert!(!set_direct_stash_max_entries(9));
        assert!(set_direct_stash_max_bytes(0));
        assert_eq!(direct_stash_max_bytes(), 1);
        assert!(!set_direct_stash_max_bytes(9));
        assert!(set_direct_stash_ttl(Duration::from_secs(3600)));
        assert_eq!(direct_stash_ttl(), Duration::from_secs(600), "clamped");
        assert!(!set_direct_stash_ttl(Duration::ZERO));
    }

    /// Env vars alone, and the derived byte default.
    #[test]
    #[cfg_attr(miri, ignore = "re-executes the test binary as a child process")]
    fn env_vars_and_the_derived_default_reach_the_getters() {
        const CHILD_ENV: &str = "VESPERA_DIRECT_STASH_ENV_TEST_CHILD";
        if std::env::var_os(CHILD_ENV).is_none() {
            crate::test_child::run_isolated(
                "config::direct_stash::tests::env_vars_and_the_derived_default_reach_the_getters",
                CHILD_ENV,
                &[
                    ("VESPERA_DIRECT_STASH_MAX_ENTRIES", "12"),
                    ("VESPERA_DIRECT_STASH_TTL_MS", "5"),
                    ("VESPERA_MAX_BUFFERED_RESPONSE_BYTES", "1000"),
                ],
                &["VESPERA_DIRECT_STASH_MAX_BYTES"],
            );
            return;
        }
        assert_eq!(direct_stash_max_entries(), 12);
        assert_eq!(direct_stash_ttl(), Duration::from_millis(100), "clamped up");
        assert_eq!(direct_stash_max_bytes(), 4000, "4 x the buffered cap");
    }
}
