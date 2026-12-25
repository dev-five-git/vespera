//! Where an invocation stands that a `macro_rules!` of another file writes.

use rstest::rstest;
use tempfile::TempDir;

use super::*;
use crate::macro_storage::test_ide;
use crate::schema_macro::file_cache::bump_epoch;

const MACROS: &str = "\
macro_rules! crud {
    ($model:ident) => {
        #[derive(Schema)]
        pub struct Page { pub items: Vec<$model> }
        #[vespera::route(get)]
        pub async fn list() {}
    };
}
";
const CALL: &str = "use crate::models::Cat;\n\npub mod inner {\n    crud!(Cat);\n}\n";

/// The file of the macro and the one it is called in.
fn files() -> (TempDir, PathBuf, PathBuf) {
    let dir = TempDir::new().unwrap();
    let file = |name: &str, text: &str| {
        let file = dir.path().join(name);
        std::fs::write(&file, text).unwrap();
        file
    };
    let (macros, call) = (file("macros.rs", MACROS), file("cats.rs", CALL));
    (dir, macros, call)
}

fn name(text: &str) -> Span {
    syn::parse_str::<syn::Ident>(text).unwrap().span()
}

fn tokens(text: &str) -> TokenStream {
    text.parse().unwrap()
}

/// The call site, as a file with a line and a column.
fn place() -> (PathBuf, usize, usize) {
    let at = item_position(Span::call_site());
    (call_site_file().unwrap(), at.line, at.column)
}

/// A name that is given is where the item stands, whatever writes the rest of it, and
/// nothing else is asked.
#[test]
fn a_name_that_is_given_tells_the_place() {
    let (_dir, macros, call) = files();
    let _site = test_call_site::expand_at(macros, 4).with_token("Cat", &call, "crud!");
    bump_epoch();
    let told = place_at(name("Cat"), name("Cat"), || {
        unreachable!("the name is written at the call")
    });
    assert!(matches!(told, Told::Name));
    assert!(!told.is_a_call() && told.unplaced().is_none());
    assert_eq!(place(), (call, 4, 10));
    assert_eq!(name_in_macro(), None);
    assert!(written_elsewhere());
}

/// Where the macro writes the name, another token it is given tells the place, for the
/// other items of the same call too. A call that is given nothing stands where the
/// macro does.
#[test]
fn the_items_of_one_call_tell_each_other_where_it_is() {
    let (_dir, macros, call) = files();
    let site = |number: u32| {
        bump_epoch();
        test_call_site::expand_at(macros.clone(), 4)
            .with_token("Cat", &call, "crud!")
            .in_call(number)
    };
    let list = || {
        let list = name("list");
        place_at(list, list, || tokens("pub async fn list() {}"))
    };

    // The handler is expanded first here: nothing is known of its call yet.
    let first = site(7_100_001);
    let told = list();
    assert!(!told.is_a_call());
    assert_eq!(told.unplaced(), Some(7_100_001));
    assert_eq!(place(), (macros.clone(), 4, 0));
    assert_eq!(name_in_macro(), None);
    assert!(!written_elsewhere());
    assert_eq!(place_of_call(7_100_001), None);
    drop(first);

    let second = site(7_100_001);
    let told = place_at(name("Page"), name("struct_"), || {
        tokens("pub struct Page { pub items: Vec<Cat> }")
    });
    let Told::Token(token) = told else {
        panic!("{told:?}");
    };
    assert_eq!(token.source_text().as_deref(), Some("Cat"));
    assert!(told.is_a_call() && told.unplaced().is_none());
    assert_eq!(place(), (call.clone(), 4, 10));
    let in_macro = format!("{}@4:0", macros.display());
    assert_eq!(name_in_macro(), Some(in_macro.clone()));
    drop(second);

    let third = site(7_100_001);
    let told = list();
    assert!(matches!(told, Told::Sibling), "{told:?}");
    assert!(told.is_a_call());
    assert_eq!(place(), (call.clone(), 4, 10));
    assert_eq!(name_in_macro(), Some(in_macro));
    let (file, at) = place_of_call(7_100_001).unwrap();
    assert_eq!((file, at.line, at.column), (call.clone(), 4, 10));
    drop(third);

    let _other_call = site(7_100_002);
    assert_eq!(list().unplaced(), Some(7_100_002));
}

