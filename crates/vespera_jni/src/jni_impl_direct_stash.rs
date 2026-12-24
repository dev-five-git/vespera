//! DIRECT overflow stash: keep a response that overflowed the caller's
//! direct buffer so Java can fetch (or stream) it **without re-running the
//! handler**.
//!
//! The natives here are bound to the package-private Java class
//! `com.devfive.vespera.bridge.DirectStash` (the public
//! `VesperaBridge.dispatchDirect0` keeps its exact-size, discard-on-overflow
//! contract).  They take the native ADDRESSES of the calling thread's pooled
//! direct buffers (`dispatchResumableAt0` / `fetchAt0`; see
//! [`super::run_address_symbol`] for the safety argument, and the parent
//! module's *Trust boundary of the address natives* for who may call them), so
//! the hot path makes no JNI call to resolve the buffers.
//!
//! # `dispatchResumableAt0` sentinel protocol
//!
//! Same `jint` protocol as `dispatchDirect0` — `>= 0` complete,
//! `Integer.MIN_VALUE` unrepresentable — except for an overflow: it returns
//! `-(required)` (clamped to `i32::MAX`; exact only when flagged, never
//! flagged when clamped) and writes
//! the stash handle into `out[0..9]` (an `out` below
//! `vespera_inprocess::MIN_DIRECT_OUT_BYTES` (1 KiB) is answered
//! `-(MIN_DIRECT_OUT_BYTES)` without dispatching, as in `dispatchDirect0`;
//! a handler panic's `500` wire is stashed like any response, so the handler
//! never re-runs): an 8-byte big-endian token (never `0`) followed by a
//! flags byte ([`FLAG_EXACT`], [`FLAG_STREAM`]).  The token is redeemed with
//! `fetchAt0` (copy into a larger buffer), `stream0` (header-first streaming)
//! or released with `discard0`.  An unredeemed entry is kept until it is
//! redeemed or expires after the configured TTL
//! ([`vespera_inprocess::direct_stash_ttl`], default 30 s): swept on every
//! stash access (put, fetch, stream, discard) and, while the stash holds
//! anything, by a sweeper task on the shared runtime that wakes at the
//! oldest entry's expiry (see [`arm_sweeper`]), so an abandoned response
//! does not wait for the next DIRECT overflow to be released.  A live entry
//! is never evicted early: the handler already ran for it, and evicting it
//! would turn a correct response into a failed redemption.  Only a fresh
//! stash is refused, and only past the configured ceilings
//! ([`vespera_inprocess::direct_stash_max_entries`] /
//! [`vespera_inprocess::direct_stash_max_bytes`], after the expired entries
//! are swept).  The handler has already run for a refused overflow, so it is
//! answered with a `500` wire flagged `"handler_ran":"true"`
//! ([`vespera_inprocess::handler_ran_error_wire`]): the request must not be
//! retried blindly.  One response larger than the byte ceiling is kept alone
//! when the stash is empty.  An entry is counted at its full size when its length is
//! exact (an exact-length body may sit in memory unread), else at what it
//! holds in memory (its header and the body bytes already read); see
//! `stash_cost`.  Expiry pops the expired prefix of a time-ordered index, so
//! a sweep costs O(expired), not a scan of every entry under the lock.
//!
//! # Shutdown
//!
//! A shutdown closes the gate first and drains the in-flight dispatches
//! afterwards, so a DIRECT overflow of a dispatch still running during that
//! drain is stashed normally (it still holds its lease).  Only the
//! shutdown's cleanup ([`clear_stash`], run after the drain) closes the
//! stash: it drops every entry and refuses later ones, so an overflow after
//! it answers the `handler_ran` `500` wire instead of a handle nothing would
//! release (the handler ran; its response is gone).

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::panic::AssertUnwindSafe;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use futures_util::FutureExt;
use jni::EnvUnowned;
use jni::objects::JClass;
use jni::sys::{jint, jlong};
use vespera_inprocess::{PendingDirectResponse, ResumableDirectWrite};

use super::{
    DIRECT_UNREPRESENTABLE, block_on_shared_runtime, direct_complete_code, direct_overflow_code,
    run_address_symbol, undersized_out_code,
};
use crate::jni_impl::{caught_panic_wire, guard_void_symbol};
use crate::raw_jni::LocalEnv;

/// Bytes of the stash handle written into `out` on overflow.
pub const STASH_HANDLE_LEN: usize = 9;
/// Flag: the reported required size is exact.
pub const FLAG_EXACT: u8 = 1;
/// Flag: the response is an event stream — deliver it with `stream0`.
pub const FLAG_STREAM: u8 = 2;
/// The default TTL of an unredeemed stash entry (tests; production reads
/// [`vespera_inprocess::direct_stash_ttl`]).
#[cfg(test)]
pub const STASH_TTL: Duration = vespera_inprocess::DEFAULT_DIRECT_STASH_TTL;

