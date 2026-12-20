//! App registry: named `Router` factories with a lock-free
//! `OnceLock` fast path for the default app.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::convert::Infallible;
use std::ptr;
use std::sync::{LazyLock, Mutex, OnceLock, PoisonError};

use arc_swap::ArcSwap;
use axum::routing::future::RouteFuture;

use crate::Router;
use crate::wire::{WireRequestHeader, error_wire};

/// Canonical name of the default app — used when the wire header
/// omits `"app"` or sets it to an empty string, and when callers use
/// the BC [`register_app`] entry point.
pub const DEFAULT_APP_NAME: &str = "_default";

/// Maximum allowed length of an app name (after trimming).  Sized so
/// names fit comfortably in URL path segments and log lines.
const MAX_APP_NAME_LEN: usize = 64;

// ── App Factory (shared FFI pattern) ─────────────────────────────────

/// Per-name router cache.  Indexed by app name; the default app uses
/// [`DEFAULT_APP_NAME`] (`"_default"`).
///
/// Backed by [`ArcSwap`] so dispatch **reads are lock-free** — a named
/// app resolves with a single atomic load + hash lookup, no lock
/// acquisition and no reader parking under high concurrency (the same
/// quality the default app already gets from its [`OnceLock`] mirror).
///
/// The map is append-only with first-wins semantics and is written only
/// during `register_app*` calls (typically at process startup).  Writes
/// go through copy-on-write [`ArcSwap::rcu`]: clone the (small) map,
/// `entry().or_insert` the new (leaked, `&'static`) router, and atomically publish the new
/// snapshot.  Factory closures are invoked **outside** the update, so a
/// factory panic cannot corrupt the registry.  The read path holds no
/// lock; the write path's [`REGISTER_LOCK`] can be poisoned by a factory
/// panic and is recovered by the next registration.
static APP_ROUTERS: LazyLock<ArcSwap<HashMap<String, &'static StoredApp>>> =
    LazyLock::new(|| ArcSwap::from_pointee(HashMap::new()));

/// Lock-free fast path for the **default** app.
///
/// The overwhelmingly common dispatch case is a wire header without
/// an `"app"` field — routing to [`DEFAULT_APP_NAME`].  Resolving it
/// through `APP_ROUTERS` still costs an `ArcSwap` load + hash lookup
/// per request.  This `OnceLock` mirror is set (exactly once, by the
/// first successful `_default` registration so it can never diverge
/// from the map) and read with a single atomic load on every dispatch —
/// skipping even the hash lookup.  The entry is a leaked `&'static`, so
/// resolving it touches no refcount (see [`AppRouter`]).
///
/// Named apps resolve through the lock-free [`ArcSwap`] load — they are
/// the rare multi-app case and can be registered at any time.
static DEFAULT_ROUTER: OnceLock<&'static StoredApp> = OnceLock::new();

/// What the registry stores per app: the factory's [`Router`], plus (feature
/// `tracing`) its route-recording twin — see [`crate::obs::TracedApp`].
#[cfg(not(feature = "tracing"))]
pub type StoredApp = Router;
#[cfg(feature = "tracing")]
pub type StoredApp = crate::obs::TracedApp;

/// The router to dispatch for a stored app (a cheap `Arc` clone).  A macro
/// like `traced!`, so the variant compiled out of a build is not a function
/// body coverage could count.
#[cfg(not(feature = "tracing"))]
macro_rules! dispatch_router {
    ($stored:expr) => {
        $stored.clone()
    };
}
#[cfg(feature = "tracing")]
macro_rules! dispatch_router {
    ($stored:expr) => {
        $stored.router()
    };
}

/// Serializes the registration **write path** (`register_app*`) so a given
/// app name's `factory` runs **at most once**, even under concurrent
/// same-name registration: without it, two racing registrations both pass
/// the `contains_key` pre-check and each invoke their `factory` (the loser's
/// router is then discarded by the first-wins insert) — observable when a
/// factory has side effects or is expensive.  Dispatch is unaffected: the
/// read path ([`resolve_app_router`]) never touches this lock and stays
/// fully lock-free.
static REGISTER_LOCK: Mutex<()> = Mutex::new(());

