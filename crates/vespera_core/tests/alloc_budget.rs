//! Heap budget of reading a document back.
//!
//! The macros read the specs of merged apps (`merge = [...]`), and cargo builds
//! them unoptimised, so every allocation counts. What a parsed value has to
//! allocate is what a clone of it allocates; the budgets are what parsing may
//! add to that.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use rstest::rstest;
use serde::de::DeserializeOwned;
use vespera_core::openapi::OpenApi;
use vespera_core::route::PathItem;
use vespera_core::schema::{Reference, Schema, SchemaRef, schema_name_of_ref};

thread_local! {
    /// Allocations (and reallocations) of this thread.
    static COUNT: Cell<usize> = const { Cell::new(0) };
}

struct Counting;

fn count() {
    let _ = COUNT.try_with(|count| count.set(count.get() + 1));
}

// SAFETY: every method delegates to `System` with the same arguments; the
// counter is a const-initialised thread-local without a destructor.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// The allocations of `run`, and what it returned.
fn counted<T>(run: impl FnOnce() -> T) -> (usize, T) {
    let before = COUNT.with(Cell::get);
    let value = run();
    (COUNT.with(Cell::get) - before, value)
}

fn parse<T: DeserializeOwned + Clone>(json: &str) -> (usize, usize) {
    let (parsed, value) = counted(|| serde_json::from_str::<T>(json).expect("valid"));
    let (cloned, clone) = counted(|| value.clone());
    drop(clone);
    (parsed, cloned)
}

const FIELDS: &str = r#"{"type":["string","null"],"format":"uuid","minLength":1,"maxLength":36,"description":"d","deprecated":true,"readOnly":true}"#;
const OBJECT: &str = r##"{"type":"object","required":["id"],"properties":{"id":{"type":"integer","minimum":1},"tags":{"type":"array","items":{"type":"string"}},"owner":{"$ref":"#/components/schemas/User"}},"x-tag":1}"##;
const PATH: &str = r##"{"summary":"s","get":{"operationId":"list","parameters":[{"name":"page","in":"query","schema":{"type":"integer"}}],"responses":{"200":{"description":"ok","content":{"application/json":{"schema":{"$ref":"#/components/schemas/User"}}}}}},"x-owner":"team"}"##;
const DOCUMENT: &str = r#"{"openapi":"3.1.0","info":{"title":"t","version":"1"},"paths":{"/a":{"get":{"responses":{"200":{"description":"ok"}}}},"/b":{"post":{"responses":{"204":{"description":"none"}}}}},"components":{"schemas":{"User":{"type":"object","properties":{"name":{"type":"string"}}},"Role":{"type":"string","enum":["a","b"]}}}}"#;

#[rstest]
#[case::schema_keywords(parse::<Schema>, FIELDS, 1)]
#[case::object_schema(parse::<SchemaRef>, OBJECT, 0)]
#[case::path_item(parse::<PathItem>, PATH, 31)]
#[case::document(parse::<OpenApi>, DOCUMENT, 14)]
fn parsing_allocates_little_more_than_the_value_holds(
    #[case] parse: fn(&str) -> (usize, usize),
    #[case] json: &str,
    #[case] budget: usize,
) {
    let (parsed, cloned) = parse(json);
    eprintln!("parsed {parsed}, a clone {cloned}: {json:.60}");
    assert!(
        parsed <= cloned + budget,
        "{parsed} allocations to parse, {cloned} to clone"
    );
}

/// The name of a component is copied once on either way.
#[test]
fn a_component_name_is_copied_once() {
    let (built, reference) = counted(|| Reference::schema("CreateUserRequest"));
    assert_eq!(reference.ref_path, "#/components/schemas/CreateUserRequest");
    let (read, name) = counted(|| schema_name_of_ref(&reference.ref_path));
    assert_eq!(name.as_deref(), Some("CreateUserRequest"));
    assert_eq!((built, read), (1, 1));
}
