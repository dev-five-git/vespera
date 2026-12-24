//! What a value costs the `garde::Validate` impl `#[derive(Schema)]` writes, in heap
//! allocations (a deterministic number, unlike a timing): nothing for a value that passes,
//! the path and the message of each error for one that does not.
#![cfg(all(
    feature = "validation",
    // `jni` + `mimalloc` installs mimalloc as the global allocator.
    not(all(feature = "jni", feature = "mimalloc"))
))]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::BTreeMap;

use garde::Validate;
use vespera::Schema;

thread_local! {
    /// Allocations and reallocations of the current thread: libtest runs the tests of a
    /// file in parallel.
    static ALLOCS: Cell<usize> = const { Cell::new(0) };
}

struct Counting;

fn bump() {
    let _ = ALLOCS.try_with(|count| count.set(count.get() + 1));
}

// SAFETY: every method delegates to `System` with the same arguments; the thread-local
// counter cannot affect allocation correctness.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        bump();
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        bump();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// The allocations of `run`, and its result.
fn allocations<T>(run: impl FnOnce() -> T) -> (usize, T) {
    let before = ALLOCS.with(Cell::get);
    let result = run();
    (ALLOCS.with(Cell::get) - before, result)
}

type Count = u32;

#[derive(Schema)]
#[allow(dead_code)]
struct Line {
    #[schema(min_length = 1, max_length = 8)]
    sku: String,
    #[schema(minimum = 1, maximum = 9)]
    quantity: u32,
}

/// Every kind of rule but `format = "uri"`: parsing a URL allocates its result.
#[derive(Schema)]
#[allow(dead_code)]
struct Order {
    #[schema(min_length = 1, max_length = 12)]
    title: String,
    #[schema(pattern = "^[a-zé ]+$")]
    slug: String,
    #[schema(pattern = "^[a-zé ]+$", max_length = 12)]
    note: Option<String>,
    #[schema(format = "email")]
    email: String,
    #[schema(format = "ipv4")]
    host: Option<String>,
    #[schema(minimum = 0.1, maximum = 0.9)]
    ratio: f32,
    #[schema(minimum = 0.5, maximum = 9.5)]
    weight: Option<f64>,
    #[schema(minimum = 0.5, maximum = 7, value_type = u32)]
    count: Count,
    #[schema(min_items = 1, max_items = 4)]
    tags: Vec<String>,
    #[schema(dive, max_items = 4)]
    lines: Vec<Line>,
    #[schema(dive)]
    first: Option<Line>,
    #[schema(dive)]
    by_name: BTreeMap<String, Line>,
}

fn line(quantity: u32) -> Line {
    Line {
        sku: "a1".to_owned(),
        quantity,
    }
}

fn order() -> Order {
    Order {
        title: "한글 title".to_owned(),
        slug: "café au lait".to_owned(),
        note: Some("a note".to_owned()),
        email: "user@example.com".to_owned(),
        host: Some("127.0.0.1".to_owned()),
        ratio: 0.5,
        weight: Some(1.5),
        count: 3,
        tags: vec!["a".to_owned()],
        lines: vec![line(1), line(2)],
        first: Some(line(3)),
        by_name: BTreeMap::from([("a".to_owned(), line(4)), ("b".to_owned(), line(5))]),
    }
}

#[test]
fn a_value_that_passes_allocates_nothing() {
    let order = order();
    // The first value a pattern checks compiles it.
    assert!(order.validate().is_ok());
    let (allocated, valid) = allocations(|| order.validate().is_ok());
    assert!(valid);
    assert_eq!(allocated, 0);
}

/// An error allocates its path, its message and its place in the report. The path of a
/// nested value is made once for all of the errors below it.
#[test]
fn an_error_allocates_its_path_and_message_only() {
    let mut wrong = order();
    wrong.title = String::new();
    assert!(wrong.validate().is_err());
    let (one, report) = allocations(|| wrong.validate().unwrap_err());
    assert_eq!(report.to_string(), "title: length is lower than 1\n");
    assert_eq!(one, 3);

    wrong.count = 9;
    wrong.tags.clear();
    let (three, report) = allocations(|| wrong.validate().unwrap_err());
    assert_eq!(report.iter().count(), 3);
    assert_eq!(three, 7);

    let mut nested = order();
    nested.lines[1] = Line {
        sku: String::new(),
        quantity: 0,
    };
    let (two, report) = allocations(|| nested.validate().unwrap_err());
    assert_eq!(
        report.to_string(),
        "lines[1].sku: length is lower than 1\nlines[1].quantity: lower than 1\n"
    );
    assert_eq!(two, 7);
}
