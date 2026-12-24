//! Plain data derived from a file's content, cached across macro invocations.
//!
//! A `syn::File` cannot outlive the invocation that parsed it (it holds
//! compiler-bridge handles), so callers that need only *plain data* from a
//! parse — names, line numbers, module paths, cfg strings — re-parsed the
//! whole file on every call.  [`derived`] keeps such a result next to the
//! content it was computed from.
//!
//! **Validity is the content cache's plus the other inputs the computation
//! read (see below).**  An entry holds the `Arc<String>` of the content it was
//! derived from and is reused only while
//! [`get_file_content`](super::get_file_content) still hands out that very
//! allocation (`Arc::ptr_eq`): the content cache replaces the `Arc` as soon
//! as the file's mtime+len fingerprint changes (revalidated once per epoch,
//! so an edit under rust-analyzer's long-lived server is seen by the next
//! invocation), and content it cannot cache (no fingerprint) is a fresh
//! allocation per call — never reused.  Holding the old `Arc` keeps its
//! address from being recycled while the entry lives.
//!
//! A computation may read OTHER files too (a signature's type alias is
//! expanded from its defining file, R56-SMB1-L2): its file-cache inputs are
//! recorded with the value ([`tracked`](super::tracked)) and revalidated on
//! the first reuse of each epoch (they are read through the per-epoch
//! fingerprint cache, so a second check in the same epoch could only agree),
//! so editing such a file invalidates the value as well.

use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use super::{profile, tracked};

/// One derived value: the content it was computed from, the other inputs
/// its computation read, the epoch they were last confirmed in, and the
/// value itself.
#[derive(Clone)]
struct Entry {
    source: Arc<String>,
    deps: tracked::Deps,
    validated_epoch: u64,
    value: Rc<dyn Any>,
}

/// File → its derived values, one per derived type. Keyed by the file alone
/// so a lookup borrows the path (no key allocation per hit) and an entry of a
/// replaced content version is dropped with its old content as soon as any
/// value of the file is recomputed.
type Entries = HashMap<PathBuf, Vec<(TypeId, Entry)>>;

thread_local! {
    static DERIVED: RefCell<Entries> = RefCell::new(HashMap::new());
}

#[cfg(test)]
thread_local! {
    static COMPUTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Test-only: how many times [`derived`] ran a `compute` on this thread.
#[cfg(test)]
pub fn derived_computes() -> usize {
    COMPUTES.with(std::cell::Cell::get)
}

/// The `T` derived from `path`'s content by `compute`, computed at most once
/// per content version and input state (see the module docs).  `None` when
/// the file cannot be read.
///
/// One `T` per file: give each kind of derived data its own type.  `compute`
/// runs with no cache borrowed, so it may read other files through the file
/// cache; those reads are the value's inputs and are revalidated on reuse.
pub fn derived<T: 'static>(path: &Path, compute: impl FnOnce(&str) -> T) -> Option<Rc<T>> {
    derived_from(path, |content| compute(content))
}

/// [`derived`] whose `compute` gets the content cache's own allocation.
///
/// A file has one value whether it is asked for as the compiler spells the
/// call-site file (relative to its current directory) or as the module tree
/// does (absolute): the value is kept under both names.
pub(super) fn derived_from<T: 'static>(
    path: &Path,
    compute: impl FnOnce(&Arc<String>) -> T,
) -> Option<Rc<T>> {
    let content = super::get_file_content(path)?;
    let mut compute = Some(compute);
    let mut value = || {
        let compute = compute.take().expect("a value is computed once");
        Rc::new(compute(&content)) as Rc<dyn Any>
    };
    value_of(path, &content, TypeId::of::<T>(), &mut value)
        .downcast()
        .ok()
}