thread_local! {
    /// Set while a [`try_register_app_named`] call on this thread is running
    /// its `factory` closure.  A re-entrant `register_app*` call from inside a
    /// factory would otherwise deadlock the non-reentrant [`REGISTER_LOCK`];
    /// the flag lets the re-entrant call be rejected with an error instead.
    static REGISTERING: Cell<bool> = const { Cell::new(false) };
}

/// RAII reset for the [`REGISTERING`] thread-local flag: clears it on EVERY
/// exit path of the guarded `factory()` call — including a panic unwinding out
/// of the factory — so a panicking factory never wedges the thread into the
/// permanent "re-entrant" state where every future registration fails.
struct ReentryGuard;

impl Drop for ReentryGuard {
    fn drop(&mut self) {
        REGISTERING.with(|r| r.set(false));
    }
}

/// Run `factory` with the re-entrancy flag set, cleared again by
/// [`ReentryGuard`] on every exit path (including a factory panic).
fn run_factory_guarded<F: Fn() -> Router>(factory: &F) -> Router {
    REGISTERING.with(|r| r.set(true));
    let _reentry = ReentryGuard;
    factory()
}

/// Validate an app name for registration / lookup.
///
/// Constraints:
/// - non-empty after trimming ASCII whitespace (`str::trim_ascii`, the
///   same trim the compile-time `jni_apps!` / `ffi_apps!` checks apply — a
///   non-ASCII space such as U+00A0 is an invalid character, never trimmed)
/// - at most [`MAX_APP_NAME_LEN`] bytes
/// - ASCII alphanumeric, `_`, or `-` only
///
/// Returns the trimmed name on success.
fn validate_app_name(name: &str) -> Result<&str, String> {
    let trimmed = name.trim_ascii();
    if trimmed.is_empty() {
        return Err("app name must not be empty".to_owned());
    }
    if trimmed.len() > MAX_APP_NAME_LEN {
        return Err(format!(
            "app name too long: {} bytes (max {MAX_APP_NAME_LEN})",
            trimmed.len()
        ));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        // The name is client text (the wire `app` field), but the length check
        // above already bounds it to `MAX_APP_NAME_LEN` bytes, so echoing it
        // whole here leaks no more than the echo cap allows.
        return Err(format!(
            "app name '{trimmed}' contains invalid characters (allowed: alphanumeric, '_', '-')"
        ));
    }
    Ok(trimmed)
}

/// Register the **default** global router factory.
///
/// Equivalent to `register_app_named(DEFAULT_APP_NAME, factory)`.
/// Wire requests without an `"app"` header (or with `"app": ""`) are
/// routed here.
///
/// Any FFI boundary (JNI, C, WASM) calls this once at init time, then
/// uses [`crate::dispatch_from_bytes`] on each request.
///
/// # Second-call semantics
///
/// Calling `register_app` more than once is a **no-op** — the first
/// registration wins, the new factory closure is NOT invoked.  Friendly
/// for environments that legitimately load the cdylib twice (hot-reloading
/// JVM hosts, plugin systems).
pub fn register_app<F>(factory: F)
where
    F: Fn() -> Router + Send + Sync + 'static,
{
    register_app_named(DEFAULT_APP_NAME, factory);
}

/// Register a **named** global router factory for multi-app routing.
///
/// Wire requests carrying `"app": "<name>"` in their header are
/// dispatched to this router.  Multiple named apps can coexist in
/// the same process; register each once at init time.
///
/// # First-wins per name
///
/// Calling this more than once with the same `name` is a no-op — the
/// first registration wins.  Registering different names is the
/// supported multi-app pattern.
///
/// # Panic safety
///
/// The `factory` closure is invoked **outside** the [`ArcSwap`]
/// copy-on-write update.  A panic in `factory` cannot corrupt the
/// registry; the registration is simply discarded and the slot remains
/// available for retry.
///
/// # Invalid names
///
/// Names that fail `validate_app_name` (empty, > 64 bytes, or
/// containing characters outside `[A-Za-z0-9_-]`) are silently
/// discarded — registration is a no-op.  Dispatch with a matching
/// invalid name will return a `400` wire response.  Use
/// [`try_register_app_named`] to surface an invalid name (or an
/// already-registered one) as a `Result` instead of a silent no-op.
pub fn register_app_named<F>(name: &str, factory: F)
where
    F: Fn() -> Router + Send + Sync + 'static,
{
    // BC sugar over the fallible form: an invalid or already-registered name
    // is silently a no-op. Hosts that need to detect those outcomes call
    // [`try_register_app_named`] directly.
    let _ = try_register_app_named(name, factory);
}

