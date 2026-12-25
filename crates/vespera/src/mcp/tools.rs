//! The tools of an app: the tables `vespera!` and `export_app!` write
//! (`crates/vespera_macro/src/mcp/tools.rs`), read when the router is built.

use std::collections::HashMap;

use axum::http::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The tools of an app and of those merged into it.
pub struct Tools {
    pub server: Server,
    pub instructions: Option<String>,
    /// In the order of the tables.
    all: Vec<Tool>,
    by_name: HashMap<String, usize>,
}

/// What the endpoint calls itself: the title and version of the app.
#[derive(Deserialize, Serialize)]
pub struct Server {
    name: String,
    version: String,
}

/// A route, and how the arguments of a call make a request to it.
pub struct Tool {
    pub method: Method,
    pub path: Vec<Piece>,
    pub query: Vec<String>,
    /// The media type of the `body` argument.
    pub body: Option<String>,
    pub required: Vec<String>,
    /// What `tools/list` says of it.
    shown: Value,
}

/// A part of a path template.
#[derive(Debug, PartialEq, Eq)]
pub enum Piece {
    Literal(String),
    /// `{name}`: one segment, or the rest of one.
    Parameter(String),
    /// `{*name}`: all the segments that are left.
    Rest(String),
}

#[derive(Deserialize)]
struct Table {
    #[serde(flatten)]
    server: Server,
    instructions: Option<String>,
    tools: Vec<Row>,
}

#[derive(Deserialize)]
struct Row {
    method: String,
    path: String,
    query: Vec<String>,
    body: Option<String>,
    tool: Value,
}

impl Tools {
    /// The tools of `tables`: the app's own first, then one per merged app, each empty
    /// without tools. `None` when no app has one.
    ///
    /// # Panics
    ///
    /// If two apps have a tool of the same name: no client could call them both.
    pub fn read(tables: &[&str]) -> Option<Self> {
        let mut tables = tables
            .iter()
            .filter(|table| !table.is_empty())
            .map(|table| {
                serde_json::from_str::<Table>(table).expect("a table is what `vespera!` wrote")
            });
        let Table {
            server,
            instructions,
            tools: mut rows,
        } = tables.next()?;
        rows.extend(tables.flat_map(|table| table.tools));
        let mut by_name = HashMap::new();
        for (index, row) in rows.iter().enumerate() {
            let name = row.tool["name"].as_str().unwrap_or_default();
            if let Some(other) = by_name.insert(name.to_owned(), index) {
                let other: &Row = &rows[other];
                panic!(
                    "`{} {}` and `{} {}` are both the MCP tool `{name}`: name one of them with \
                     `#[vespera::route(.., mcp = \"...\")]`",
                    other.method, other.path, row.method, row.path
                );
            }
        }
        (!rows.is_empty()).then(|| Self {
            server,
            instructions,
            all: rows.into_iter().map(Tool::from).collect(),
            by_name,
        })
    }

    pub fn get(&self, name: &str) -> Option<&Tool> {
        self.by_name.get(name).map(|&index| &self.all[index])
    }

    /// What `tools/list` says.
    pub fn shown(&self) -> impl Iterator<Item = &Value> {
        self.all.iter().map(|tool| &tool.shown)
    }
}

impl From<Row> for Tool {
    fn from(row: Row) -> Self {
        let required = row.tool["inputSchema"]["required"].as_array();
        let required = required.into_iter().flatten().filter_map(Value::as_str);
        Self {
            method: Method::from_bytes(row.method.as_bytes()).unwrap_or_default(),
            path: pieces(&row.path),
            query: row.query,
            body: row.body,
            required: required.map(str::to_owned).collect(),
            shown: row.tool,
        }
    }
}

/// The parts of an axum path. `{{` and `}}` are the braces themselves.
fn pieces(path: &str) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut literal = String::new();
    let mut rest = path;
    while let Some(at) = rest.find(['{', '}']) {
        let (before, from) = rest.split_at(at);
        literal.push_str(before);
        let (brace, after) = from.split_at(1);
        if let Some(after) = after.strip_prefix(brace) {
            literal.push_str(brace);
            rest = after;
            continue;
        }
        let (name, after) = after.split_once('}').unwrap_or((after, ""));
        pieces.push(Piece::Literal(std::mem::take(&mut literal)));
        let one = || Piece::Parameter(name.to_owned());
        let all = |name: &str| Piece::Rest(name.to_owned());
        pieces.push(name.strip_prefix('*').map_or_else(one, all));
        rest = after;
    }
    literal.push_str(rest);
    pieces.push(Piece::Literal(literal));
    pieces
}

#[cfg(test)]
mod tests;
