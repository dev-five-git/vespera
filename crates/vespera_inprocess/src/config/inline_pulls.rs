//! The inline-pull budget knob of the bidirectional streaming request body
//! (`streaming/inline_pull.rs`).  Split out of `config.rs` to keep that file
//! within the 1000-line source cap; same resolution policy as every other
//! knob there (setter > env var > default, then process-fixed via
//! `OnceLock`, an invalid env value warns once and falls back to the default).

use std::sync::OnceLock;

use super::read_env_clamped;

/// Default cap on inline request-body pulls per bidirectional dispatch (3:
/// two chunks plus the pull that observes the end of the body).
pub const DEFAULT_STREAMING_INLINE_PULLS: usize = 3;

/// Largest accepted cap (with the default 256 KiB chunk: 1 GiB pulled on the
/// caller thread).  Also what keeps a budget inside the body's `u16` counter.
const MAX_STREAMING_INLINE_PULLS: usize = 4096;

static STREAMING_INLINE_PULLS: OnceLock<usize> = OnceLock::new();

/// Cap on the request-body pulls a bidirectional streaming dispatch may run
/// **inline** on the thread that drives it, before the request producer
/// (blocking thread, channel, producer slot) takes over.  `0` disables the
/// inline fast path: every pull goes through the producer.
///
/// Resolution: [`set_streaming_inline_pulls`] >
/// `VESPERA_STREAMING_INLINE_PULLS` env var >
/// [`DEFAULT_STREAMING_INLINE_PULLS`] (3).  Clamped to `0..=4096`.
///
/// The budget of one request body is derived from this cap and the request's
/// declared `Content-Length`:
///
/// * no (or an unusable) `Content-Length`: `min(cap, 3)`;
/// * a declared length of `len` bytes: `min(cap, max(3, ceil(len / chunk) + 1))`
///   with `chunk` = [`crate::streaming_chunk_bytes`] — one pull per chunk plus
///   the one that observes the end, so with a cap that large a body of known
///   length never starts the producer at all.
///
/// So the default keeps today's three pulls, a larger cap only ever applies to
/// bodies that declare their length, and a smaller one (down to `0`) applies
/// to every body.
///
/// **Raise it only when handlers do not time their own body reads.**  An
/// inline pull blocks the driving thread inside the body's `poll_frame`, so a
/// timer the handler races against a body read (`tokio::time::timeout(d,
/// body.frame())`, a `select!` against a `sleep`) cannot fire while the host
/// source blocks.  With the default this holds for the first three reads; with
/// a cap of `n` it holds for up to `n` reads of a body that declares its
/// length — i.e. for the whole upload once `n` covers it.  Setting `0` removes
/// the caveat entirely (at the cost of the producer start for small bodies);
/// a [`crate::dispatch_timeout`] disables inline pulls as well.
#[must_use]
#[inline]
pub fn streaming_inline_pulls() -> usize {
    *STREAMING_INLINE_PULLS.get_or_init(|| {
        read_env_clamped(
            "VESPERA_STREAMING_INLINE_PULLS",
            DEFAULT_STREAMING_INLINE_PULLS,
            0,
            MAX_STREAMING_INLINE_PULLS,
        )
    })
}

/// Override the inline-pull cap **before the first bidirectional streaming
/// dispatch** (see [`streaming_inline_pulls`]).  Clamped to `0..=4096`.
/// Returns `false` when the value was already fixed.
pub fn set_streaming_inline_pulls(pulls: usize) -> bool {
    STREAMING_INLINE_PULLS
        .set(pulls.min(MAX_STREAMING_INLINE_PULLS))
        .is_ok()
}