/// The `type_id` value of `path`, whose content is `content`: a kept one, or
/// what `compute` returns. (Compiled once, [`derived_from`] once per type.)
fn value_of(
    path: &Path,
    content: &Arc<String>,
    type_id: TypeId,
    compute: &mut dyn FnMut() -> Rc<dyn Any>,
) -> Rc<dyn Any> {
    if let Some((_, value)) = kept(path, type_id, content) {
        return value;
    }
    let absolute = path.is_relative().then(|| super::absolute(path));
    let named = absolute.as_deref();
    if let Some((entry, value)) = named.and_then(|path| kept(path, type_id, content)) {
        keep(path.to_path_buf(), type_id, entry);
        return value;
    }
    #[cfg(test)]
    COMPUTES.with(|count| count.set(count.get() + 1));
    profile::bump(profile::Counter::DerivedCompute);
    let (value, deps) = tracked::tracked(compute);
    let entry = Entry {
        source: Arc::clone(content),
        deps,
        validated_epoch: super::current_epoch(),
        value: Rc::clone(&value),
    };
    if let Some(absolute) = absolute {
        keep(absolute, type_id, entry.clone());
    }
    keep(path.to_path_buf(), type_id, entry);
    value
}

/// The `type_id` value of `path` derived from `content`, with its entry, when
/// what else it was computed from still reads the same (checked once per
/// epoch; inside rustc nothing changes). Its inputs are recorded in the
/// enclosing computation, which depends on them like on a value computed there.
fn kept(path: &Path, type_id: TypeId, content: &Arc<String>) -> Option<(Entry, Rc<dyn Any>)> {
    let (epoch, stable) = super::epoch_and_stability();
    let mut entry = DERIVED.with(|cache| {
        let cache = cache.borrow();
        let (_, entry) = cache.get(path)?.iter().find(|(id, _)| *id == type_id)?;
        Arc::ptr_eq(&entry.source, content).then(|| entry.clone())
    })?;
    if entry.validated_epoch != epoch && !stable {
        if !entry.deps.still_valid() {
            return None;
        }
        entry.validated_epoch = epoch;
        stamp(path, type_id, epoch);
    }
    profile::bump(profile::Counter::DerivedHit);
    tracked::replay(&entry.deps);
    let value = Rc::clone(&entry.value);
    Some((entry, value))
}

/// Keep `entry` as the `type_id` value of `path`.
fn keep(path: PathBuf, type_id: TypeId, entry: Entry) {
    DERIVED.with(|cache| {
        let mut cache = cache.borrow_mut();
        let entries = cache.entry(path).or_default();
        // Values of an older content version are stale for good (the content
        // cache never hands that allocation out again): drop them, and the
        // old content with them, instead of keeping both until recomputed.
        entries.retain(|(id, kept)| *id != type_id && Arc::ptr_eq(&kept.source, &entry.source));
        entries.push((type_id, entry));
    });
}

/// [`derived`] with EARLY CUT-OFF: the enclosing tracked computation records
/// the derived VALUE as its input instead of the file's content, so an edit
/// that leaves the value unchanged (a function body, a comment) does not
/// invalidate it, while an edit that changes the value does.
///
/// Revalidation (once per epoch) derives the value from the current content —
/// a cache hit after one stat while the content is unchanged, one `compute`
/// otherwise — and compares it with the value read, by equality (no hash
/// collision can serve a stale result). The other files `compute` read stay
/// inputs of the derived value itself, revalidated by that lookup.
pub fn derived_cutoff<T: PartialEq + 'static>(
    path: &Path,
    compute: fn(&str) -> T,
) -> Option<Rc<T>> {
    // The content read is replaced by the value: not recorded as such.
    let value = tracked::untracked(|| derived(path, compute));
    tracked::record_cutoff(path, TypeId::of::<T>(), compute as usize, || {
        let path = path.to_path_buf();
        let read = value.clone();
        Box::new(move || {
            let current = tracked::untracked(|| derived(&path, compute));
            current == read
        })
    });
    value
}

/// Record that `path`'s `type_id` value was confirmed in `epoch`.
fn stamp(path: &Path, type_id: TypeId, epoch: u64) {
    DERIVED.with(|cache| {
        // Always present: nothing between the hit and the stamp removes it.
        let mut cache = cache.borrow_mut();
        let entries = cache.get_mut(path).into_iter().flatten();
        entries
            .filter(|(id, _)| *id == type_id)
            .for_each(|(_, entry)| entry.validated_epoch = epoch);
    });
}

/// Drop the values not confirmed since epoch `oldest` (see `sweep`), and
/// the files left without any.
pub fn sweep(oldest: u64) {
    DERIVED.with(|cache| {
        let mut cache = cache.borrow_mut();
        for entries in cache.values_mut() {
            entries.retain(|(_, entry)| entry.validated_epoch >= oldest);
        }
        cache.retain(|_, entries| !entries.is_empty());
    });
}

