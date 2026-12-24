//! Results computed from several files, reused while none of them changed.
//!
//! [`derived`](super::derived) covers data read off ONE file and any other
//! file its computation read (`tracked` records them).  A module scope or a
//! type-alias resolution walks a module tree: which files it
//! opened (and which candidates it probed and found missing) is only known
//! while it runs.  [`tracked`] records every fingerprint and directory
//! listing the file cache serves during `compute`; [`Deps::still_valid`]
//! re-checks them all through the same per-epoch fingerprint cache — so a
//! dependency edited, created or deleted under rust-analyzer's long-lived
//! server invalidates the result in the next invocation, exactly like the
//! content cache itself.
//!
//! Nested tracking composes: a finished inner computation adds its
//! dependencies to the enclosing one, and validating a cached inner result
//! reads its dependencies through the cache again, which records them in the
//! enclosing computation too.

//!
//! A computation whose inputs are many and shared by many results (the crate
//! fingerprint every struct / FK lookup is validated against) records them as
//! ONE [`group`](tracked_group): each result stores, replays and revalidates a
//! single shared entry instead of a copy of every input, and the group's own
//! check runs once per epoch however many results hold it.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use super::FileFingerprint;
use super::profile::{self, Counter};

/// One input a tracked computation read. The path is shared (`Rc`): replaying
/// a cached value's inputs into an enclosing computation copies no path.
#[derive(Clone)]
enum Dep {
    /// A file's fingerprint (`None`: the file did not exist / was unreadable),
    /// and the text the computation read under it when that fingerprint is
    /// racy (see `contents`): such an input is valid while the file still reads
    /// that text, not merely while its metadata matches.
    File(Rc<Path>, Option<FileFingerprint>, Option<Arc<String>>),
    /// A directory's `.rs` listing fingerprint (see `ensure_file_list`).
    Dir(Rc<Path>, u64),
    /// The inputs of a [`tracked_group`] computation, as one shared input.
    Group(Rc<Group>),
    /// A value derived from a file, compared instead of the file (early
    /// cut-off, see [`super::derived_cutoff`]).
    Cutoff(Rc<Cutoff>),
    /// The canonical form [`super::canonicalize_cached`] answered for a path
    /// (`None`: it has none). No file read tells a retargeted symlink or a
    /// path that came into being, so the answer is an input of its own.
    Canonical(Rc<Path>, Option<Rc<Path>>),
}

/// Run `check` at most once per epoch through `checked` (`(epoch, valid)`),
/// in a frame of its own (the holder records the shared input itself). Under
/// rustc a valid input stays valid: nothing it reads can change.
fn checked_once(checked: &Cell<(u64, bool)>, check: impl FnOnce() -> bool) -> bool {
    let (epoch, stable) = super::epoch_and_stability();
    match checked.get() {
        (at, valid) if at == epoch || (valid && stable) => valid,
        _ => {
            let (valid, _) = in_frame(check);
            checked.set((epoch, valid));
            valid
        }
    }
}

/// A derived value an enclosing computation depends on: valid while the
/// value derived from the file's CURRENT content equals the one it read, so an
/// edit that leaves the value unchanged invalidates nothing. Compared by
/// equality, not by hash: a collision can never serve a stale result.
struct Cutoff {
    path: Rc<Path>,
    type_id: std::any::TypeId,
    /// The compute function's identity: two functions deriving different
    /// values from one file are different inputs, even for one value type.
    compute: usize,
    check: Box<dyn Fn() -> bool>,
    checked: Cell<(u64, bool)>,
}

/// The shared inputs of a [`tracked_group`] computation and the result of
/// their last check (`(epoch, valid)`): every input is read through the
/// per-epoch fingerprint cache, so a second check in the same epoch could
/// only agree.
struct Group {
    deps: Deps,
    checked: Cell<(u64, bool)>,
}

impl Group {
    fn still_valid(&self) -> bool {
        checked_once(&self.checked, || self.deps.still_valid())
    }
}