/// Fallible sibling of [`register_app_named`] that **reports the outcome**
/// instead of silently swallowing it:
///
/// - `Ok(true)`  — newly registered (the factory ran and the router was stored)
/// - `Ok(false)` — a router was already registered under this name; first-wins,
///   so the factory was NOT invoked
/// - `Err(msg)`  — `name` failed `validate_app_name` (empty, > 64 bytes, or
///   characters outside `[A-Za-z0-9_-]`); nothing was registered
///
/// A multi-app host can surface a typo'd app name at startup — instead of
/// discovering it only when every dispatch to that app silently returns
/// `404` / `400`.
///
/// First-wins semantics, lock-free dispatch reads, and factory panic safety
/// are identical to [`register_app_named`].
///
/// # Re-entrancy
///
/// `factory` runs while the registration write-path mutex (`REGISTER_LOCK`)
/// is held, so a given name's factory runs **at most once** even under a
/// concurrent same-name race.  A `register_app*` call made from inside
/// `factory` (on the same thread) would re-enter that non-reentrant lock, so
/// it is detected and rejected instead: `try_register_app_named` returns
/// `Err` (and `register_app` / `register_app_named` are a no-op) without
/// running the inner factory, while the outer registration proceeds.
/// Registration is a startup-time operation: register every app from the
/// top level, never from within another app's factory.
pub fn try_register_app_named<F>(name: &str, factory: F) -> Result<bool, String>
where
    F: Fn() -> Router + Send + Sync + 'static,
{
    let name = validate_app_name(name)?.to_owned();
    // Re-entrancy guard: `factory` runs while [`REGISTER_LOCK`] is held (so a
    // name's factory runs at most once under a concurrent same-name race).
    // `std::sync::Mutex` is non-reentrant, so a factory that calls back into
    // `register_app*` on the SAME thread would deadlock process startup.
    // Detect that re-entrancy BEFORE taking the lock and return an error
    // instead of hanging — the documented contract is now enforced, not just
    // warned about.
    if REGISTERING.with(Cell::get) {
        return Err("re-entrant app registration: a router factory must not \
                    register apps from within itself"
            .to_owned());
    }
    // Serialize the registration write path (dispatch reads stay lock-free)
    // so a given name's `factory` runs at most once — see [`REGISTER_LOCK`].
    let _guard = REGISTER_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    // Re-check under the lock: first-wins, so an already-present name means
    // `factory` is NOT invoked.
    if APP_ROUTERS.load().contains_key(&name) {
        return Ok(false);
    }
    // Build the router OUTSIDE the copy-on-write update so a panicking
    // factory cannot corrupt the registry: the panic propagates before any
    // insert, leaving the registry untouched (the poisoned lock is recovered
    // by the next registration).  The re-entrancy flag is set only around the
    // `factory()` call and cleared by `ReentryGuard::drop` on every exit path
    // (incl. a factory panic), so a re-entrant `register_app*` from inside the
    // factory is rejected with an error rather than deadlocking.
    // `with_state(())` turns every handler endpoint into a `Route` once, here,
    // as `Router::into_make_service` does for `axum::serve`: a stored router
    // that skipped it re-boxed the handler (`BoxedIntoRoute::into_route`) on
    // every dispatch.  Routing and responses are unchanged.
    let router = run_factory_guarded(&factory).with_state::<()>(());
    // Feature `tracing`: also keep a route-recording twin of the router.
    #[cfg(feature = "tracing")]
    let router = crate::obs::TracedApp::new(router);
    // Registered apps live for the rest of the process (the registry is
    // append-only), so each is leaked once into a `&'static` the dispatch
    // path can hold — and key its per-thread router cache on — without
    // touching the router's shared refcount (see [`AppRouter`]).  This runs
    // once per registered name: the lock and the re-check above rule out a
    // second, losing registration.
    let stored: &'static StoredApp = Box::leak(Box::new(router));
    APP_ROUTERS.rcu(|current| {
        let mut next: HashMap<String, &'static StoredApp> = (**current).clone();
        next.entry(name.clone()).or_insert(stored);
        next
    });
    if name == DEFAULT_APP_NAME {
        // Mirror the default app into the lock-free `OnceLock` fast path.
        // Only the first `_default` registration gets here (see above).
        let _ = DEFAULT_ROUTER.set(stored);
    }
    Ok(true)
}

