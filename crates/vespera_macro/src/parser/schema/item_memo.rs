//! Parsed stored definitions, reused while one conversion runs.
//!
//! One schema conversion parses the same stored definition (a struct / enum
//! source string) again and again: a generic instance (`Page<User>`) parses
//! its definition, a flattened member's definition is parsed to classify it
//! (`local_item`) and again to build it (`resolve_name`), and every `$ref`
//! reads its definition's `#[schema(ref)]`. [`parse_item`] serves those parses
//! from a memo installed by [`with_item_memo`] around a top-level conversion.
//!
//! A parse holds compiler-bridge tokens on a thread that runs the macro, so
//! there the memo is dropped when the outermost conversion returns (nothing
//! parsed may outlive the invocation, see `schema_def::parse_schema_def`). A
//! thread without the compiler's proc-macro API (the document generator's
//! parallel workers, unit tests) only ever holds `proc_macro2` fallback
//! tokens, plain heap data, so there the memo is kept for the thread's life
//! (bounded by [`MAX_ITEMS`]) and shared by its later conversions. A parse is
//! a function of the definition text alone, so a kept entry is never stale.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

use super::type_schema::with_default_arguments;

/// Entries a kept memo holds before it starts over.
const MAX_ITEMS: usize = 1024;

/// The memo shares each parse: a hit is a reference-count bump, not a deep
/// copy of the syntax tree (flatten classification reads the same item
/// several times per member).
type Memo = HashMap<Box<str>, Option<Rc<syn::Item>>>;

thread_local! {
    static ITEMS: RefCell<Option<Memo>> = const { RefCell::new(None) };
    /// Whether a conversion is in progress on this thread.
    static CONVERTING: Cell<bool> = const { Cell::new(false) };
}

/// Drops the memo when its owner ends on a thread that runs the macro, and
/// what the conversion resolved (plain data, but of its own definitions) when
/// the outermost one ends.
struct Scope {
    owner: bool,
    outermost: bool,
}