impl Dep {
    /// The sort / dedup key: files and directories by path, a group by
    /// identity.
    fn key(&self) -> (u8, &Path, usize, Option<std::any::TypeId>) {
        match self {
            Self::File(path, _, _) => (0, path, 0, None),
            Self::Dir(path, _) => (1, path, 0, None),
            Self::Group(group) => (2, Path::new(""), Rc::as_ptr(group) as usize, None),
            Self::Cutoff(cutoff) => (3, &cutoff.path, cutoff.compute, Some(cutoff.type_id)),
            Self::Canonical(path, _) => (4, path, 0, None),
        }
    }

    /// This input as plain data; `None` for a group or a cut-off.
    fn plain(&self) -> Option<PlainDep> {
        match self {
            Self::File(path, fingerprint, _) => {
                Some(PlainDep::File(path.to_path_buf(), *fingerprint))
            }
            Self::Dir(path, fingerprint) => Some(PlainDep::Dir(path.to_path_buf(), *fingerprint)),
            Self::Canonical(path, canonical) => Some(PlainDep::Canonical(
                path.to_path_buf(),
                canonical.as_deref().map(Path::to_path_buf),
            )),
            Self::Group(_) | Self::Cutoff(_) => None,
        }
    }
}

/// The inputs of one [`tracked`] computation, sorted without duplicates;
/// shared, so cloning a cached value's inputs is one count bump.
#[derive(Clone, Default)]
pub struct Deps(Rc<[Dep]>);

impl Deps {
    /// Add `other`'s inputs (a revalidated path-lookup entry keeps the inputs
    /// of its probe and of its resolution together). Both were read in the
    /// same epoch, so a path both hold has one fingerprint: kept once.
    pub(super) fn extend(&mut self, other: &Self) {
        let mut all: Vec<Dep> = self.0.iter().chain(other.0.iter()).cloned().collect();
        normalize(&mut all);
        self.0 = all.into();
    }

    /// How many inputs are stored (a group counts as one).
    pub fn count(&self) -> usize {
        self.0.len()
    }

    /// The inputs as plain, `Send` data (another thread, or a later process,
    /// can revalidate them with [`plain_still_valid`]); `None` when one is a
    /// group or a cut-off, which only this thread can check. A racy file's text
    /// is not part of the plain form (its fingerprint is): a holder of the plain
    /// form must judge that file itself ([`Self::plain_shareable`] does).
    pub fn plain(&self) -> Option<Vec<PlainDep>> {
        self.0.iter().map(Dep::plain).collect()
    }

    /// [`Self::plain`] for a record a later process checks: a cut-off, which
    /// only this thread can compare, is recorded as the file its value was
    /// derived from (with the fingerprint that file has in this epoch, the one
    /// the value was read under). The file reading the same implies the value
    /// is the same, so the record is only invalidated more often than the
    /// cut-off would be, never less. `None` when an input is a group.
    pub fn plain_by_file(&self) -> Option<Vec<PlainDep>> {
        self.0
            .iter()
            .map(|dep| match dep {
                Dep::Cutoff(cutoff) => Some(PlainDep::File(
                    cutoff.path.to_path_buf(),
                    untracked(|| super::get_file_fingerprint(&cutoff.path)),
                )),
                other => other.plain(),
            })
            .collect()
    }

    /// [`Self::plain`] for a value shared process-wide: `None` also when a file
    /// input is racy. Its fingerprint alone cannot vouch for the text read, and
    /// the shared form does not carry that text, so the value is recomputed
    /// instead of served on a metadata match.
    pub fn plain_shareable(&self) -> Option<Vec<PlainDep>> {
        let racy = self
            .0
            .iter()
            .any(|dep| matches!(dep, Dep::File(_, _, Some(_))));
        (!racy).then(|| self.plain()).flatten()
    }