/// The ceilings a fresh stash must fit under and the TTL of an entry: the
/// configured ones in production ([`configured_limits`]), small ones in
/// tests.  Live entries are never evicted early, so the ceilings only refuse
/// a fresh stash; they are memory ceilings, not a working budget.  The byte
/// ceiling counts `stash_cost` (the full size of an exact-length response);
/// a fresh stash that would exceed it is refused unless the stash is empty
/// (then one response is kept alone: refusing it would lose a finished
/// response).
#[derive(Clone, Copy)]
struct Limits {
    entries: usize,
    bytes: usize,
    ttl: Duration,
}

/// The process's configured stash limits (three `OnceLock` loads; read on
/// the overflow / fetch paths only, never on a DIRECT dispatch that fits).
fn configured_limits() -> Limits {
    Limits {
        entries: vespera_inprocess::direct_stash_max_entries(),
        bytes: vespera_inprocess::direct_stash_max_bytes(),
        ttl: vespera_inprocess::direct_stash_ttl(),
    }
}

/// Why a stash was not stored.  Either way the handler already ran, so the
/// overflow is answered with a `handler_ran` `500` (see [`refusal_wire`]).
#[derive(Debug, PartialEq, Eq)]
enum Refusal {
    /// [`clear_stash`] closed the stash (shutdown).
    Closed,
    /// The configured ceilings are reached (overload).
    Full,
}

/// The wire answering a refused (or, after shutdown, lost) stashed response:
/// `500` with `"handler_ran":"true"` metadata — the request was executed, so
/// a blind retry would repeat its side effects.
fn refusal_wire(refusal: &Refusal) -> Vec<u8> {
    vespera_inprocess::handler_ran_error_wire(
        500,
        match refusal {
            Refusal::Full => {
                "the request was executed but its response could not be kept \
                 (DIRECT overflow stash full); do not retry it blindly"
            }
            Refusal::Closed => {
                "the request was executed but its response could not be kept \
                 (DIRECT overflow stash closed: the runtime is shutting down); \
                 do not retry it blindly"
            }
        },
    )
}

/// The closed [`refusal_wire`]: a stashed response the shutdown dropped
/// (`DirectStash.stream0` after the shutdown).
pub fn closed_refusal_wire() -> Vec<u8> {
    refusal_wire(&Refusal::Closed)
}

/// One stashed response: when it was stashed, the response, and the bytes
/// it was counted at (what [`Stash::held`] added for it).
type Entry = (Instant, PendingDirectResponse, usize);

/// The bytes a response is counted at against the byte ceiling.
///
/// [`PendingDirectResponse::held_bytes`] covers only the header and the body
/// bytes already read.  An exact-length body (a `Full` body, an explicit
/// `Content-Length`) that cannot fit `out` overflows **before a single frame
/// is read** (`finish_resumable`'s fast overflow), so a fully materialised
/// multi-MiB `Full` body counted as its ~200-byte header: the byte ceiling
/// then admitted up to `max entries × max_buffered_response_bytes`.  For an
/// exact-length response the whole remaining size
/// ([`PendingDirectResponse::required_bytes`]) is counted instead — exactly
/// what it holds when the body is in memory, an over-count only for a lazily
/// produced exact-length body (e.g. a file stream), which is the safe
/// direction for a memory ceiling.  A body of unknown length keeps the
/// in-memory count (its unread rest is produced on demand).
fn stash_cost(pending: &PendingDirectResponse) -> usize {
    if pending.is_exact() {
        pending.required_bytes()
    } else {
        pending.held_bytes()
    }
}

struct Stash {
    next: u64,
    /// Token → entry.  A partially fetched response is re-stashed under its
    /// old token with a fresh timestamp, so key order is NOT timestamp
    /// order: [`Stash::expiry`] is the time-ordered index.
    entries: BTreeMap<u64, Entry>,
    /// `(stashed at, token)` of every entry in `entries`, oldest first, so a
    /// sweep pops the expired prefix — O(expired · log n) — instead of
    /// scanning every entry under the global lock on each stash access.
    expiry: BTreeSet<(Instant, u64)>,
    /// Sum of the byte counts of `entries`.
    held: usize,
    /// Entries a fetch has taken out and not yet put back or released (see
    /// [`Stash::check_out`]); they still count toward the ceilings.
    checked_out: usize,
    /// Sum of the byte counts of the checked-out entries.
    checked_out_bytes: usize,
    /// Set by [`clear_stash`] (the shutdown's cleanup): no entry is taken
    /// after it, so nothing is stored that no cleanup would ever release.
    closed: bool,
    /// Whether a sweeper task is running (see [`arm_sweeper`]).
    sweeper: bool,
}