/// An item whose name the call gives tells the others where it is, when it says so; one
/// of no call, or placed by another token, says nothing.
#[test]
fn an_item_placed_by_its_name_can_tell_the_call() {
    let (_dir, macros, call) = files();
    let place_cat = |keyword: &str, number: u32| {
        bump_epoch();
        let _site = test_call_site::expand_at(macros.clone(), 4)
            .with_token("Cat", &call, "crud!")
            .in_call(number);
        assert!(matches!(
            place_at(name("Cat"), name(keyword), TokenStream::new),
            Told::Name
        ));
        assert_eq!(place_of_call(number), None);
        tell_the_call();
        place_of_call(number)
    };
    // `Cat` is a token the call gives: no number.
    assert_eq!(place_cat("Cat", 7_100_011), None);
    let (file, at) = place_cat("fn_", 7_100_012).unwrap();
    assert_eq!((file, at.line, at.column), (call.clone(), 4, 10));

    let _site = test_call_site::expand_at(macros, 4).in_call(7_100_013);
    bump_epoch();
    let told = place_at(name("list"), name("fn_"), TokenStream::new);
    assert_eq!(told.unplaced(), Some(7_100_013));
    tell_the_call();
    assert_eq!(place_of_call(7_100_013), None);
}

/// Two calls that write one item between them are at one place, whichever of them was
/// told first.
#[test]
fn calls_that_share_an_item_are_at_one_place() {
    let place = |line| (PathBuf::from("a.rs"), LineColumn { line, column: 0 });
    let mut calls = Calls {
        places: BTreeMap::new(),
        same: BTreeMap::new(),
    };
    assert_eq!(calls.of_item(None, None), None);
    assert_eq!(calls.of_item(Some(1), None), Some(1));
    assert_eq!(calls.of_item(None, Some(1)), Some(1));
    assert_eq!(calls.of_item(Some(1), Some(1)), Some(1));
    // Told before they are known to be together, and after.
    calls.tell(1, place(3));
    assert_eq!(calls.of_item(Some(1), Some(2)), Some(2));
    assert_eq!(calls.of_item(Some(4), Some(1)), Some(2));
    for call in [1, 2, 4] {
        assert_eq!(calls.places.get(&calls.for_all(call)), Some(&place(3)));
    }
    assert_eq!(calls.of_item(Some(5), Some(6)), Some(6));
    calls.tell(5, place(9));
    assert_eq!(calls.places.get(&calls.for_all(6)), Some(&place(9)));
    assert_eq!(calls.places.len(), 2);
}

/// Without a number the items of a call know nothing of each other.
#[test]
fn a_call_without_a_number_tells_its_own_items_only() {
    let (_dir, macros, call) = files();
    let _site = test_call_site::expand_at(macros.clone(), 4).with_token("Cat", &call, "crud!");
    bump_epoch();
    let page = name("Page");
    let told = place_at(page, page, || tokens("struct Page(Cat);"));
    assert!(matches!(told, Told::Token(_)));
    bump_epoch();
    let told = place_at(name("list"), name("list"), TokenStream::new);
    assert_eq!(told.unplaced(), Some(0));
    assert_eq!(place_of_call(0), None);
    assert_eq!(place(), (macros, 4, 0));
}

/// A compiler that tells no file: every token is asked, but in an editor's host.
#[rstest]
#[case::compiler(false, 4)]
#[case::editor(true, 1)]
fn a_name_in_no_file_leaves_the_call_site(#[case] editor: bool, #[case] asked: usize) {
    let _ide = editor.then(test_ide::force);
    bump_epoch();
    let before = local_file_calls();
    let told = place_at(name("list"), name("fn_"), || tokens("fn list"));
    assert!(matches!(told, Told::Nothing(None)));
    assert_eq!(local_file_calls() - before, asked);
    assert_eq!(call_site_file(), None);
    assert!(!written_elsewhere());
    let own = name("list");
    assert_eq!(item_position(own), own.start());
}

#[rstest]
#[case::a_call("#57 bytes(310..315)", Some(57))]
#[case::no_macro("#0 bytes(310..315)", None)]
#[case::outside_of_the_compiler("bytes(310..315)", None)]
#[case::an_editor("0:Root[a1b2, 0]@1..2#ROOT2024", None)]
#[case::another_text("#57 at 310", None)]
#[case::no_number("#x bytes(310..315)", None)]
#[case::a_number_alone("#57", None)]
fn the_number_of_a_call_is_read_off_the_debug_text(
    #[case] text: &str,
    #[case] expected: Option<u32>,
) {
    assert_eq!(call_in(text), expected);
}