    /// Whether every recorded input still reads the same. A file or listing
    /// is re-read through the cache (recording it in an enclosing
    /// computation); a group is recorded as itself.
    pub fn still_valid(&self) -> bool {
        self.0.iter().all(|dep| match dep {
            Dep::File(path, fingerprint, read) => {
                super::get_file_fingerprint(path) == *fingerprint
                    && text_unchanged(path, read.as_ref())
            }
            Dep::Dir(path, fingerprint) => super::dir_fingerprint(path) == *fingerprint,
            Dep::Group(group) => {
                let valid = group.still_valid();
                record_with(|| dep.clone());
                valid
            }
            Dep::Cutoff(cutoff) => {
                let valid = checked_once(&cutoff.checked, &cutoff.check);
                record_with(|| dep.clone());
                valid
            }
            // Asking again records the answer in the enclosing computation.
            Dep::Canonical(path, canonical) => {
                super::canonicalize_cached(path).as_deref() == canonical.as_deref()
            }
        })
    }
}

#[cfg(test)]
impl Deps {
    /// The inputs as text, one per entry (its kind and identity as
    /// [`Dep::key`] has them, its path, and whether a file was found): what
    /// two computations of one thread read can be compared.
    pub fn describe(&self) -> Vec<String> {
        let line = |dep: &Dep| {
            let (kind, path, id, _) = dep.key();
            let found = !matches!(dep, Dep::File(_, None, _));
            format!("{kind} {id} {} {found}", path.display())
        };
        self.0.iter().map(line).collect()
    }
}

/// One input of a tracked computation as plain data (see [`Deps::plain`]).
#[derive(Clone, PartialEq, Eq)]
pub enum PlainDep {
    /// A file's fingerprint (`None`: missing or unreadable).
    File(std::path::PathBuf, Option<FileFingerprint>),
    /// A directory's `.rs` listing fingerprint.
    Dir(std::path::PathBuf, u64),
    /// A path's canonical form (`None`: it has none).
    Canonical(std::path::PathBuf, Option<std::path::PathBuf>),
}

/// Whether the file at `path` still reads `read`, the text a racy input was read
/// as (`None`: no text was recorded, the fingerprint decided). Read through the
/// file cache, which re-reads a racy entry once per epoch.
fn text_unchanged(path: &Path, read: Option<&Arc<String>>) -> bool {
    read.is_none_or(|read| {
        super::get_file_content(path).is_some_and(|now| Arc::ptr_eq(&now, read) || *now == **read)
    })
}

/// Whether every input of `deps` still reads the same on this thread. Each is
/// read through the file cache, so an enclosing [`tracked`] computation
/// records it as if it had read it itself.
pub fn plain_still_valid(deps: &[PlainDep]) -> bool {
    deps.iter().all(|dep| match dep {
        PlainDep::File(path, fingerprint) => super::get_file_fingerprint(path) == *fingerprint,
        PlainDep::Dir(path, fingerprint) => super::dir_fingerprint(path) == *fingerprint,
        PlainDep::Canonical(path, canonical) => super::canonicalize_cached(path) == *canonical,
    })
}

/// Sort and keep one input of each key. A file read twice keeps the text of
/// either read, so a racy input is still checked against the text it had.
fn normalize(deps: &mut Vec<Dep>) {
    deps.sort_by(|a, b| a.key().cmp(&b.key()));
    deps.dedup_by(|later, kept| {
        if later.key() != kept.key() {
            return false;
        }
        if let (Dep::File(_, _, kept_text), Dep::File(_, _, later_text)) = (kept, later)
            && kept_text.is_none()
        {
            kept_text.clone_from(later_text);
        }
        true
    });
}

/// One active [`tracked`] computation: the inputs recorded so far, and the
/// input lists of the cached values already replayed into it (kept alive, so
/// a list's address is its identity). A computation that asks for one cached
/// value many times (a garde walk asks for a module's scope once per name it
/// resolves) records that value's inputs once: a second copy adds nothing
/// [`normalize`] keeps, and made the frame, and the sort that ends it, grow
/// with every lookup.
#[derive(Default)]
struct Recording {
    deps: Vec<Dep>,
    replayed: std::collections::HashMap<*const Dep, Deps>,
}

thread_local! {
    /// One frame per active [`tracked`] computation, innermost last.
    static FRAMES: RefCell<Vec<Recording>> = const { RefCell::new(Vec::new()) };
}