/// The inline-pull budget of one request body: see
/// [`streaming_inline_pulls`] for the rule.  `declared_len` is the request's
/// `Content-Length` when it declares a usable one, `chunk` the streaming chunk
/// size, `cap` the configured cap.
pub fn inline_pull_budget(declared_len: Option<u64>, chunk: usize, cap: usize) -> u16 {
    let wanted = declared_len.map_or(DEFAULT_STREAMING_INLINE_PULLS, |len| {
        let chunks = len.div_ceil(u64::try_from(chunk.max(1)).unwrap_or(u64::MAX));
        usize::try_from(chunks)
            .unwrap_or(usize::MAX)
            .saturating_add(1)
            .max(DEFAULT_STREAMING_INLINE_PULLS)
    });
    u16::try_from(wanted.min(cap).min(MAX_STREAMING_INLINE_PULLS)).unwrap_or(u16::MAX)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::super::parse_config_value;
    use super::{
        DEFAULT_STREAMING_INLINE_PULLS, MAX_STREAMING_INLINE_PULLS, inline_pull_budget,
        set_streaming_inline_pulls, streaming_inline_pulls,
    };

    const CHUNK: usize = 256 * 1024;

    #[rstest]
    // The default cap keeps three pulls whatever the request declares.
    #[case::default_unknown(None, 3, 3)]
    #[case::default_small(Some(64), 3, 3)]
    #[case::default_large(Some(64 * 1024 * 1024), 3, 3)]
    // A raised cap applies only to a declared length: chunks + the end probe.
    #[case::raised_unknown(None, 64, 3)]
    #[case::raised_empty(Some(0), 64, 3)]
    #[case::raised_one_chunk(Some(CHUNK as u64), 64, 3)]
    #[case::raised_three_chunks(Some(3 * CHUNK as u64), 64, 4)]
    #[case::raised_partial_chunk(Some(4 * CHUNK as u64 + 1), 64, 6)]
    #[case::raised_capped(Some(1 << 30), 64, 64)]
    #[case::huge_length(Some(u64::MAX), 4096, 4096)]
    // A lowered cap applies to every body; zero turns the fast path off.
    #[case::lowered_unknown(None, 1, 1)]
    #[case::lowered_known(Some(10 * CHUNK as u64), 2, 2)]
    #[case::off_unknown(None, 0, 0)]
    #[case::off_known(Some(64), 0, 0)]
    fn budget_follows_the_declared_length_up_to_the_cap(
        #[case] declared: Option<u64>,
        #[case] cap: usize,
        #[case] expected: u16,
    ) {
        assert_eq!(inline_pull_budget(declared, CHUNK, cap), expected);
    }

    /// A zero chunk size (never configured: the knob is clamped to 4 KiB)
    /// cannot divide by zero, and an out-of-range cap stays inside the counter.
    #[test]
    fn budget_is_total_for_degenerate_inputs() {
        assert_eq!(inline_pull_budget(Some(10), 0, 64), 11);
        assert_eq!(inline_pull_budget(Some(u64::MAX), 1, usize::MAX), 4096);
    }

    /// The rule, against an oracle in `u128` arithmetic, over lengths around
    /// every chunk multiple, chunk sizes down to one byte and caps from off
    /// to past the maximum: the budget never exceeds the cap or the maximum,
    /// an undeclared length never gets more than the default, and a declared
    /// one gets exactly its chunks plus the end probe when the cap allows.
    #[test]
    fn budget_matches_the_rule_for_every_length_around_a_chunk_edge() {
        let lengths = (0..=40_u64)
            .flat_map(|chunks| {
                [
                    chunks * 4096,
                    chunks * 4096 + 1,
                    (chunks * 4096).saturating_sub(1),
                ]
            })
            .chain([u64::MAX, u64::MAX - 1, 1 << 40]);
        for len in lengths {
            for chunk in [1_usize, 2, 4095, 4096, 4097, 1 << 20, usize::MAX] {
                for cap in [0_usize, 1, 2, 3, 4, 7, 41, 4096, 4097, usize::MAX] {
                    let chunks = u128::from(len).div_ceil(chunk as u128);
                    let wanted = (chunks + 1).max(3);
                    let expected = wanted.min(cap as u128).min(4096);
                    assert_eq!(
                        u128::from(inline_pull_budget(Some(len), chunk, cap)),
                        expected,
                        "len {len}, chunk {chunk}, cap {cap}"
                    );
                    assert_eq!(
                        usize::from(inline_pull_budget(None, chunk, cap)),
                        cap.min(DEFAULT_STREAMING_INLINE_PULLS)
                    );
                }
            }
        }
    }

    #[rstest]
    #[case::absent(None, DEFAULT_STREAMING_INLINE_PULLS)]
    #[case::invalid(Some("many"), DEFAULT_STREAMING_INLINE_PULLS)]
    #[case::off(Some("0"), 0)]
    #[case::explicit(Some(" 17 "), 17)]
    #[case::clamped(Some("1000000"), MAX_STREAMING_INLINE_PULLS)]
    fn inline_pulls_env_policy(#[case] raw: Option<&str>, #[case] expected: usize) {
        assert_eq!(
            parse_config_value(
                "VESPERA_STREAMING_INLINE_PULLS",
                raw,
                DEFAULT_STREAMING_INLINE_PULLS,
                0,
                MAX_STREAMING_INLINE_PULLS
            ),
            expected
        );
    }

    /// Process-global `OnceLock`: run in a child process so the setter cannot
    /// race other unit tests that read the default.
    #[test]
    #[cfg_attr(miri, ignore = "re-executes the test binary as a child process")]
    fn setter_is_first_wins_and_clamped() {
        const CHILD_ENV: &str = "VESPERA_INLINE_PULLS_SETTER_TEST_CHILD";
        if std::env::var_os(CHILD_ENV).is_none() {
            crate::test_child::run_isolated(
                "config::inline_pulls::tests::setter_is_first_wins_and_clamped",
                CHILD_ENV,
                &[],
                &[],
            );
            return;
        }
        assert!(set_streaming_inline_pulls(1_000_000));
        assert_eq!(streaming_inline_pulls(), MAX_STREAMING_INLINE_PULLS);
        assert!(!set_streaming_inline_pulls(1));
    }

    /// The env var name at the call site feeds the getter.
    #[test]
    #[cfg_attr(miri, ignore = "re-executes the test binary as a child process")]
    fn env_override_reaches_the_getter() {
        const CHILD_ENV: &str = "VESPERA_INLINE_PULLS_ENV_TEST_CHILD";
        if std::env::var_os(CHILD_ENV).is_none() {
            crate::test_child::run_isolated(
                "config::inline_pulls::tests::env_override_reaches_the_getter",
                CHILD_ENV,
                &[("VESPERA_STREAMING_INLINE_PULLS", "9")],
                &[],
            );
            return;
        }
        assert_eq!(streaming_inline_pulls(), 9);
    }
}
