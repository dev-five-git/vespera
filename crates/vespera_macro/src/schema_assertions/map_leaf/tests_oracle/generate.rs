//! The seeded case generator of the rustc oracle (test-only).
//!
//! A case is one derive-shaped struct with a `Map` / `JsonValue` field, placed in a
//! random module tree among `use` lines that bind or glob those names. Every case
//! renders twice: with `#[derive(Schema)]` for vespera, and without it for rustc.
//! Both renderings have the same lines, so one line map serves both.

/// The field type a case declares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Field {
    /// `Map<String, u8>`.
    Map,
    /// `M<String, u8>`, the spelling of a `Map` alias.
    Alias,
    /// `JsonValue`.
    Json,
    /// `V`, serde_json's `Value` under a rename (`use serde_json::Value as V;`).
    ValueAlias,
    /// `J`, SeaORM's `JsonValue` under a rename (`use sea_orm::JsonValue as J;`).
    JsonAlias,
}

impl Field {
    /// The field type as written.
    pub(super) fn ty(self) -> &'static str {
        match self {
            Self::Map => "Map<String, u8>",
            Self::Alias => "M<String, u8>",
            Self::Json => "JsonValue",
            Self::ValueAlias => "V",
            Self::JsonAlias => "J",
        }
    }

    /// Whether the field is a map (`Map` / alias) rather than a value.
    pub(super) fn is_map(self) -> bool {
        matches!(self, Self::Map | Self::Alias)
    }

    /// The type the probe requires: serde_json's map or value.
    fn probe_ty(self) -> &'static str {
        if self.is_map() {
            "::serde_json::Map<String, u8>"
        } else {
            "::serde_json::Value"
        }
    }
}

/// A small deterministic PRNG (xorshift64*): a seed names one case set.
pub(super) struct Rng(u64);

impl Rng {
    pub(super) fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// A value in `0..n` (`n > 0`).
    fn below(&mut self, n: usize) -> usize {
        let n = u64::try_from(n).unwrap_or(u64::MAX).max(1);
        usize::try_from(self.next_u64() % n).unwrap_or(0)
    }

    /// True `percent` times out of 100.
    fn percent(&mut self, percent: u64) -> bool {
        self.next_u64() % 100 < percent
    }
}

/// The `#[cfg]` gate of an item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Gate {
    Always,
    Test,
    NotTest,
}

impl Gate {
    fn random(rng: &mut Rng) -> Self {
        match rng.below(20) {
            0..=13 => Self::Always,
            14..=16 => Self::Test,
            _ => Self::NotTest,
        }
    }

    fn attr(self) -> Option<&'static str> {
        match self {
            Self::Always => None,
            Self::Test => Some("#[cfg(test)]"),
            Self::NotTest => Some("#[cfg(not(test))]"),
        }
    }

    /// Whether an item with this gate is compiled in a build (`test` set when `test_build`).
    pub(super) fn active(self, test_build: bool) -> bool {
        match self {
            Self::Always => true,
            Self::Test => test_build,
            Self::NotTest => !test_build,
        }
    }

    /// Whether two items with these gates are never compiled together.
    fn disjoint(self, other: Self) -> bool {
        matches!(
            (self, other),
            (Self::Test, Self::NotTest) | (Self::NotTest, Self::Test)
        )
    }
}

/// The `use` / item lines a scope draws from: the text, the names it binds (for the
/// clash check) and whether it is a glob.
const POOL: &[(&str, &[&str], bool)] = &[
    ("use serde_json::Map;", &["Map"], false),
    ("use serde_json::Map as M;", &["M"], false),
    ("use serde_json::{Map as M};", &["M"], false),
    ("use serde_json::map::Map as M;", &["M"], false),
    ("pub use serde_json::Map as M;", &["M"], false),
    ("pub use serde_json::Map;", &["Map"], false),
    ("use crate::models::Map;", &["Map"], false),
    ("use crate::models::Map as Map;", &["Map"], false),
    ("use crate::models::Map as M;", &["M"], false),
    ("pub use crate::models::Map as M;", &["M"], false),
    ("use std::collections::BTreeMap as Map;", &["Map"], false),
    ("use std::collections::BTreeMap as M;", &["M"], false),
    ("use serde_json::Value as JsonValue;", &["JsonValue"], false),
    ("use crate::models::JsonValue;", &["JsonValue"], false),
    ("use sea_orm::JsonValue;", &["JsonValue"], false),
    ("use serde_json::Value as V;", &["V"], false),
    ("use serde_json::{Value as V};", &["V"], false),
    ("use serde_json::Value as J;", &["J"], false),
    ("use sea_orm::JsonValue as J;", &["J"], false),
    ("pub use sea_orm::JsonValue as J;", &["J"], false),
    ("use serde_json::*;", &["Map"], true),
    ("use crate::models::*;", &["Map", "JsonValue"], true),
    ("use super::*;", &["Map", "M", "JsonValue"], true),
    ("use sea_orm::*;", &["JsonValue"], true),
    ("use sea_orm::prelude::*;", &["JsonValue"], true),
    (SELF_INNER_GLOB, &["Map", "M", "JsonValue"], true),
    ("pub struct Map<K, V>(pub K, pub V);", &["Map"], false),
    ("pub struct JsonValue;", &["JsonValue"], false),
];