/// Push the input `make` builds onto the innermost frame. Outside any
/// [`tracked`] computation nothing is built: no path is copied.
fn record_with(make: impl FnOnce() -> Dep) {
    FRAMES.with(|frames| {
        if let Some(frame) = frames.borrow_mut().last_mut() {
            profile::bump(Counter::DepsReplayed);
            frame.deps.push(make());
        }
    });
}

/// Record a file fingerprint the cache served (no-op outside [`tracked`]).
pub(super) fn record_file(path: &Path, fingerprint: Option<FileFingerprint>) {
    record_with(|| Dep::File(Rc::from(path), fingerprint, None));
}

/// Record the text the innermost computation read `path` as, for the file
/// input the cache recorded last (the racy case: see [`Dep::File`]). A no-op
/// outside [`tracked`] or when no input of `path` was recorded there.
pub(super) fn attach_content(path: &Path, content: &Arc<String>) {
    FRAMES.with(|frames| {
        let mut frames = frames.borrow_mut();
        let Some(frame) = frames.last_mut() else {
            return;
        };
        let recorded = frame
            .deps
            .iter_mut()
            .rev()
            .find(|dep| matches!(dep, Dep::File(recorded, _, _) if **recorded == *path));
        if let Some(Dep::File(_, _, text)) = recorded {
            *text = Some(Arc::clone(content));
        }
    });
}

/// Record a directory listing the cache served (no-op outside [`tracked`]).
pub(super) fn record_dir(path: &Path, fingerprint: u64) {
    record_with(|| Dep::Dir(Rc::from(path), fingerprint));
}

/// Record a canonical form the memo served (no-op outside [`tracked`]): a
/// value served from any cache replays it with its other inputs, so a result
/// built on a cached value depends on it like one that asked itself.
pub(super) fn record_canonical(path: &Path, canonical: Option<&Path>) {
    record_with(|| Dep::Canonical(Rc::from(path), canonical.map(Rc::from)));
}

/// Record that the enclosing computation read the `type_id` value derived
/// from `path`; `check` (built only inside a frame) tells whether the current
/// content still derives an equal value.
pub(super) fn record_cutoff(
    path: &Path,
    type_id: std::any::TypeId,
    compute: usize,
    check: impl FnOnce() -> Box<dyn Fn() -> bool>,
) {
    record_with(|| {
        Dep::Cutoff(Rc::new(Cutoff {
            path: Rc::from(path),
            type_id,
            compute,
            check: check(),
            checked: Cell::new((super::current_epoch(), true)),
        }))
    });
}

/// Record the inputs of a cached value served WITHOUT re-reading them (the
/// epoch fast path, or a revalidated entry): the enclosing computation depends
/// on them exactly as if it had read them itself (R23-M1). Without this, a
/// memo built on such a lookup would miss the source file it depends on.
pub(super) fn replay(deps: &Deps) {
    FRAMES.with(|frames| {
        if let Some(frame) = frames.borrow_mut().last_mut()
            && frame
                .replayed
                .insert(deps.0.as_ptr(), deps.clone())
                .is_none()
        {
            profile::add(Counter::DepsReplayed, deps.0.len());
            frame.deps.extend(deps.0.iter().cloned());
        }
    });
}

/// Pops a [`tracked`] computation's frame even if it panics (declared
/// outside the generic function: one non-generic `Drop` impl).
struct Frame;

impl Drop for Frame {
    fn drop(&mut self) {
        FRAMES.with(|frames| frames.borrow_mut().pop());
    }
}

/// Run `compute` in a fresh frame and return its sorted, deduplicated inputs.
fn in_frame<T>(compute: impl FnOnce() -> T) -> (T, Vec<Dep>) {
    FRAMES.with(|frames| frames.borrow_mut().push(Recording::default()));
    let frame = Frame;
    let value = compute();
    // Popped here instead of by the guard (which only covers a panic).
    std::mem::forget(frame);
    let mut deps = FRAMES
        .with(|frames| frames.borrow_mut().pop())
        .unwrap_or_default()
        .deps;
    normalize(&mut deps);
    (value, deps)
}

/// Run `compute` with its file-cache reads recorded nowhere (the caller
/// records what it depends on itself).
pub(super) fn untracked<T>(compute: impl FnOnce() -> T) -> T {
    in_frame(compute).0
}