/// Resolve the registered app for a wire request, applying default-app
/// fallback and name validation.  Returns the app's `'static` registry
/// entry on success, or a wire error response (`400` for invalid name,
/// `404` for unregistered name) on failure.
///
/// Lookup-first: registered names are validated at registration time
/// ([`register_app_named`] discards invalid names), so a map hit is
/// valid by construction.  Validation runs only on a miss, purely to
/// pick the right error status (`400` invalid vs `404` unregistered)
/// — keeping the per-request hot path to trim + hash lookup.
#[inline]
pub fn resolve_app(header: &WireRequestHeader) -> Result<&'static StoredApp, Vec<u8>> {
    let name = header
        .app
        .as_deref()
        .map(str::trim_ascii)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_APP_NAME);
    // Lock-free fast path: default-app dispatch (the common case)
    // resolves with one atomic load — no lock acquisition.
    if name == DEFAULT_APP_NAME
        && let Some(stored) = DEFAULT_ROUTER.get()
    {
        return Ok(stored);
    }
    // Named-app resolution is also lock-free: a single `ArcSwap` load
    // (atomic) + hash lookup, no reader parking under concurrency.
    if let Some(stored) = APP_ROUTERS.load().get(name) {
        return Ok(stored);
    }
    // Miss: decide between 400 (invalid name) and 404 (unregistered).
    match validate_app_name(name) {
        Err(msg) => Err(error_wire(400, &format!("invalid app name: {msg}"))),
        Ok(name) => Err(error_wire(
            404,
            &format!(
                "no app registered with name '{name}' — \
                 use register_app() for the default app or \
                 register_app_named(name, factory) for additional apps"
            ),
        )),
    }
}

/// [`resolve_app`], handing out an owned [`Router`] (an `Arc` clone) — for
/// callers that keep the router, such as bidirectional streaming.
#[inline]
pub fn resolve_app_router(header: &WireRequestHeader) -> Result<Router, Vec<u8>> {
    let stored = resolve_app(header)?;
    Ok(dispatch_router!(stored))
}

/// Call `$router` (a `&mut StoredApp`) with `$request`: the router itself,
/// or (feature `tracing`) the one [`crate::obs::TracedApp::router`] picks —
/// an `Arc` clone, since that type exposes no `&mut` access to its routers.
/// A macro like [`dispatch_router!`], so the variant compiled out of a build
/// is not a body coverage could count.
#[cfg(not(feature = "tracing"))]
macro_rules! call_stored {
    ($router:expr, $request:expr) => {
        tower::Service::call($router, $request)
    };
}
#[cfg(feature = "tracing")]
macro_rules! call_stored {
    ($router:expr, $request:expr) => {
        tower::Service::call(&mut $router.router(), $request)
    };
}