impl Stash {
    /// Insert `pending` under `token`, counting its bytes ([`stash_cost`]).
    /// The entry it displaces (a re-stash over a live token) is returned,
    /// not dropped: the caller drops it after the lock is released.
    fn insert(
        &mut self,
        token: u64,
        at: Instant,
        pending: PendingDirectResponse,
    ) -> Option<(Instant, PendingDirectResponse)> {
        let bytes = stash_cost(&pending);
        self.held += bytes;
        self.expiry.insert((at, token));
        let (displaced_at, displaced, replaced) =
            self.entries.insert(token, (at, pending, bytes))?;
        self.held -= replaced;
        if displaced_at != at {
            self.expiry.remove(&(displaced_at, token));
        }
        Some((displaced_at, displaced))
    }

    /// Store `pending` under `token` (`None` = a fresh token).  Expired
    /// entries go to `evicted` first; then a fresh stash is refused (the
    /// response comes back with the [`Refusal`]) when it would exceed
    /// `limits`, counting the checked-out entries too.  A re-put over a token
    /// always stores and is not re-checked: the fetch re-stashing it may hold
    /// more bytes than it checked out (a body of unknown length: its prefix
    /// grows by up to one caller buffer plus one body frame; an exact-length
    /// one is counted at its full size from the start), so the byte ceiling
    /// is soft by that much per concurrent re-put.  A closed stash refuses
    /// everything.
    fn put(
        &mut self,
        token: Option<u64>,
        now: Instant,
        pending: PendingDirectResponse,
        limits: Limits,
        evicted: &mut Vec<(Instant, PendingDirectResponse)>,
    ) -> Result<u64, (Refusal, Box<PendingDirectResponse>)> {
        if self.closed {
            return Err((Refusal::Closed, Box::new(pending)));
        }
        self.sweep(now, limits.ttl, evicted);
        let incoming = stash_cost(&pending);
        let token = if let Some(token) = token {
            // Take the live entry out first: the re-put replaces it.
            evicted.extend(self.remove(token));
            token
        } else {
            let in_use = self.entries.len() + self.checked_out;
            let held = self.held + self.checked_out_bytes;
            let fits = in_use < limits.entries
                && (held == 0 || held.saturating_add(incoming) <= limits.bytes);
            if !fits {
                return Err((Refusal::Full, Box::new(pending)));
            }
            let token = self.next;
            self.next = self.next.wrapping_add(1).max(1);
            token
        };
        evicted.extend(self.insert(token, now, pending));
        Ok(token)
    }

    /// Remove `token`'s entry, releasing its counted bytes.
    fn remove(&mut self, token: u64) -> Option<(Instant, PendingDirectResponse)> {
        let (at, pending, bytes) = self.entries.remove(&token)?;
        self.expiry.remove(&(at, token));
        self.held -= bytes;
        Some((at, pending))
    }

    /// Take `token`'s entry out for a fetch.  Its bytes move from `held` to
    /// `checked_out_bytes` and the entry counts as checked out, so a fresh
    /// stash cannot fill the ceilings while the fetch runs and then overshoot
    /// them with the re-put.  The fetch gives the count back through
    /// [`Stash::release_checkout`] (its re-put and its drop).
    fn check_out(&mut self, token: u64) -> Option<(PendingDirectResponse, usize)> {
        let (at, pending, bytes) = self.entries.remove(&token)?;
        self.expiry.remove(&(at, token));
        self.held -= bytes;
        self.checked_out += 1;
        self.checked_out_bytes += bytes;
        Some((pending, bytes))
    }

    /// Release a [`Stash::check_out`] count of `bytes`.
    fn release_checkout(&mut self, bytes: usize) {
        self.checked_out -= 1;
        self.checked_out_bytes -= bytes;
    }

    /// Move every entry older than `ttl` into `evicted`: pops the expired
    /// prefix of the time-ordered [`Stash::expiry`] index and stops at the
    /// first live entry.  The only eviction: a live entry is never dropped
    /// before its TTL.
    fn sweep(
        &mut self,
        now: Instant,
        ttl: Duration,
        evicted: &mut Vec<(Instant, PendingDirectResponse)>,
    ) {
        while let Some(&(at, token)) = self.expiry.first() {
            if now.saturating_duration_since(at) <= ttl {
                break;
            }
            self.expiry.pop_first();
            if let Some((at, pending, bytes)) = self.entries.remove(&token) {
                self.held -= bytes;
                evicted.push((at, pending));
            }
        }
    }

