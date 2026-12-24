//! What one typed extraction has read so far, against its
//! [`MultipartLimits`], and where the field parsers find it: in a task-local
//! of the extractor's task.

use std::cell::RefCell;

use super::MultipartLimits;

#[derive(Debug)]
pub(super) struct MultipartAggregateState {
    pub(super) limits: MultipartLimits,
    pub(super) total_bytes: usize,
    pub(super) fields: usize,
    /// The field being read is collected in memory whole: `EofGuard` then
    /// offers all of the body that is there instead of a slice at a time.
    collecting: bool,
}

impl MultipartAggregateState {
    pub(super) const fn new(limits: MultipartLimits) -> Self {
        Self {
            limits,
            total_bytes: 0,
            fields: 0,
            collecting: false,
        }
    }
}

thread_local! {
    /// The aggregate of the extraction this thread is polling: a task-local,
    /// which [`Entered`] swaps in for the time of a poll. `None` outside of
    /// one (a derived parser called by a unit test, a task of its own).
    static MULTIPART_AGGREGATE: RefCell<Option<MultipartAggregateState>> =
        const { RefCell::new(None) };
}

/// Makes `aggregate` the one of this thread until dropped, by return or by
/// the unwind of a parser that panicked.
pub(super) struct Entered<'a>(&'a mut Option<MultipartAggregateState>);

impl<'a> Entered<'a> {
    pub(super) fn new(aggregate: &'a mut Option<MultipartAggregateState>) -> Self {
        let mut entered = Self(aggregate);
        entered.swap();
        entered
    }

    fn swap(&mut self) {
        MULTIPART_AGGREGATE.with_borrow_mut(|current| std::mem::swap(current, self.0));
    }
}

impl Drop for Entered<'_> {
    fn drop(&mut self) {
        self.swap();
    }
}

/// Runs `f` on the aggregate of the extraction being polled, if there is one.
pub(super) fn with_aggregate<R>(f: impl FnOnce(&mut MultipartAggregateState) -> R) -> Option<R> {
    MULTIPART_AGGREGATE.with_borrow_mut(|aggregate| aggregate.as_mut().map(f))
}

/// Whether the field being read is collected in memory whole.
pub(super) fn collecting() -> bool {
    with_aggregate(|state| state.collecting).unwrap_or(false)
}

/// Sets [`collecting`] (outside the extractor scope there is no guard to tell).
pub(super) fn set_collecting(collecting: bool) {
    with_aggregate(|state| state.collecting = collecting);
}