/// This thread's derived entries and the dependencies stored with them (for
/// the profile report).
pub fn retained() -> (usize, usize) {
    DERIVED.with(|cache| {
        let entries = cache.borrow();
        let entries = entries.values().flatten();
        entries.fold((0, 0), |(count, deps), (_, entry)| {
            (count + 1, deps + entry.deps.count())
        })
    })
}

/// [`Path::canonicalize`], memoised for the current macro invocation, for the
/// process inside rustc (the test-scope and cron module-tree walks canonicalize
/// the same files once per schema / route / module).
///
/// The answer is an input of the enclosing [`tracked`](super::tracked)
/// computation (`Dep::Canonical`), like a file read: whatever cache later
/// serves that computation's value replays it, so a record built on a cached
/// value (a storage-verdict record over a `Tracked` path-declaration walk an
/// earlier `vespera!` of the process computed) still lists it.
pub fn canonicalize_cached(path: &Path) -> Option<PathBuf> {
    let canonical = canonicalize_memo(path);
    tracked::record_canonical(path, canonical.as_deref());
    canonical
}

/// The canonical forms still current in an epoch, and that epoch.
type CanonicalMemo = (u64, HashMap<PathBuf, Option<PathBuf>>);

thread_local! {
    static CANONICAL: RefCell<CanonicalMemo> = RefCell::new((u64::MAX, HashMap::new()));
}

/// This thread's canonical forms of the current epoch, for a parallel worker
/// ([`install_canonical`]): it validates the values its caller shares against
/// them instead of asking the file system again for each.
pub fn canonical_snapshot() -> HashMap<PathBuf, Option<PathBuf>> {
    let (epoch, stable) = super::epoch_and_stability();
    CANONICAL.with(|memo| {
        let memo = memo.borrow();
        let current = (memo.0 == epoch || stable).then(|| memo.1.clone());
        current.unwrap_or_default()
    })
}

/// Seed this (worker) thread's memo with its caller's [`canonical_snapshot`],
/// in the epoch `epoch` it runs in.
pub fn install_canonical(epoch: u64, entries: &HashMap<PathBuf, Option<PathBuf>>) {
    CANONICAL.with(|memo| *memo.borrow_mut() = (epoch, entries.clone()));
}

/// [`canonicalize_cached`] without the recording.
fn canonicalize_memo(path: &Path) -> Option<PathBuf> {
    let (epoch, stable) = super::epoch_and_stability();
    let hit = CANONICAL.with(|memo| {
        let mut memo = memo.borrow_mut();
        if memo.0 != epoch && !stable {
            *memo = (epoch, HashMap::new());
        }
        memo.1.get(path).cloned()
    });
    if let Some(canonical) = hit {
        return canonical;
    }
    profile::bump(profile::Counter::Canonicalize);
    let canonical = path.canonicalize().ok();
    CANONICAL.with(|memo| {
        memo.borrow_mut()
            .1
            .insert(path.to_path_buf(), canonical.clone())
    });
    canonical
}

/// proc-macro2's fallback forcing is one process-wide switch, neither
/// per-thread nor counted: a plain `unforce` by a nested holder would release
/// a force an enclosing scope still needs (R24-SM1-M1). [`ForceDepth`] counts
/// the holders and calls the switch only on the first hold and the last drop.
pub struct ForceDepth {
    depth: std::sync::Mutex<usize>,
}

impl ForceDepth {
    /// No holder.
    pub const fn new() -> Self {
        Self {
            depth: std::sync::Mutex::new(0),
        }
    }

    /// Hold the fallback forced until the guard drops: `set(true)` runs when
    /// the first holder arrives, `set(false)` when the last one leaves.
    pub fn hold(&self, set: fn(bool)) -> ForceHold<'_> {
        let mut depth = self.lock();
        if *depth == 0 {
            set(true);
        }
        *depth += 1;
        ForceHold { owner: self, set }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, usize> {
        self.depth
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// One hold of a [`ForceDepth`]; releases it on drop, also while unwinding.
pub struct ForceHold<'a> {
    owner: &'a ForceDepth,
    set: fn(bool),
}

impl Drop for ForceHold<'_> {
    fn drop(&mut self) {
        let mut depth = self.owner.lock();
        *depth -= 1;
        if *depth == 0 {
            (self.set)(false);
        }
    }
}