    /// Drop every entry from the maps (the caller drops them after the lock).
    fn drain(&mut self) -> BTreeMap<u64, Entry> {
        self.held = 0;
        self.expiry.clear();
        std::mem::take(&mut self.entries)
    }

    /// Move `token`'s timestamp to `at`, keeping the expiry index in step
    /// (tests: simulate an old entry).
    #[cfg(test)]
    fn backdate(&mut self, token: u64, at: Instant) {
        let entry = self.entries.get_mut(&token).expect("stashed");
        self.expiry.remove(&(entry.0, token));
        entry.0 = at;
        self.expiry.insert((at, token));
    }
}

static STASH: Mutex<Stash> = Mutex::new(Stash {
    next: 1,
    entries: BTreeMap::new(),
    expiry: BTreeSet::new(),
    held: 0,
    checked_out: 0,
    checked_out_bytes: 0,
    closed: false,
    sweeper: false,
});

/// An entry a fetch took out of the stash (see [`Stash::check_out`]).  Its
/// count is released when it is dropped, so a fetch that ends early (a panic
/// unwinding out of the body read) cannot leave the ceilings reduced.
struct CheckedOut {
    token: u64,
    bytes: usize,
}

impl Drop for CheckedOut {
    fn drop(&mut self) {
        lock_stash().release_checkout(self.bytes);
    }
}

/// Drop stashed responses one by one.  A panicking body `Drop` belongs to
/// none of the calls that sweep, so it is contained: it would fail another
/// request, end the sweeper for good, or abort the host when a second one
/// panics while the first unwinds.
fn drop_each<T>(responses: impl IntoIterator<Item = T>) {
    for response in responses {
        let dropped = std::panic::catch_unwind(AssertUnwindSafe(|| drop(response)));
        if let Err(payload) = dropped {
            crate::jni_impl::discard_panic_payload(payload);
        }
    }
}

/// [`drop_each`] inside the shared runtime's context.
///
/// A stashed response owns the handler's body, and a body's `Drop` may need
/// a Tokio context — a pooled connection returning itself with
/// `tokio::spawn`, a timer deregistering.  Inside a dispatch (`block_on`) or
/// the sweeper task the context is already there; the redemption natives
/// (`fetchAt0`'s sweep, `stream0`'s sweep, `discard0`) run on a bare Java
/// thread, where such a `Drop` would panic ("there is no reactor running") —
/// unless that thread already drove a synchronous dispatch and so stays
/// entered (`RuntimeLease::block_on`).  So the drop takes a lease and enters
/// the runtime first when the thread has no context.
///
/// The runtime is never built for this (a stashed response implies a
/// dispatch ran on it; the probe keeps JVM-free tests from building it).
/// The shutdown's own cleanup ([`clear_stash`]) is called inside the
/// runtime's context, right before the runtime stops; only a drop that comes
/// after the shutdown on a thread without a context is bare.
fn drop_in_runtime<T>(responses: impl IntoIterator<Item = T>) {
    if tokio::runtime::Handle::try_current().is_err()
        && vespera_inprocess::runtime::runtime_built()
        && let Some(lease) = crate::jni_impl::runtime()
    {
        let _context = lease.enter();
        drop_each(responses);
        return;
    }
    drop_each(responses);
}

/// Stash entries taken out under the lock, dropped after it through
/// [`drop_in_runtime`] (also when the holder unwinds).  An empty one costs
/// nothing: no lease is taken.
struct InRuntime<T>(Vec<T>);

impl<T> Drop for InRuntime<T> {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            drop_in_runtime(std::mem::take(&mut self.0));
        }
    }
}

fn lock_stash() -> std::sync::MutexGuard<'static, Stash> {
    STASH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Store `pending` under `token` (`None` = a fresh token), sweeping expired
/// entries first.  `Err` when the stash is closed (after [`clear_stash`]) or
/// full (see [`Stash::put`]): the response is dropped and nothing is stored.
/// Swept and refused responses are dropped AFTER the lock is released
/// (dropping a body may run arbitrary code).
fn stash_put(token: Option<u64>, pending: PendingDirectResponse) -> Result<u64, Refusal> {
    stash_put_within(token, pending, configured_limits())
}