/// The app a dispatch calls: a registered app, or a router the caller owns.
///
/// Dispatching a registered app does not clone its [`Router`]: cloning (and
/// later dropping the clone) is an atomic read-modify-write pair on the one
/// refcount every caller thread shares, a cache line that then bounces
/// between cores under concurrent dispatch.  [`Self::call`] instead calls a
/// clone cached per thread (`ROUTER_CACHE`) by `&mut`, which is all axum's
/// `Router: Service` needs: its `poll_ready` is always ready (so the
/// readiness `Oneshot` would wait for is skipped soundly) and `call` only
/// reads the router (`Router::call_with_state(&self)`), returning a
/// `'static` future that borrows nothing — no `RefCell` borrow outlives the
/// call, let alone an await.
pub enum AppRouter {
    /// A registered app (its leaked `'static` registry entry).
    Registered(&'static StoredApp),
    /// A router owned by the caller.
    Owned(Router),
}

impl From<Router> for AppRouter {
    fn from(router: Router) -> Self {
        Self::Owned(router)
    }
}

impl AppRouter {
    /// Route `request` and return the response future (routing runs now;
    /// the handler runs when the future is polled).
    pub fn call(self, request: http::Request<axum::body::Body>) -> RouteFuture<Infallible> {
        match self {
            Self::Registered(stored) => call_registered(stored, request),
            Self::Owned(mut router) => tower::Service::call(&mut router, request),
        }
    }
}

thread_local! {
    /// Per-thread clones of the registered apps this thread dispatched,
    /// keyed by registry entry.  Filled lazily (one entry per app, bounded by
    /// the registered apps — first-wins and append-only, so an entry can
    /// never go stale) and dropped with the thread: one small `Vec` plus a
    /// router pointer per app per caller thread (Java virtual threads share
    /// their carrier's).
    static ROUTER_CACHE: RefCell<Vec<(&'static StoredApp, StoredApp)>> =
        const { RefCell::new(Vec::new()) };
}

/// [`AppRouter::call`] for a registered app: through this thread's cached
/// clone, or — when the cache is unavailable (borrowed by a re-entrant
/// dispatch, or already destroyed during thread exit) — a fresh clone.
fn call_registered(
    stored: &'static StoredApp,
    request: http::Request<axum::body::Body>,
) -> RouteFuture<Infallible> {
    let mut request = Some(request);
    let cached = ROUTER_CACHE
        .try_with(|cache| {
            let mut cache = cache.try_borrow_mut().ok()?;
            let index = cache
                .iter()
                .position(|(key, _)| ptr::eq(*key, stored))
                .unwrap_or_else(|| {
                    cache.push((stored, stored.clone()));
                    cache.len() - 1
                });
            let (_, router) = cache.get_mut(index)?;
            Some(call_stored!(router, request.take()?))
        })
        .ok()
        .flatten();
    if let Some(future) = cached {
        return future;
    }
    // The cache was not used, so `request` was not taken.
    call_stored!(&mut stored.clone(), request.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(path: &str) -> http::Request<axum::body::Body> {
        http::Request::builder()
            .uri(path)
            .body(axum::body::Body::empty())
            .expect("request")
    }

    fn registered(name: &str) -> &'static StoredApp {
        try_register_app_named(name, || {
            Router::new().route("/", axum::routing::get(|| async { "hi" }))
        })
        .expect("valid name");
        APP_ROUTERS.load().get(name).copied().expect("registered")
    }

    async fn status(future: RouteFuture<Infallible>) -> u16 {
        match future.await {
            Ok(response) => response.status().as_u16(),
            Err(never) => match never {},
        }
    }

    #[tokio::test]
    async fn registered_app_is_called_through_one_cached_clone_per_thread() {
        let stored = registered("registry_cache_unit");
        let cached = || {
            ROUTER_CACHE.with(|cache| {
                cache
                    .borrow()
                    .iter()
                    .filter(|(key, _)| ptr::eq(*key, stored))
                    .count()
            })
        };
        assert_eq!(cached(), 0);
        for _ in 0..3 {
            assert_eq!(
                status(AppRouter::Registered(stored).call(get("/"))).await,
                200
            );
        }
        assert_eq!(cached(), 1, "one entry, reused");
    }

    #[tokio::test]
    async fn a_borrowed_cache_falls_back_to_a_fresh_clone() {
        let stored = registered("registry_cache_reentrant");
        let future = ROUTER_CACHE.with(|cache| {
            let _held = cache.borrow_mut();
            AppRouter::Registered(stored).call(get("/"))
        });
        assert_eq!(status(future).await, 200);
    }

    #[tokio::test]
    async fn an_owned_router_is_called_directly() {
        let router = Router::new().route("/", axum::routing::get(|| async { "hi" }));
        assert_eq!(status(AppRouter::from(router).call(get("/"))).await, 200);
        assert_eq!(
            status(AppRouter::from(Router::new()).call(get("/"))).await,
            404
        );
    }
}