/// Add `deps` to the enclosing computation (it depends on them too).
fn extend_parent(deps: &Deps) {
    FRAMES.with(|frames| {
        if let Some(parent) = frames.borrow_mut().last_mut() {
            parent.deps.extend(deps.0.iter().cloned());
        }
    });
}

/// Run `compute`, returning its result with every file-cache input it read.
pub fn tracked<T>(compute: impl FnOnce() -> T) -> (T, Deps) {
    let (value, deps) = in_frame(compute);
    let deps = Deps(deps.into());
    extend_parent(&deps);
    (value, deps)
}

/// [`tracked`], with the inputs kept as ONE shared group (validated once per
/// epoch): the returned [`Deps`] and the enclosing computation hold the group,
/// not a copy of each input.
pub fn tracked_group<T>(compute: impl FnOnce() -> T) -> (T, Deps) {
    let (value, deps) = in_frame(compute);
    let group = Group {
        deps: Deps(deps.into()),
        checked: Cell::new((super::current_epoch(), true)),
    };
    let deps = Deps(Rc::from([Dep::Group(Rc::new(group))]));
    extend_parent(&deps);
    (value, deps)
}

/// A map of [`Tracked`] entries that stays bounded in a long-lived server:
/// an insert in a sweep epoch drops the entries not confirmed for
/// `sweep::STALE_AFTER` epochs (see `sweep`). Under rustc nothing is dropped.
pub struct TrackedMemo<K, T> {
    entries: std::collections::HashMap<K, Tracked<T>>,
    swept: u64,
}

impl<K: std::hash::Hash + Eq, T: Clone> TrackedMemo<K, T> {
    /// An empty memo.
    pub fn new() -> Self {
        Self {
            entries: std::collections::HashMap::new(),
            swept: 0,
        }
    }

    /// The value of `key` while its inputs are unchanged ([`Tracked::get`]).
    pub fn get<Q>(&mut self, key: &Q) -> Option<T>
    where
        K: std::borrow::Borrow<Q>,
        Q: std::hash::Hash + Eq + ?Sized,
    {
        self.entries.get_mut(key).and_then(Tracked::get)
    }

    /// How many entries are held.
    pub fn count(&self) -> usize {
        self.entries.len()
    }

    /// The inputs the entry of `key` was computed from ([`Deps::describe`]).
    #[cfg(test)]
    pub fn inputs_of(&self, key: &K) -> Option<Vec<String>> {
        self.entries.get(key).map(|entry| entry.deps.describe())
    }

    /// The values held, as computed (unvalidated): what the memo keeps alive.
    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.entries.values().map(Tracked::peek)
    }

    /// Store `entry` for `key`, sweeping stale entries first when due.
    pub fn insert(&mut self, key: K, entry: Tracked<T>) {
        if let Some(oldest) = super::sweep::due(&mut self.swept) {
            self.drop_before(oldest);
        }
        self.entries.insert(key, entry);
    }

    /// Drop the entries last confirmed before epoch `oldest`.
    pub(super) fn drop_before(&mut self, oldest: u64) {
        self.entries
            .retain(|_, entry| entry.validated_epoch >= oldest);
    }
}

/// A cross-invocation memo entry: the value, its inputs and the epoch they
/// were last confirmed in (checked once per epoch).
pub struct Tracked<T> {
    value: T,
    deps: Deps,
    validated_epoch: u64,
}

impl<T: Clone> Tracked<T> {
    /// Run `compute` tracked.
    pub fn compute(compute: impl FnOnce() -> T) -> Self {
        let (value, deps) = tracked(compute);
        Self::of(value, deps)
    }

    /// `value`, computed just now from the inputs `deps`: one [`tracked`]
    /// computation may give more than one value to keep (a module's struct
    /// index and its scope come from one parse of its files).
    pub fn of(value: T, deps: Deps) -> Self {
        Self {
            value,
            deps,
            validated_epoch: super::current_epoch(),
        }
    }

    /// The value as computed (unvalidated).
    pub const fn peek(&self) -> &T {
        &self.value
    }