/// [`stash_put`] with explicit ceilings (tests use small ones).
fn stash_put_within(
    token: Option<u64>,
    pending: PendingDirectResponse,
    limits: Limits,
) -> Result<u64, Refusal> {
    let mut evicted = InRuntime(Vec::new());
    let (outcome, arm) = {
        let mut stash = lock_stash();
        let outcome = stash.put(token, Instant::now(), pending, limits, &mut evicted.0);
        // Claim the sweeper under the lock (at most one runs); spawned below.
        let arm =
            outcome.is_ok() && !stash.sweeper && tokio::runtime::Handle::try_current().is_ok();
        stash.sweeper |= arm;
        (outcome, arm)
    };
    if arm {
        arm_sweeper(limits.ttl);
    }
    outcome.map_err(|(refusal, refused)| {
        evicted.0.push((Instant::now(), *refused));
        refusal
    })
    // `evicted` (with the refused response) is dropped here, after the lock,
    // by its guard.
}

/// Spawn the stash sweeper on the current runtime (the shared runtime: every
/// stash put runs inside a dispatch's `block_on`).  It sleeps until the
/// oldest entry expires, sweeps, and repeats; it stops (and releases the
/// `sweeper` claim under the lock, so the next put re-arms it) once the
/// stash is empty.  Entries are always stashed with the current time, so a
/// later put never expires before the entry the sweeper waits for.  A
/// runtime shutdown drops the task; the stash is closed by then
/// ([`clear_stash`]), so no entry is left without a sweep.
fn arm_sweeper(ttl: Duration) {
    drop(tokio::spawn(async move {
        loop {
            let wake = {
                let mut stash = lock_stash();
                let Some(&(oldest, _)) = stash.expiry.first() else {
                    stash.sweeper = false;
                    return;
                };
                // 1 ms past the expiry: `sweep` keeps an entry whose age is
                // exactly `ttl`, and the timer has millisecond granularity.
                oldest + ttl + Duration::from_millis(1)
            };
            tokio::time::sleep_until(tokio::time::Instant::from_std(wake)).await;
            // Inside the sweeper task: the runtime context is entered.
            let mut evicted = Vec::new();
            lock_stash().sweep(Instant::now(), ttl, &mut evicted);
            drop_each(evicted);
        }
    }));
}

/// Remove `token`'s entry (if still live) and sweep expired ones, so an
/// abandoned response (and the body / connection it holds) never outlives
/// its TTL past the next stash access.  Dropped after the lock.
fn stash_take(token: u64) -> Option<PendingDirectResponse> {
    let ttl = vespera_inprocess::direct_stash_ttl();
    let mut evicted = InRuntime(Vec::new());
    let removed = {
        let mut stash = lock_stash();
        stash.sweep(Instant::now(), ttl, &mut evicted.0);
        stash.remove(token)
    };
    drop(evicted);
    removed.map(|(_, pending)| pending)
}

/// Take a stashed response for streaming (`stream0`).
pub fn take_stashed(token: jlong) -> Option<PendingDirectResponse> {
    u64::try_from(token).ok().and_then(stash_take)
}

/// Take a stashed response for a fetch (`fetchAt0`), sweeping expired entries
/// first.  The entry keeps counting toward the ceilings until the returned
/// [`CheckedOut`] is dropped (see [`Stash::check_out`]).
fn check_out_stashed(token: jlong) -> Option<(CheckedOut, PendingDirectResponse)> {
    let token = u64::try_from(token).ok()?;
    let ttl = vespera_inprocess::direct_stash_ttl();
    let mut evicted = InRuntime(Vec::new());
    let checked = {
        let mut stash = lock_stash();
        stash.sweep(Instant::now(), ttl, &mut evicted.0);
        stash.check_out(token)
    };
    drop(evicted);
    checked.map(|(pending, bytes)| (CheckedOut { token, bytes }, pending))
}

/// Drop every stashed response and close the stash (the runtime shutdown's
/// cleanup, run after its drain): later [`stash_put`]s are refused.
///
/// `vespera_inprocess::runtime::shutdown_runtime_then` calls it inside the
/// runtime's context, right before the runtime stops, so a body whose `Drop`
/// needs Tokio is dropped like in a dispatch (what it spawns is cancelled
/// with the runtime).  With a runtime that was never built there is no
/// context — and no stashed response either.
pub fn clear_stash() {
    let drained = {
        let mut stash = lock_stash();
        stash.closed = true;
        stash.drain()
    };
    drop_in_runtime(drained.into_values());
}

/// Empty the stash and reopen it (tests only: several unit tests share the
/// process-global stash, and the real [`clear_stash`] closes it for good).
#[cfg(test)]
pub fn reset_stash() {
    let drained = {
        let mut stash = lock_stash();
        stash.closed = false;
        // A sweeper of a runtime the test dropped never released its claim.
        stash.sweeper = false;
        stash.drain()
    };
    drop(drained);
}

/// Number of live stash entries (tests).
#[cfg(test)]
pub fn stashed_count() -> usize {
    lock_stash().entries.len()
}