impl Drop for Scope {
    fn drop(&mut self) {
        if self.outermost {
            CONVERTING.with(|converting| converting.set(false));
            super::struct_schema::forget_resolutions();
        }
        if self.owner && on_compiler_thread() {
            ITEMS.with(|items| *items.borrow_mut() = None);
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Test probe: act as a thread that runs the macro.
    static COMPILER_THREAD: Cell<bool> = const { Cell::new(false) };
}

/// Whether this thread runs the macro (its parses hold compiler tokens).
fn on_compiler_thread() -> bool {
    #[cfg(test)]
    if COMPILER_THREAD.with(Cell::get) {
        return true;
    }
    proc_macro::is_available()
}

/// Run `convert` with [`parse_item`] memoised (a nested call shares the memo).
pub fn with_item_memo<T>(convert: impl FnOnce() -> T) -> T {
    let owner = ITEMS.with(|items| {
        let mut items = items.borrow_mut();
        items.is_none() && items.replace(HashMap::new()).is_none()
    });
    let outermost = !CONVERTING.with(|converting| converting.replace(true));
    let _scope = Scope { owner, outermost };
    convert()
}

#[cfg(test)]
thread_local! {
    /// Test probe: definitions parsed on this thread.
    pub(super) static PARSES: Cell<usize> = const { Cell::new(0) };
}

fn parse(definition: &str) -> syn::Result<Rc<syn::Item>> {
    #[cfg(test)]
    PARSES.set(PARSES.get() + 1);
    syn::parse_str::<syn::Item>(definition).map(Rc::new)
}

/// The definition a documented type is stored as, for the one conversion that
/// builds its component: the memo's parse where another type opened it before,
/// else a parse the memo does NOT keep. A worker's memo lives as long as the
/// worker, and the items of all the types it builds took half as much memory
/// again as the rest of a large document.
///
/// The component is the type as a use without arguments means it
/// ([`named_alone`]).
pub fn parse_own_item(definition: &str) -> syn::Result<Rc<syn::Item>> {
    let opened = ITEMS.with_borrow(|items| items.as_ref()?.get(definition).cloned().flatten());
    opened
        .map_or_else(|| parse(definition), Ok)
        .map(named_alone)
}

/// `item` with the defaults of its parameters, if they are what a use without
/// arguments gives it ([`with_default_arguments`]).
pub(super) fn named_alone(item: Rc<syn::Item>) -> Rc<syn::Item> {
    with_default_arguments(&item).map_or(item, Rc::new)
}

/// `syn::parse_str::<syn::Item>(definition)`, through the memo when one is
/// installed (see the module docs). The result is shared with the memo: read
/// it through `&*`, do not expect to own it.
pub(super) fn parse_item(definition: &str) -> Option<Rc<syn::Item>> {
    let hit = ITEMS.with(|items| {
        items
            .borrow()
            .as_ref()
            .map(|memo| memo.get(definition).cloned())
    });
    match hit {
        // No memo installed, or a miss: parse.
        None => parse(definition).ok(),
        Some(Some(parsed)) => parsed,
        Some(None) => {
            let parsed = parse(definition).ok();
            // (The memo found above is still installed: parsing cannot drop it.)
            ITEMS.with(|items| {
                items.borrow_mut().as_mut().map(|memo| {
                    if memo.len() >= MAX_ITEMS {
                        memo.clear();
                    }
                    memo.insert(definition.into(), parsed.clone())
                })
            });
            parsed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `$ref` parses its target only when the target's text may hold the
    /// attribute argument asked for (`#[schema(ref)]`, `#[schema(name)]`):
    /// `#[schema(..)]` on its fields is no reason to.
    #[test]
    fn a_reference_parses_only_a_definition_with_an_override() {
        use std::collections::HashSet;
        let definitions = HashMap::from([
            (
                "Customer",
                "struct Customer { #[schema(minimum = 1)] name: u8, #[serde(rename = \"r\")] href: u8 }",
            ),
            (
                "Named",
                "#[schema(name = \"Other\")] struct Named { a: u8 }",
            ),
            ("Moved", "#[schema(ref = \"Else\")] struct Moved { a: u8 }"),
        ]);
        let known: HashSet<&str> = definitions.keys().copied().collect();
        let references = |ty: &str| {
            let ty: syn::Type = syn::parse_str(ty).unwrap();
            let before = PARSES.get();
            let schema = super::super::parse_type_to_schema_ref(&ty, &known, &definitions);
            (
                serde_json::to_string(&schema).unwrap(),
                PARSES.get() - before,
            )
        };
        for (ty, target, parses) in [
            ("Customer", "Customer", 0),
            ("Named", "Other", 1),
            ("Named", "Other", 0),
            ("Moved", "Else", 1),
        ] {
            let expected = format!(r##"{{"$ref":"#/components/schemas/{target}"}}"##);
            assert_eq!(references(ty), (expected, parses), "{ty}");
        }
    }

    fn memo_len() -> Option<usize> {
        ITEMS.with(|items| items.borrow().as_ref().map(HashMap::len))
    }

    /// A type's own definition is read off the memo and never put into it: the
    /// memo of a worker does not grow with the types the worker builds.
    #[test]
    fn an_own_definition_is_not_kept() {
        std::thread::spawn(|| {
            let parses = |own: &str| {
                let before = PARSES.get();
                assert!(parse_own_item(own).is_ok());
                PARSES.get() - before
            };
            assert_eq!(parses("struct A;"), 1);
            with_item_memo(|| {
                assert_eq!((parses("struct A;"), memo_len()), (1, Some(0)));
                parse_item("struct A;");
                assert_eq!((parses("struct A;"), memo_len()), (0, Some(1)));
                assert!(parse_own_item("not rust").is_err());
                parse_item("not rust");
                assert!(parse_own_item("not rust").is_err());
            });
        })
        .join()
        .unwrap();
    }

    /// Without a memo every call parses; inside one a definition is parsed
    /// once (an unparsable one too) and nested scopes share it. Off the
    /// compiler's thread the memo outlives the scope, and it starts over once
    /// full.
    #[test]
    fn parses_are_memoised_inside_a_scope() {
        std::thread::spawn(|| {
            assert!(parse_item("struct A;").is_some());
            assert_eq!(memo_len(), None);
            with_item_memo(|| {
                assert!(parse_item("struct A;").is_some());
                assert!(parse_item("not rust").is_none());
                with_item_memo(|| assert!(parse_item("struct A;").is_some()));
                assert!(parse_item("not rust").is_none());
                assert_eq!(memo_len(), Some(2));
            });
            assert_eq!(memo_len(), Some(2));
            with_item_memo(|| {
                // Two entries are kept from the scope above.
                for index in 2..MAX_ITEMS {
                    parse_item(&format!("struct S{index};"));
                }
                assert_eq!(memo_len(), Some(MAX_ITEMS));
                parse_item("struct Over;");
                assert_eq!(memo_len(), Some(1));
            });
        })
        .join()
        .unwrap();
    }

    /// On a thread that runs the macro the memo ends with its outermost scope.
    #[test]
    fn compiler_thread_memo_ends_with_its_scope() {
        std::thread::spawn(|| {
            COMPILER_THREAD.with(|flag| flag.set(true));
            with_item_memo(|| {
                parse_item("struct A;");
                with_item_memo(|| parse_item("struct B;"));
                assert_eq!(memo_len(), Some(2));
            });
            assert_eq!(memo_len(), None);
        })
        .join()
        .unwrap();
    }
}