/// The process-wide holds of [`force_fallback`].
static FALLBACK_FORCE: ForceDepth = ForceDepth::new();

fn set_fallback(forced: bool) {
    if forced {
        proc_macro2::fallback::force();
    } else {
        proc_macro2::fallback::unforce();
    }
}

/// A hold of the forced fallback ([`force_fallback`]) and, with it, of the
/// call-site file its thread answers meanwhile.
///
/// Not `Send`: the call-site pin is thread-local and released by the thread
/// that took it, so the hold must end on that thread.
pub struct Forced {
    // Dropped in this order: the force is released first, the pin after.
    _hold: ForceHold<'static>,
    _call_site: crate::schema_macro::crate_layout::CallSitePin,
    _not_send: std::marker::PhantomData<*const ()>,
}

/// Force proc-macro2's fallback implementation (spans carry real positions)
/// until the returned guard drops. Holds nest across threads: a worker's hold
/// never releases the force of the thread that started the parallel section.
///
/// The thread's call-site file is pinned first (`crate_layout::pin_call_site`):
/// under the forced fallback `Span::call_site()` has no file, and everything
/// run meanwhile on this thread would resolve `crate::` paths in the
/// `src/lib.rs` layout instead of the invoking target's.
pub fn force_fallback() -> Forced {
    let call_site = crate::schema_macro::crate_layout::pin_call_site();
    Forced {
        _hold: FALLBACK_FORCE.hold(set_fallback),
        _call_site: call_site,
        _not_send: std::marker::PhantomData,
    }
}

/// Whether a hold of [`force_fallback`] is out, on whatever thread.
pub fn fallback_forced() -> bool {
    *FALLBACK_FORCE.lock() > 0
}