/// The glob of the child module `inner` (only drawn where that module exists).
const SELF_INNER_GLOB: &str = "use self::inner::*;";

/// One item of a scope.
#[derive(Clone)]
pub(super) enum Node {
    /// One `use` / `pub struct` line.
    Line {
        gate: Gate,
        text: &'static str,
        binds: &'static [&'static str],
        glob: bool,
    },
    /// `mod inner { .. }`.
    Mod { gate: Gate, body: Vec<Self> },
    /// `fn block_N() { .. }`: a fn body, whose items are scoped to it.
    Block {
        gate: Gate,
        name: String,
        body: Vec<Self>,
    },
    /// The derive struct `Page_<id>` and its probe.
    Derive { gate: Gate },
}

/// One generated case: the field and the module tree of its crate-root module.
#[derive(Clone)]
pub(super) struct Case {
    pub(super) field: Field,
    pub(super) root: Vec<Node>,
}

impl Case {
    /// Whether the derive is compiled in a build (`test_build`): its own gate and the
    /// gates of every module and fn body around it.
    pub(super) fn derive_active(&self, test_build: bool) -> bool {
        find_derive(&self.root, test_build).unwrap_or(false)
    }
}

/// The 1-based lines of one rendered case in a batch: `first..=last`, and its probe.
#[derive(Clone, Copy, Debug)]
pub(super) struct CaseLines {
    pub(super) first: usize,
    pub(super) last: usize,
    pub(super) probe: usize,
}

/// The batch header: the `models` module the cases import from, and a sentinel
/// error that proves rustc type-checked the batch (see [`SENTINEL_LINE`]).
const HEADER: [&str; 6] = [
    "#![allow(dead_code, unused)]",
    "pub mod models {",
    "    pub struct Map<K, V>(pub K, pub V);",
    "    pub struct JsonValue;",
    "}",
    "fn __oracle_sentinel() -> u8 { \"sentinel\" }",
];

/// The 1-based line of the sentinel (a `u8` returning a string: E0308).
pub(super) const SENTINEL_LINE: usize = 6;

/// Generates one case from the generator's state.
pub(super) fn gen_case(rng: &mut Rng) -> Case {
    let field = match rng.below(12) {
        0..=3 => Field::Map,
        4..=6 => Field::Alias,
        7 => Field::ValueAlias,
        8 => Field::JsonAlias,
        _ => Field::Json,
    };
    let mut counter = 0;
    let mut root = gen_scope(rng, 1, 0, &mut counter);
    let mut target = rng.below(count_scopes(&root));
    let derive = Node::Derive {
        gate: Gate::random(rng),
    };
    let name = match field {
        Field::Map => "Map",
        Field::Alias => "M",
        Field::Json => "JsonValue",
        Field::ValueAlias => "V",
        Field::JsonAlias => "J",
    };
    let binder = rng.percent(85).then_some(name);
    let placed = insert_derive(&mut root, &mut target, &derive, binder, rng);
    debug_assert!(placed, "the derive is placed in one of the scopes");
    Case { field, root }
}