    /// The value while its inputs are unchanged (confirmed once per epoch).
    /// Confirming reads the inputs through the file cache, so an enclosing
    /// [`tracked`] computation records them.
    pub fn get(&mut self) -> Option<T> {
        let (epoch, stable) = super::epoch_and_stability();
        // Same epoch, or sources that cannot change in this process (rustc:
        // every input reads back the fingerprint it was recorded with, a
        // group or cut-off found valid stays valid): only report the inputs
        // to an enclosing computation.
        if self.validated_epoch == epoch || stable {
            replay(&self.deps);
        } else {
            if !self.deps.still_valid() {
                profile::bump(Counter::TrackedMiss);
                return None;
            }
            self.validated_epoch = epoch;
        }
        Some(self.value.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_reads_and_detects_edits_creations_and_listings() {
        let temp = tempfile::TempDir::new().unwrap();
        let present = temp.path().join("a.rs");
        let absent = temp.path().join("b.rs");
        std::fs::write(&present, "x").unwrap();
        super::super::bump_epoch();
        let mut memo = Tracked::compute(|| {
            let found = super::super::get_file_content(&present).is_some();
            let missing = super::super::get_file_content(&absent).is_none();
            let listed = super::super::list_rs_files(temp.path()).len();
            (found, missing, listed)
        });
        assert_eq!(memo.get(), Some((true, true, 1)));
        super::super::bump_epoch();
        assert_eq!(memo.get(), Some((true, true, 1)), "unchanged inputs");

        // An outer computation inherits a cached inner result's inputs.
        let (_, outer) = tracked(|| memo.get());
        assert!(outer.still_valid());
        assert!(!outer.0.is_empty());

        // Creating a probed-but-missing file invalidates.
        std::fs::write(&absent, "y").unwrap();
        super::super::bump_epoch();
        assert_eq!(memo.get(), None);
        assert!(!outer.still_valid());

        // Editing a read file invalidates.
        let mut memo =
            Tracked::compute(|| super::super::get_file_content(&present).map(|c| c.len()));
        std::fs::write(&present, "xyz").unwrap();
        super::super::bump_epoch();
        assert_eq!(memo.get(), None);

        // A listing alone: a new file in the directory invalidates.
        let mut memo = Tracked::compute(|| super::super::list_rs_files(temp.path()).len());
        super::super::bump_epoch();
        assert_eq!(memo.get(), Some(2));
        std::fs::write(temp.path().join("c.rs"), "z").unwrap();
        super::super::bump_epoch();
        assert_eq!(memo.get(), None);
    }

    /// A group is one shared input: recorded as itself in the enclosing
    /// computation, deduplicated by identity, invalidated by any member, and
    /// recorded again when a holder is revalidated.
    #[test]
    fn groups_are_shared_inputs() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("a.rs");
        std::fs::write(&path, "x").unwrap();
        super::super::bump_epoch();
        let ((group, inner), outer) = tracked(|| {
            let (_, group) = tracked_group(|| super::super::get_file_content(&path));
            let ((), inner) = tracked(|| replay(&group));
            (group, inner)
        });
        assert_eq!((group.count(), inner.count(), outer.count()), (1, 1, 1));
        let mut both = outer.clone();
        both.extend(&inner);
        assert_eq!(both.count(), 1, "one group, deduplicated by identity");
        super::super::bump_epoch();
        let ((), revalidated) = tracked(|| assert!(outer.still_valid()));
        assert_eq!(revalidated.count(), 1, "the group is recorded as itself");

        std::fs::write(&path, "xy").unwrap();
        super::super::bump_epoch();
        assert!(!group.still_valid());
        assert!(!outer.still_valid(), "checked once per epoch, same answer");
    }

    /// Under rustc a group found valid stays valid in later epochs without a
    /// re-check (its inputs cannot change).
    #[test]
    fn stable_sources_keep_a_valid_group_valid() {
        let _args = crate::env_access::test_env::set_var(
            crate::env_access::COMPILER_ARGS_KEY,
            "rustc\n--crate-name\napp",
        );
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("a.rs");
        std::fs::write(&path, "x").unwrap();
        super::super::bump_epoch();
        let (_, group) = tracked_group(|| super::super::get_file_content(&path));
        std::fs::remove_file(&path).unwrap();
        super::super::bump_epoch();
        assert!(group.still_valid());
    }

    /// L2: a canonical answer is an input like a file read. A value served
    /// from a memo (no live `canonicalize` call) replays it into the enclosing
    /// computation, it travels as plain data, and a path that comes into
    /// being invalidates what asked about it.
    #[test]
    fn canonical_answers_are_inputs_replayed_by_cached_values() {
        let temp = tempfile::TempDir::new().unwrap();
        let here = temp.path().to_path_buf();
        let gone = here.join("gone.rs");
        super::super::bump_epoch();
        let mut memo = Tracked::compute(|| {
            (
                super::super::canonicalize_cached(&here).is_some(),
                super::super::canonicalize_cached(&gone).is_some(),
            )
        });
        // Served from the memo: nothing is canonicalized, both answers are
        // still reported.
        let (served, outer) = tracked(|| memo.get());
        assert_eq!(served, Some((true, false)));
        let plain = outer.plain().expect("plain inputs");
        assert_eq!(plain.len(), 2);
        assert!(plain.contains(&PlainDep::Canonical(gone.clone(), None)));
        assert!(matches!(&plain[0], PlainDep::Canonical(path, Some(_)) if *path == here));
        assert!(plain_still_valid(&plain));

        std::fs::write(&gone, "").unwrap();
        super::super::bump_epoch();
        assert!(!plain_still_valid(&plain));
        assert!(!outer.still_valid());
        assert_eq!(memo.get(), None, "the path now has a canonical form");
    }

    /// A racy file input (its mtime inside the racy window) is valid while the
    /// file still reads the text the computation saw: a same-length rewrite
    /// with the mtime restored, invisible to the fingerprint, invalidates it,
    /// and such a value is not shared (its plain form is `None`).
    #[test]
    fn racy_inputs_are_checked_by_text() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("a.rs");
        std::fs::write(&path, "fn a() {}").unwrap();
        crate::trust::test_support::make_racy(&path);
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        super::super::bump_epoch();
        let (len, deps) = tracked(|| super::super::get_file_content(&path).map(|c| c.len()));
        assert_eq!(len, Some(9));
        assert!(
            deps.plain_shareable().is_none(),
            "a racy text is not shared"
        );
        assert!(
            deps.plain().is_some(),
            "the record form keeps the fingerprint"
        );
        assert!(deps.still_valid());

        std::fs::write(&path, "fn b() {}").unwrap();
        crate::trust::test_support::set_mtime(&path, modified);
        super::super::bump_epoch();
        assert!(!deps.still_valid(), "the text changed under the same stat");
    }

