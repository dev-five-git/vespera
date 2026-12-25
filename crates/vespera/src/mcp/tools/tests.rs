use rstest::rstest;

use super::*;

/// A table with one `GET` tool per `(name, path)`.
fn table(app: &str, tools: &[(&str, &str)]) -> String {
    let tools: Vec<Value> = tools
        .iter()
        .map(|(name, path)| {
            serde_json::json!({
                "method": "GET", "path": path, "query": [], "body": null,
                "tool": { "name": name, "inputSchema": { "type": "object" } },
            })
        })
        .collect();
    serde_json::json!({
        "name": app, "version": "1.0.0", "instructions": format!("About {app}"), "tools": tools,
    })
    .to_string()
}

/// The app's own table names the server; the tools are those of every table.
#[test]
fn the_tools_of_merged_apps_join_those_of_the_app() {
    let own = table("Own", &[("b", "/b"), ("a", "/a")]);
    let child = table("Child", &[("c", "/c/{id}")]);
    let tools = Tools::read(&[&own, "", &child]).unwrap();
    assert_eq!(
        (&*tools.server.name, &*tools.server.version),
        ("Own", "1.0.0")
    );
    assert_eq!(tools.instructions.as_deref(), Some("About Own"));
    let names: Vec<&str> = tools
        .shown()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["b", "a", "c"]);
    let parameter = Piece::Parameter("id".to_owned());
    assert_eq!(tools.get("c").unwrap().path[1], parameter);
    assert!(tools.get("d").is_none());
}

#[rstest]
#[case::no_table(&[])]
#[case::empty_tables(&["", ""])]
#[case::no_tool(&[r#"{"name":"A","version":"1","instructions":null,"tools":[]}"#])]
fn without_a_tool_there_is_nothing_to_hand_over(#[case] tables: &[&str]) {
    assert!(Tools::read(tables).is_none());
}

#[test]
#[should_panic(
    expected = "`GET /mine` and `GET /theirs` are both the MCP tool `list`: name one of them \
                with `#[vespera::route(.., mcp = \"...\")]`"
)]
fn two_apps_with_a_tool_of_one_name_are_refused() {
    let own = table("Own", &[("list", "/mine")]);
    let child = table("Child", &[("list", "/theirs")]);
    let _ = Tools::read(&[&own, &child]);
}

#[rstest]
#[case::literal("/users", "/users")]
#[case::parameter("/users/{id}/posts", "/users/|{id}|/posts")]
#[case::last("/users/{id}", "/users/|{id}|")]
#[case::prefix("/file-{name}", "/file-|{name}|")]
#[case::rest("/files/{*path}", "/files/|{*path}|")]
#[case::two("/{a}/{b}", "/|{a}|/|{b}|")]
#[case::braces("/{{x}}/{id}", "/{x}/|{id}|")]
#[case::unclosed("/{id", "/|{id}|")]
fn a_path_is_split_at_its_parameters(#[case] path: &str, #[case] expected: &str) {
    let parts = pieces(path).into_iter().map(|piece| match piece {
        Piece::Literal(text) => text,
        Piece::Parameter(name) => format!("{{{name}}}"),
        Piece::Rest(name) => format!("{{*{name}}}"),
    });
    assert_eq!(parts.collect::<Vec<_>>().join("|"), expected);
}