/// The items of one scope. `depth` counts the modules around it (the case module is
/// depth 1); `blocks` the fn bodies around it in the same module.
fn gen_scope(rng: &mut Rng, depth: usize, blocks: usize, counter: &mut usize) -> Vec<Node> {
    let mut nodes = Vec::new();
    if depth < 3 && rng.percent(45) {
        let body = gen_scope(rng, depth + 1, 0, counter);
        nodes.push(Node::Mod {
            gate: Gate::random(rng),
            body,
        });
    }
    if blocks < 2 && rng.percent(15) {
        *counter += 1;
        let name = format!("block_{}", *counter);
        let body = gen_scope(rng, depth, blocks + 1, counter);
        nodes.push(Node::Block {
            gate: Gate::random(rng),
            name,
            body,
        });
    }
    for _ in 0..rng.below(4) {
        if let Some(line) = pick_line(rng, &nodes, blocks == 0) {
            nodes.push(line);
        }
    }
    nodes
}

/// A random pool line for a scope, or `None` when it would clash with an ungated
/// line of the scope that binds one of its names (rustc rejects that in every build).
fn pick_line(rng: &mut Rng, nodes: &[Node], module: bool) -> Option<Node> {
    let (text, binds, glob) = POOL[rng.below(POOL.len())];
    let gate = Gate::random(rng);
    let has_inner = nodes.iter().any(|node| matches!(node, Node::Mod { .. }));
    if text == SELF_INNER_GLOB && (!has_inner || !module) {
        return None;
    }
    let clash = !glob
        && nodes.iter().any(|node| {
            matches!(
                node,
                Node::Line { gate: other, binds: taken, glob: false, .. }
                    if !other.disjoint(gate) && taken.iter().any(|name| binds.contains(name))
            )
        });
    if clash {
        return None;
    }
    Some(Node::Line {
        gate,
        text,
        binds,
        glob,
    })
}

/// The number of scopes (module and fn-body lists) in `nodes`, the list itself included.
fn count_scopes(nodes: &[Node]) -> usize {
    1 + nodes
        .iter()
        .map(|node| match node {
            Node::Mod { body, .. } | Node::Block { body, .. } => count_scopes(body),
            Node::Line { .. } | Node::Derive { .. } => 0,
        })
        .sum::<usize>()
}

/// Inserts `derive` at a random position of the scope `target` scopes deeper in
/// pre-order (`0` is `nodes` itself), with a line binding `binder` in the same scope
/// when one fits (so the field's name resolves there). `true` once placed.
fn insert_derive(
    nodes: &mut Vec<Node>,
    target: &mut usize,
    derive: &Node,
    binder: Option<&str>,
    rng: &mut Rng,
) -> bool {
    if *target == 0 {
        let at = rng.below(nodes.len() + 1);
        nodes.insert(at, derive.clone());
        if let Some(line) = binder.and_then(|name| bind_line(rng, nodes, name)) {
            let at = rng.below(nodes.len() + 1);
            nodes.insert(at, line);
        }
        return true;
    }
    *target -= 1;
    for node in nodes.iter_mut() {
        if let Node::Mod { body, .. } | Node::Block { body, .. } = node
            && insert_derive(body, target, derive, binder, rng)
        {
            return true;
        }
    }
    false
}