/// Bytes the live stash entries count (tests).
#[cfg(test)]
pub fn stashed_bytes() -> usize {
    lock_stash().held
}

/// `-(required)`, clamped so it is never the `MIN` sentinel.
fn pending_code(pending: &PendingDirectResponse) -> jint {
    -jint::try_from(pending.required_bytes()).unwrap_or(jint::MAX)
}

fn pending_flags(pending: &PendingDirectResponse) -> u8 {
    handle_flags(
        pending.required_bytes(),
        pending.is_exact(),
        pending.prefers_streaming(),
    )
}

/// Handle flags byte.  [`FLAG_EXACT`] is set only when the size
/// [`pending_code`] reports is the exact one: a size above `i32::MAX` is
/// clamped there, so it is never flagged exact.
fn handle_flags(required: usize, exact: bool, prefers_streaming: bool) -> u8 {
    let mut flags = 0;
    if exact && jint::try_from(required).is_ok() {
        flags |= FLAG_EXACT;
    }
    if prefers_streaming {
        flags |= FLAG_STREAM;
    }
    flags
}

/// Stash an overflowing response and write its handle into `out`.
///
/// Called while the dispatch still holds its runtime lease (inside the
/// `block_on` future), so a shutdown drains it before its `clear_stash`
/// runs: the stash refuses entries only once that cleanup has closed it (see
/// the module docs).  An overflow after that, from a dispatch whose drain
/// timed out, or one the full stash refuses, is answered with the
/// [`refusal_wire`] (`500`, `"handler_ran":"true"`), not a handle to a
/// response nothing would ever release: the handler has already run.
///
/// The token of the entry it stored is recorded in `stashed` (left untouched
/// when nothing was stored), so the symbol's outer panic guard can release an
/// entry whose handle it has to withdraw ([`discard_orphan`]).
fn stash_overflow_noting(
    out: &mut [u8],
    pending: PendingDirectResponse,
    stashed: &Cell<u64>,
) -> jint {
    let code = pending_code(&pending);
    let flags = pending_flags(&pending);
    if out.len() < STASH_HANDLE_LEN {
        // No room for a handle: the response cannot be redeemed, drop it.
        return code;
    }
    let token = match stash_put(None, pending) {
        Ok(token) => token,
        Err(refusal) => return write_error_wire(out, &refusal_wire(&refusal)),
    };
    stashed.set(token);
    out[..8].copy_from_slice(&token.to_be_bytes());
    out[8] = flags;
    code
}

/// `stash_overflow_noting` for a caller that has no use for the token.
#[cfg(test)]
pub fn stash_overflow(out: &mut [u8], pending: PendingDirectResponse) -> jint {
    stash_overflow_noting(out, pending, &Cell::new(0))
}

/// Release the entry this call stashed (`stashed`, `0` = none) after a panic
/// that leaves nobody to redeem it.
///
/// The dispatch itself catches a handler panic and stashes its panic wire like
/// any response; what reaches the outer guard of `dispatchResumableAt0` is a
/// panic *after* that (a destructor of the dispatch future, the runtime
/// lease, ...).  The symbol then zeroes the handle and throws, so the Java
/// side never learns the token: without this the finished response would sit
/// in the stash, counted against its ceilings, until its TTL.  Never unwinds.
fn discard_orphan(stashed: &Cell<u64>) {
    let token = stashed.replace(0);
    if token == 0 {
        return;
    }
    let _ = guard_void_symbol(|| {
        if let Some(pending) = stash_take(token) {
            drop_in_runtime([pending]);
        }
    });
}

/// `com.devfive.vespera.bridge.DirectStash.dispatchResumableAt0(long, int, long, int) -> int`
///
/// Resumable sibling of `VesperaBridge.dispatchDirect0` over the native
/// addresses of the calling thread's pooled direct buffers (resolved once per
/// buffer by `DirectStash.address0` and cached by the Java caller): no JNI
/// call on the success path.  A response that overflows `out` is stashed
/// instead of discarded — see the module docs for the handle protocol, and
/// [`super::run_address_symbol`] for the memory-safety argument (ownership,
/// lifetime, bounds) the Java caller upholds.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_devfive_vespera_bridge_DirectStash_dispatchResumableAt0<'local>(
    unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    in_addr: jlong,
    in_len: jint,
    out_addr: jlong,
    out_cap: jint,
) -> jint {
    let stashed = Cell::new(0);
    run_address_symbol(
        LocalEnv::of(&unowned_env),
        in_addr,
        in_len,
        out_addr,
        out_cap,
        |input, out| dispatch_resumable_noting(input, out, &stashed),
        || discard_orphan(&stashed),
    )
}

