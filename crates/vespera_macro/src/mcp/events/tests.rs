use insta::assert_snapshot;
use rstest::rstest;

use super::*;

/// The storage of a crate with these types, each under the name its definition has.
fn storage() -> HashMap<String, StructMetadata> {
    let types = [
        (
            "TaskAssigned",
            r#"#[doc = " A task was assigned to you."] #[serde(rename_all = "camelCase")]
            pub struct TaskAssigned {
                #[doc = " Such as LAN-1."] pub key: String,
                pub project_id: u32,
                pub due: Option<String>,
                pub state: State,
                pub parent: Option<Box<TaskAssigned>>,
            }"#,
        ),
        (
            "TaskFilter",
            r#"#[serde(rename_all = "camelCase")] pub struct TaskFilter {
                #[doc = " Only the tasks of this project."] pub project_id: Option<u32>,
                pub state: State,
            }"#,
        ),
        (
            "State",
            r#"#[serde(rename_all = "lowercase")] pub enum State { Open, Done }"#,
        ),
        ("Closed", "pub struct Closed { pub id: u32 }"),
    ];
    let types = types.into_iter().map(|(name, definition)| {
        let metadata = StructMetadata::new(name.to_owned(), definition.to_owned());
        (name.to_owned(), metadata)
    });
    types.collect()
}

fn expanded(input: TokenStream) -> syn::Result<String> {
    let events: EventList = syn::parse2(input)?;
    Ok(event_types(&events, &storage())?.to_string())
}

/// The table in `expanded`, the only text with a brace in it.
fn tables(events: TokenStream) -> Vec<Value> {
    let events: EventList = syn::parse2(events).unwrap();
    let doc = document(&events, &storage()).unwrap();
    let tables = events.0.iter().enumerate();
    tables
        .map(|(index, event)| event.table(&doc, index).unwrap())
        .collect()
}

/// What a client sends is the request view of the type, and what it gets the response view.
#[test]
fn an_event_has_the_schemas_of_the_document() {
    let tables = tables(quote!(TaskAssigned(TaskFilter), crate::events::Closed));
    assert_snapshot!("with_arguments", format!("{:#}", tables[0]));
    assert_snapshot!("without_arguments", format!("{:#}", tables[1]));
}

#[test]
fn the_list_names_the_types() {
    let expanded = expanded(quote!(events::Closed, TaskAssigned(filters::TaskFilter),)).unwrap();
    assert!(
        expanded.starts_with(
            ":: vespera :: mcp_events :: EventTypes :: new () . plain :: < events :: Closed > ("
        ),
        "{expanded}"
    );
    assert!(
        expanded.contains(". with :: < TaskAssigned , filters :: TaskFilter > ("),
        "{expanded}"
    );
    let none = super::event_types(&syn::parse2(quote!()).unwrap(), &storage()).unwrap();
    assert_eq!(
        none.to_string(),
        ":: vespera :: mcp_events :: EventTypes :: new ()"
    );
}

#[rstest]
#[case::unknown_event(quote!(Unknown))]
#[case::unknown_arguments(quote!(Closed(Unknown)))]
#[case::an_enum(quote!(State))]
#[case::a_scalar_for_arguments(quote!(Closed(u32)))]
#[case::two_arguments(quote!(Closed(TaskFilter, TaskFilter)))]
#[case::no_type(quote!("task.closed"))]
fn another_list_is_refused(#[case] events: TokenStream) {
    let name = std::thread::current().name().unwrap().to_owned();
    let (_, name) = name.rsplit_once("::case_").unwrap();
    let name = name.trim_start_matches(|letter: char| letter.is_ascii_digit() || letter == '_');
    assert_snapshot!(
        format!("refused_{name}"),
        expanded(events).unwrap_err().to_string()
    );
}