/// A non-glob pool line binding `name` that clashes with no ungated line of the scope.
fn bind_line(rng: &mut Rng, nodes: &[Node], name: &str) -> Option<Node> {
    let candidates: Vec<(&'static str, &'static [&'static str])> = POOL
        .iter()
        .filter(|(_, binds, glob)| !glob && binds.contains(&name))
        .map(|(text, binds, _)| (*text, *binds))
        .collect();
    if candidates.is_empty() {
        return None;
    }
    let (text, binds) = candidates[rng.below(candidates.len())];
    let gate = Gate::random(rng);
    let clash = nodes.iter().any(|node| {
        matches!(
            node,
            Node::Line { gate: other, binds: taken, glob: false, .. }
                if !other.disjoint(gate) && taken.iter().any(|n| binds.contains(n))
        )
    });
    (!clash).then_some(Node::Line {
        gate,
        text,
        binds,
        glob: false,
    })
}

/// Whether the derive below `nodes` is compiled in a build (`None`: there is none below).
fn find_derive(nodes: &[Node], test_build: bool) -> Option<bool> {
    nodes.iter().find_map(|node| match node {
        Node::Derive { gate } => Some(gate.active(test_build)),
        Node::Mod { gate, body } | Node::Block { gate, body, .. } => {
            find_derive(body, test_build).map(|active| active && gate.active(test_build))
        }
        Node::Line { .. } => None,
    })
}

fn holds_derive(node: &Node) -> bool {
    match node {
        Node::Derive { .. } => true,
        Node::Mod { body, .. } | Node::Block { body, .. } => body.iter().any(holds_derive),
        Node::Line { .. } => false,
    }
}

/// Every path (indices from the case root) of a node that can be deleted without
/// deleting the derive (the minimiser's candidates).
pub(super) fn removal_paths(nodes: &[Node], prefix: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
    for (index, node) in nodes.iter().enumerate() {
        prefix.push(index);
        if !holds_derive(node) {
            out.push(prefix.clone());
        }
        if let Node::Mod { body, .. } | Node::Block { body, .. } = node {
            removal_paths(body, prefix, out);
        }
        prefix.pop();
    }
}

/// Deletes the node at `path` (see [`removal_paths`]).
pub(super) fn remove_at(nodes: &mut Vec<Node>, path: &[usize]) {
    match path {
        [] => {}
        [index] => {
            if *index < nodes.len() {
                nodes.remove(*index);
            }
        }
        [index, rest @ ..] => {
            if let Some(Node::Mod { body, .. } | Node::Block { body, .. }) = nodes.get_mut(*index) {
                remove_at(body, rest);
            }
        }
    }
}

/// Renders a batch: the header, then every case as `mod case_<index>`. `schema` puts
/// the derive attribute in (vespera's view); without it the same line is empty.
pub(super) fn render_batch(cases: &[Case], schema: bool) -> (String, Vec<CaseLines>) {
    let mut lines: Vec<String> = HEADER.iter().map(|line| (*line).to_owned()).collect();
    debug_assert!(lines[SENTINEL_LINE - 1].contains("__oracle_sentinel"));
    let mut spans = Vec::with_capacity(cases.len());
    for (id, case) in cases.iter().enumerate() {
        let rendered = render_case(case, id, schema);
        let first = lines.len() + 1;
        let probe_head = format!("fn __probe_{id}(");
        let probe = rendered
            .iter()
            .position(|line| line.contains(&probe_head))
            .map_or(0, |at| lines.len() + at + 1);
        lines.extend(rendered);
        spans.push(CaseLines {
            first,
            last: lines.len(),
            probe,
        });
    }
    let mut text = lines.join("\n");
    text.push('\n');
    (text, spans)
}

/// One case as `mod case_<id> { .. }`, lines and all.
pub(super) fn render_case(case: &Case, id: usize, schema: bool) -> Vec<String> {
    let mut out = vec![format!("mod case_{id} {{")];
    let ctx = Ctx {
        id,
        field: case.field,
        schema,
    };
    render_nodes(&case.root, &ctx, 1, &mut out);
    out.push("}".to_owned());
    out
}

struct Ctx {
    id: usize,
    field: Field,
    schema: bool,
}

fn render_nodes(nodes: &[Node], ctx: &Ctx, depth: usize, out: &mut Vec<String>) {
    let pad = "    ".repeat(depth);
    for node in nodes {
        match node {
            Node::Line { gate, text, .. } => {
                push_gate(*gate, &pad, out);
                out.push(format!("{pad}{text}"));
            }
            Node::Mod { gate, body } => {
                push_gate(*gate, &pad, out);
                out.push(format!("{pad}mod inner {{"));
                render_nodes(body, ctx, depth + 1, out);
                out.push(format!("{pad}}}"));
            }
            Node::Block { gate, name, body } => {
                push_gate(*gate, &pad, out);
                out.push(format!("{pad}fn {name}() {{"));
                render_nodes(body, ctx, depth + 1, out);
                out.push(format!("{pad}}}"));
            }
            Node::Derive { gate } => {
                let ty = ctx.field.ty();
                let id = ctx.id;
                push_gate(*gate, &pad, out);
                out.push(if ctx.schema {
                    format!("{pad}#[derive(Schema)]")
                } else {
                    String::new()
                });
                out.push(format!("{pad}pub struct Page_{id} {{ pub m: {ty} }}"));
                push_gate(*gate, &pad, out);
                out.push(format!(
                    "{pad}fn __probe_{id}(m: {ty}) -> {} {{ m }}",
                    ctx.field.probe_ty()
                ));
            }
        }
    }
}

fn push_gate(gate: Gate, pad: &str, out: &mut Vec<String>) {
    if let Some(attr) = gate.attr() {
        out.push(format!("{pad}{attr}"));
    }
}