/// The JVM-free body of `dispatchResumableAt0`: `None` when the runtime is
/// unavailable (answered by `dispatch_regions`).
///
/// The same 1 KiB minimum as `dispatchDirect0` ([`undersized_out_code`]):
/// an `out` below [`vespera_inprocess::MIN_DIRECT_OUT_BYTES`] asks for that
/// size without dispatching (the input checks of `dispatch_regions` run
/// first).  Every synthesized wire (the `500` panic wire, `504`, the
/// `handler_ran` `500` of a refused stash, ...) fits that minimum, so an error wire never
/// overflows `out` after a handler ran.  Otherwise a retry would re-run the
/// handler whose response was lost: that is why the minimum matters, and
/// why the error-wire path ([`write_error_wire`]) is only a guard here.
/// Any response produced after the handler ran (its own, or the panic wire
/// of a panicking handler) that overflows `out` is stashed, so the handler
/// never re-runs.
#[cfg(test)]
fn dispatch_resumable(input: &[u8], out: &mut [u8]) -> Option<jint> {
    dispatch_resumable_noting(input, out, &Cell::new(0))
}

/// The body of `dispatchResumableAt0`, noting the token of a stashed overflow
/// in `stashed` (see `stash_overflow_noting`).
fn dispatch_resumable_noting(input: &[u8], out: &mut [u8], stashed: &Cell<u64>) -> Option<jint> {
    if let Some(code) = undersized_out_code(out.len()) {
        // Zero the handle area like the error-wire path does
        // (`write_error_to_out`): a caller reads an overflow handle from
        // there, and must never take a stale token for this call's.
        let handle_len = out.len().min(STASH_HANDLE_LEN);
        out[..handle_len].fill(0);
        return Some(code);
    }
    // Stashed inside the future: under the dispatch's runtime lease.
    block_on_shared_runtime(async {
        let dispatched = AssertUnwindSafe(
            vespera_inprocess::dispatch_into_async_borrowed_resumable(input, &mut *out),
        )
        .catch_unwind()
        .await;
        // A handler panic: the panic wire takes the overflow path too.
        let written = dispatched.unwrap_or_else(|payload| {
            vespera_inprocess::resumable_from_wire(out, caught_panic_wire(payload))
        });
        match written {
            ResumableDirectWrite::Complete(n) => direct_complete_code(n),
            ResumableDirectWrite::Overflow(pending) => stash_overflow_noting(out, pending, stashed),
        }
    })
}

/// `com.devfive.vespera.bridge.DirectStash.fetchAt0(long, long, int) -> int`
///
/// Continue the stashed response `token` into the calling thread's pooled
/// direct buffer at `out_addr` (`out_cap` bytes; same caller contract as
/// `dispatchResumableAt0`, see [`super::run_address_symbol`]):
/// `>= 0` complete (the entry is consumed), `-(required)` still too large
/// (the entry is kept under the same token, with more of the body read),
/// `Integer.MIN_VALUE` when `out` is not a usable region or, while the
/// runtime is live, the token is unknown (expired / evicted / already
/// redeemed).  After runtime shutdown an unknown token instead answers the
/// closed [`refusal_wire`] (`500`, `"handler_ran":"true"`: the shutdown
/// dropped a response whose handler ran), written into `out` like any other
/// response: `>= 0` its length, or `-(len)` when it does not fit (the handle
/// area is then zeroed, so the caller retries with a larger buffer).  A
/// configured dispatch timeout bounds the call (`504` wire).
///
/// A Rust panic while the stashed body is read (the handler's body stream
/// panicked) is never reported as `Integer.MIN_VALUE` — that would read as
/// "expired": it answers the `500` panic wire (`"panicked":"true"`) when it
/// fits in `out` (it always does in practice), and otherwise — or for a
/// panic outside that guard — throws `RuntimeException`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_devfive_vespera_bridge_DirectStash_fetchAt0<'local>(
    unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    token: jlong,
    out_addr: jlong,
    out_cap: jint,
) -> jint {
    let mut code = DIRECT_UNREPRESENTABLE;
    let mut fetch_panicked = false;
    let panicked = guard_void_symbol(|| {
        let Some((out_addr, out_cap)) = super::address_region(out_addr, out_cap) else {
            return;
        };
        // SAFETY: the caller contract of `super::run_address_symbol`: the
        // region is the native memory of the calling thread's pooled direct
        // buffer, kept reachable by the Java caller for the whole call,
        // `out_cap` (its capacity) writable bytes, used by nobody else
        // while the thread is blocked here.  The slice never escapes this
        // synchronous `block_on`.
        let out = unsafe { std::slice::from_raw_parts_mut(out_addr, out_cap) };
        let fetched = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            fetch_into(token, &mut *out)
        }));
        fetch_panicked = fetched.is_err();
        if fetch_panicked {
            // The panic may have come after the fetch put the entry back (a
            // response still larger than `out`).  The caller is answered with
            // the panic wire as a complete response and never redeems the
            // token again, so release the entry now instead of at its TTL.
            // A no-op when the entry is gone (checked out when it panicked).
            if let Ok(token) = u64::try_from(token) {
                discard_orphan(&Cell::new(token));
            }
        }
        code =
            fetched.unwrap_or_else(|payload| write_complete_wire(out, &caught_panic_wire(payload)));
    });
    // A panic outside the fetch guard, or a panic wire that did not fit.
    if panicked || (fetch_panicked && code == DIRECT_UNREPRESENTABLE) {
        LocalEnv::of(&unowned_env).throw_new(
            jni::jni_str!("java/lang/RuntimeException"),
            jni::jni_str!("panic in Rust engine while fetching a stashed DIRECT response"),
        );
    }
    code
}