    /// Attaching the text of a file the computation recorded no input for is a
    /// no-op: nothing is recorded, nothing is refreshed.
    #[test]
    fn attach_content_without_a_recorded_input_records_nothing() {
        let content = Arc::new(String::from("fn a() {}"));
        let ((), deps) = tracked(|| attach_content(Path::new("nowhere.rs"), &content));
        assert_eq!(deps.count(), 0);
    }

    /// A computation that reads a racy file, then again in a later epoch (the
    /// racy entry is no longer confirmed, so the file is read again), records
    /// the text of each read: the second read refreshes the `Dep::File` the
    /// first one recorded, and the computation is still valid against it.
    #[test]
    fn racy_text_is_refreshed_by_a_read_in_a_later_epoch() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("a.rs");
        std::fs::write(&path, "fn a() {}").unwrap();
        crate::trust::test_support::make_racy(&path);
        super::super::bump_epoch();
        let ((first, second), deps) = tracked(|| {
            let first = super::super::get_file_content(&path).map(|c| c.len());
            super::super::bump_epoch();
            let second = super::super::get_file_content(&path).map(|c| c.len());
            (first, second)
        });
        assert_eq!((first, second), (Some(9), Some(9)));
        assert!(
            deps.plain_shareable().is_none(),
            "a racy text is not shared"
        );
        assert!(deps.still_valid());
    }

    /// A computation that is served one cached value many times records that
    /// value's inputs once: every further copy made the frame grow (a garde
    /// walk over a module with 20 glob imports recorded 12 000 inputs, 400 of
    /// them distinct, and sorted them all).
    #[test]
    fn a_cached_values_inputs_are_replayed_once_per_computation() {
        let temp = tempfile::TempDir::new().unwrap();
        let (first, second) = (temp.path().join("a.rs"), temp.path().join("b.rs"));
        std::fs::write(&first, "x").unwrap();
        std::fs::write(&second, "y").unwrap();
        super::super::bump_epoch();
        let mut one = Tracked::compute(|| super::super::get_file_content(&first).is_some());
        let mut other = Tracked::compute(|| super::super::get_file_content(&second).is_some());
        let recorded =
            || FRAMES.with(|frames| frames.borrow().last().map(|frame| frame.deps.len()));
        let (counts, deps) = tracked(|| {
            let served = (one.get(), recorded());
            let again = (one.get(), one.get(), recorded());
            let both = (other.get(), other.get(), recorded());
            (served.1, again.2, both.2)
        });
        assert_eq!(counts, (Some(1), Some(1), Some(2)));
        assert_eq!(deps.count(), 2);
        // Each computation records them for itself.
        let (_, inner) = tracked(|| one.get());
        assert_eq!(inner.count(), 1);
    }

    /// Taking a cached value's inputs once is per computation, never per
    /// value: every computation the value is served to depends on them, and is
    /// invalidated by an edit. A computation nested in one that was served
    /// already, two side by side, one served after an untracked read of the
    /// same value, one that starts after another panicked while holding the
    /// list, and an input list that grew (a new list, another address) all
    /// record the inputs.
    #[test]
    fn every_computation_served_a_cached_value_records_its_inputs() {
        let temp = tempfile::TempDir::new().unwrap();
        let (path, extra) = (temp.path().join("a.rs"), temp.path().join("b.rs"));
        std::fs::write(&path, "x").unwrap();
        std::fs::write(&extra, "y").unwrap();
        super::super::bump_epoch();
        let mut value = Tracked::compute(|| super::super::get_file_content(&path).is_some());
        let (_, more) = tracked(|| super::super::get_file_content(&extra).is_some());

        let (nested, outer) = tracked(|| {
            value.get();
            tracked(|| value.get()).1
        });
        let ((first, second), around) = tracked(|| {
            let first = tracked(|| value.get()).1;
            (first, tracked(|| value.get()).1)
        });
        let ((), after_untracked) = tracked(|| {
            untracked(|| value.get());
            value.get();
        });
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            tracked(|| {
                value.get();
                panic!("boom")
            })
        }));
        assert!(panicked.is_err());
        let (_, after_panic) = tracked(|| value.get());
        let mut grown = first.clone();
        grown.extend(&more);
        let ((), both) = tracked(|| {
            replay(&first);
            replay(&grown);
            replay(&grown);
        });
        assert_eq!(both.count(), 2);

        let served = [
            nested,
            outer,
            first,
            second,
            around,
            after_untracked,
            after_panic,
            both,
        ];
        assert!(
            served
                .iter()
                .all(|deps| deps.count() >= 1 && deps.still_valid())
        );
        std::fs::write(&path, "xy").unwrap();
        super::super::bump_epoch();
        assert!(served.iter().all(|deps| !deps.still_valid()));
        assert_eq!(value.get(), None);
    }

    #[test]
    fn nested_tracking_propagates_and_survives_panics() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("a.rs");
        std::fs::write(&path, "x").unwrap();
        super::super::bump_epoch();
        let ((), outer) = tracked(|| {
            let (_, inner) = tracked(|| super::super::get_file_content(&path));
            assert_eq!(inner.0.len(), 1);
        });
        assert_eq!(outer.0.len(), 1);
        let caught = std::panic::catch_unwind(|| tracked::<()>(|| panic!("boom")));
        assert!(caught.is_err());
        FRAMES.with(|frames| assert!(frames.borrow().is_empty()));
        // Outside any computation nothing is recorded.
        record_file(&path, None);
        FRAMES.with(|frames| assert!(frames.borrow().is_empty()));
    }
}