/// Parse `content` with proc-macro2's fallback implementation forced, so
/// every span carries its real line / column (tokens parsed from a string
/// through the compiler bridge all carry the call-site span), and hand the
/// file to `read`.  Nothing parsed here may leave `read`: only plain data
/// does, so no fallback token is ever mixed with compiler tokens.
pub fn with_fallback_parse<T>(content: &str, read: impl FnOnce(&syn::File) -> T) -> Option<T> {
    let _forced = force_fallback();
    profile::bump(profile::Counter::FallbackParse);
    syn::parse_file(content).ok().map(|file| read(&file))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    thread_local! {
        static CALLS: std::cell::RefCell<Vec<bool>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    fn record(forced: bool) {
        CALLS.with(|calls| calls.borrow_mut().push(forced));
    }

    #[test]
    fn nested_holds_release_the_force_with_the_outermost() {
        let depth = ForceDepth::new();
        let outer = depth.hold(record);
        let inner = depth.hold(record);
        drop(inner);
        CALLS.with(|calls| assert_eq!(*calls.borrow(), [true]));
        drop(outer);
        CALLS.with(|calls| assert_eq!(*calls.borrow(), [true, false]));
        // A later hold switches the mode on again.
        drop(depth.hold(record));
        CALLS.with(|calls| assert_eq!(*calls.borrow(), [true, false, true, false]));
    }

    use super::*;

    /// (Other tests hold the force too, so only the state under a hold is known.)
    #[test]
    fn a_hold_is_seen_until_it_drops() {
        let hold = force_fallback();
        assert!(fallback_forced());
        drop(hold);
    }

    struct Len(usize);

    #[test]
    fn computes_once_per_content_version() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("a.rs");
        std::fs::write(&path, "fn a() {}").unwrap();
        super::super::bump_epoch();
        let calls = Cell::new(0);
        let compute = |content: &str| {
            calls.set(calls.get() + 1);
            Len(content.len())
        };
        assert_eq!(derived(&path, compute).unwrap().0, 9);
        super::super::bump_epoch();
        assert_eq!(derived(&path, compute).unwrap().0, 9);
        assert_eq!(calls.get(), 1, "unchanged content is served from the cache");

        // A size-changing edit is seen by the next epoch.
        std::fs::write(&path, "fn ab() {}").unwrap();
        super::super::bump_epoch();
        assert_eq!(derived(&path, compute).unwrap().0, 10);
        assert_eq!(calls.get(), 2);
    }

    /// A value served again in its epoch skips revalidation; a later epoch
    /// revalidates once and restamps it; a new content version drops every
    /// stale value of the file (and its old content) on the first recompute.
    #[test]
    fn epoch_stamps_and_stale_versions_are_dropped() {
        struct Other(usize);
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("a.rs");
        std::fs::write(&path, "x").unwrap();
        super::super::bump_epoch();
        let validated = |path: &Path| {
            DERIVED.with(|cache| {
                cache.borrow()[path]
                    .iter()
                    .map(|(_, entry)| entry.validated_epoch)
                    .collect::<Vec<_>>()
            })
        };
        let before = derived_computes();
        assert_eq!(derived(&path, |c| Len(c.len())).unwrap().0, 1);
        assert_eq!(derived(&path, |_| Other(7)).unwrap().0, 7);
        assert_eq!(derived(&path, |_| Len(99)).unwrap().0, 1, "same epoch");
        super::super::bump_epoch();
        let epoch = super::super::current_epoch();
        assert_eq!(derived(&path, |_| Len(99)).unwrap().0, 1, "next epoch");
        assert_eq!(validated(&path), [epoch, epoch - 1]);
        assert_eq!(derived_computes() - before, 2);

        std::fs::write(&path, "xy").unwrap();
        super::super::bump_epoch();
        assert_eq!(derived(&path, |c| Len(c.len())).unwrap().0, 2);
        assert_eq!(validated(&path).len(), 1, "the stale `Other` is dropped");
    }

    /// The names after `type` in a file (a stand-in for the alias name set).
    #[derive(PartialEq)]
    struct TypeNames(Vec<String>);

    fn type_names(content: &str) -> TypeNames {
        let words: Vec<&str> = content.split_whitespace().collect();
        TypeNames(
            words
                .windows(2)
                .filter(|pair| pair[0] == "type")
                .map(|pair| pair[1].to_string())
                .collect(),
        )
    }

    /// Early cut-off: a dependant of a file's derived name set survives an
    /// edit that leaves the set unchanged (a function body) and is invalidated
    /// by one that changes it (a new `type` alias); its deps hold the value,
    /// not the file, and an unreadable file is a value too.
    #[test]
    fn cutoff_dependants_follow_the_value_not_the_file() {
        use super::super::Tracked;
        let temp = tempfile::TempDir::new().unwrap();
        let other = temp.path().join("other.rs");
        let missing = temp.path().join("missing.rs");
        std::fs::write(&other, "type A = u8;\nfn f() -> u8 { 1 }").unwrap();
        super::super::bump_epoch();
        let names = || derived_cutoff(&other, type_names).map(|names| names.0.join(","));
        let mut memo = Tracked::compute(names);
        assert_eq!(memo.get().flatten().as_deref(), Some("A"));
        let (_, deps) = tracked::tracked(|| memo.get());
        assert_eq!(deps.count(), 1, "one cut-off input, no file fingerprint");

        std::fs::write(&other, "type A = u8;\nfn f() -> u8 { 1 + 22 }").unwrap();
        super::super::bump_epoch();
        assert_eq!(
            memo.get().flatten().as_deref(),
            Some("A"),
            "body edit: still valid"
        );
        assert!(deps.still_valid());

        std::fs::write(
            &other,
            "type A = u8;\ntype Foo = u16;\nfn f() -> u8 { 1 + 22 }",
        )
        .unwrap();
        super::super::bump_epoch();
        assert_eq!(memo.get(), None, "a new alias invalidates the dependant");
        assert!(!deps.still_valid());

        let mut absent = Tracked::compute(|| derived_cutoff(&missing, type_names).is_none());
        super::super::bump_epoch();
        assert_eq!(absent.get(), Some(true));
        std::fs::write(&missing, "type B = u8;").unwrap();
        super::super::bump_epoch();
        assert_eq!(absent.get(), None, "creating the file changes the value");
    }

    #[test]
    fn distinct_types_and_missing_files() {
        struct Other(usize);
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("a.rs");
        std::fs::write(&path, "x").unwrap();
        super::super::bump_epoch();
        assert_eq!(derived(&path, |c| Len(c.len())).unwrap().0, 1);
        assert_eq!(derived(&path, |_| Other(7)).unwrap().0, 7);
        assert!(derived(&temp.path().join("missing.rs"), |c| Len(c.len())).is_none());
    }

    #[test]
    fn fallback_parse_reports_lines_and_rejects_bad_input() {
        assert_eq!(
            with_fallback_parse("\n\nfn a() {}", |file| match &file.items[0] {
                syn::Item::Fn(f) => f.sig.ident.span().start().line,
                _ => 0,
            }),
            Some(3)
        );
        assert_eq!(with_fallback_parse("fn {", |_| ()), None);
    }

    /// R56-SMB1-L2: a value whose computation read another file (a signature's
    /// alias is expanded from its defining file) is served while that file is
    /// unchanged, and recomputed once only that file is edited.
    #[test]
    fn editing_a_file_the_computation_read_invalidates() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("a.rs");
        let other = temp.path().join("alias.rs");
        std::fs::write(&path, "fn a() {}").unwrap();
        std::fs::write(&other, "type A = u8;").unwrap();
        super::super::bump_epoch();
        let read_other = |_: &str| {
            Len(super::super::get_file_content(&other).map_or(0, |content| content.len()))
        };
        let before = derived_computes();
        assert_eq!(derived(&path, read_other).unwrap().0, 12);
        super::super::bump_epoch();
        assert_eq!(derived(&path, read_other).unwrap().0, 12);
        assert_eq!(
            derived_computes() - before,
            1,
            "unchanged inputs are served"
        );

        // Only the other file changes (its length too, so the fingerprint does).
        std::fs::write(&other, "type A = u16;").unwrap();
        super::super::bump_epoch();
        assert_eq!(derived(&path, read_other).unwrap().0, 13);
        assert_eq!(derived_computes() - before, 2);
    }

    /// A derived value whose computation canonicalized a path replays that
    /// answer when it is served again, and a worker seeded with the caller's
    /// canonical forms asks the file system for none of them.
    #[test]
    fn canonical_answers_follow_cached_values_and_seed_workers() {
        struct Canon(bool);
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("a.rs");
        let gone = temp.path().join("gone");
        std::fs::write(&path, "x").unwrap();
        super::super::bump_epoch();
        // Aged out of the racy window, so the value is plain (shareable).
        crate::trust::test_support::backdate(&path);
        let compute = |_: &str| Canon(canonicalize_cached(&gone).is_some());
        assert!(!derived(&path, compute).unwrap().0);
        let (served, deps) = tracked::tracked(|| derived(&path, compute).unwrap().0);
        assert!(!served);
        let plain = deps.plain().unwrap();
        assert!(plain.contains(&tracked::PlainDep::Canonical(gone.clone(), None)));

        let (epoch, snapshot) = (super::super::current_epoch(), canonical_snapshot());
        assert_eq!(snapshot.get(&gone), Some(&None));
        std::fs::write(&gone, "").unwrap();
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    assert!(canonical_snapshot().is_empty(), "nothing of this epoch");
                    install_canonical(epoch, &snapshot);
                    super::super::FILE_CACHE.with(|cache| cache.borrow_mut().epoch = epoch);
                    assert_eq!(canonicalize_cached(&gone), None, "the caller's answer");
                })
                .join()
                .unwrap();
        });
    }

    fn len_of(content: &str) -> usize {
        content.len()
    }

    fn words_of(content: &str) -> usize {
        content.split_whitespace().count()
    }

    /// Two cut-offs of one file with one value type but different compute
    /// functions are two inputs of the enclosing computation, not one (the
    /// dedup key carries the function's identity). The checks never run here.
    #[test]
    fn cutoffs_with_different_functions_are_distinct_inputs() {
        let path = Path::new("a.rs");
        let len: fn(&str) -> usize = len_of;
        let words: fn(&str) -> usize = words_of;
        // The cut-off functions are what the two keys distinguish: call them
        // once so each reads its content the way a real cut-off would.
        assert_eq!(len("héllo"), 6);
        assert_eq!(words(" a  b "), 2);
        let ((), deps) = tracked::tracked(|| {
            let check = || -> Box<dyn Fn() -> bool> { Box::new(|| true) };
            tracked::record_cutoff(path, TypeId::of::<usize>(), len as usize, check);
            tracked::record_cutoff(path, TypeId::of::<usize>(), words as usize, check);
        });
        assert_eq!(deps.count(), 2);
    }
}