/// Redeem stash entry `token` into `out` (the body of `fetchAt0`, run under
/// its panic guard).
pub fn fetch_into(token: jlong, out: &mut [u8]) -> jint {
    let Some((checked, pending)) = check_out_stashed(token) else {
        // `shutdown_runtime` clears the stash once it has drained the
        // leases — possibly between `dispatchResumableAt0` and this fetch: the
        // handler ran and its response is gone, not "expired".
        if vespera_inprocess::runtime::runtime_shut_down() {
            return write_error_wire(out, &refusal_wire(&Refusal::Closed));
        }
        return DIRECT_UNREPRESENTABLE;
    };
    // Re-stashed inside the future, under the fetch's runtime lease (see
    // `stash_overflow`); refused once the stash is closed.  The entry stayed
    // counted as checked out meanwhile, so its re-put never overshoots the
    // ceilings that concurrent fresh stashes respected.
    let fetched = block_on_shared_runtime(async {
        match pending.write_into(&mut *out).await {
            ResumableDirectWrite::Complete(n) => Some(direct_complete_code(n)),
            ResumableDirectWrite::Overflow(pending) => {
                let code = pending_code(&pending);
                stash_put(Some(checked.token), pending).ok().map(|_| code)
            }
        }
    });
    drop(checked);
    // No runtime (shut down, before or during the fetch) or a closed stash
    // refusing the re-put: the stashed response is dropped after its handler
    // ran; answer with the closed refusal wire when it fits.
    fetched
        .flatten()
        .unwrap_or_else(|| write_error_wire(out, &refusal_wire(&Refusal::Closed)))
}

/// Copy a complete wire response into `out`: its length, or
/// `DIRECT_UNREPRESENTABLE` when it does not fit.
fn write_complete_wire(out: &mut [u8], wire: &[u8]) -> jint {
    out.get_mut(..wire.len())
        .map_or(DIRECT_UNREPRESENTABLE, |dst| {
            dst.copy_from_slice(wire);
            direct_complete_code(wire.len())
        })
}

/// Copy a complete error wire into `out` (its length), or — when it does
/// not fit — `-(len)` with the handle area zeroed: an overflow without a
/// handle, which the caller retries with a larger buffer (not
/// `Integer.MIN_VALUE`, which reads as "larger than 2 GiB").
fn write_error_wire(out: &mut [u8], wire: &[u8]) -> jint {
    if let Some(dst) = out.get_mut(..wire.len()) {
        dst.copy_from_slice(wire);
        return direct_complete_code(wire.len());
    }
    let handle = out.len().min(STASH_HANDLE_LEN);
    out[..handle].fill(0);
    direct_overflow_code(wire.len())
}

/// `com.devfive.vespera.bridge.DirectStash.discard0(long) -> void`
///
/// Drop the stashed response `token` (no-op when unknown).
///
/// A discard that races a `fetchAt0` on the same token is not applied: while a
/// fetch holds the entry checked out, the entry is not in the stash, so the
/// discard finds nothing; the fetch re-stashes it and it expires after its
/// TTL.  No Java caller issues that race: every `discard` on a
/// token runs on the thread that just finished its `fetchAt0` (or owns the
/// [`StashedOverflowException`] the fetch raised), so the calls on one token
/// are sequential.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_devfive_vespera_bridge_DirectStash_discard0<'local>(
    _unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    token: jlong,
) {
    // The response (and whatever its body holds) is dropped inside the
    // runtime context, like one a dispatch drops.
    let _ = guard_void_symbol(|| {
        if let Some(pending) = take_stashed(token) {
            drop_in_runtime([pending]);
        }
    });
}

#[cfg(test)]
#[path = "jni_impl_direct_stash_tests.rs"]
mod tests;
