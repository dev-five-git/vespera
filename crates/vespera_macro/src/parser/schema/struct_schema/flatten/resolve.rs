//! A stored definition built into its schema again, for the keys it has: a
//! flattened member, the payload of an internally tagged variant, a `$ref` a
//! merge looks into (a sidecar of `flatten`).
//!
//! What is built depends on the definition and the view, and on the generic
//! instances and definitions open around it. The schema of a struct with a
//! flattened member keeps that member's `$ref`, so whoever merges the struct
//! resolves the member again: without a memo each level resolves the one below
//! it twice (2^n for a chain of n structs), and an event enum flattened into
//! its envelope (`#[serde(flatten)] event: Event`) ran out of the budget of one
//! conversion at some 80 variants that share two flattened groups. So one
//! conversion builds a definition once per view and answers it from
//! [`Resolutions::built`] afterwards.
//!
//! Only a schema nothing around it shaped is kept: the cycle guard did not
//! answer while it was built (a definition that reaches itself always meets
//! the guard, so what is kept never leads back to a definition that is open
//! where it is used), no limit stopped it, and no generic instance was open.

use std::{
    borrow::Borrow,
    cell::RefCell,
    collections::{HashMap, HashSet},
    hash::Hash,
};

use vespera_core::schema::Schema;

use super::super::super::{
    enum_schema::parse_enum_to_schema,
    item_memo::{named_alone, parse_item},
    request_view,
    type_schema::{
        Bound, generic_instances, halfway_to_a_bound, limited_answers, note_limited_answer,
        resolve_definition, stopped_schema,
    },
};
use super::super::parse_struct_to_schema;

/// Answers one conversion may take from [`Resolutions::built`]. A flatten graph
/// has a path per combination of its members, and a merge walks them all, so
/// their number doubles with each level of a graph whose structs flatten two
/// others each; an enum of a thousand variants takes some ten thousand.
const MAX_RECALLS: usize = 1 << 16;

/// The resolutions of the conversion in progress on this thread.
#[derive(Default)]
struct Resolutions {
    /// The definitions being resolved, outermost first (cycle guard: a struct
    /// flattening itself through `Option<Box<Self>>`).
    open: Vec<String>,
    /// The schemas kept (see the module docs), of the response view and of the
    /// request view.
    built: [HashMap<String, Schema>; 2],
    /// Answers taken from `built`.
    recalls: usize,
}

thread_local! {
    static RESOLUTIONS: RefCell<Resolutions> = RefCell::default();
}

#[cfg(test)]
thread_local! {
    /// Test probe: definitions built on this thread.
    static BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Test switch: keep no schema, so every definition is built again.
    static KEEP_NOTHING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Forget the resolutions: the outermost conversion of this thread ended (the
/// next one may read other definitions under the same names).
pub(in crate::parser::schema) fn forget_resolutions() {
    RESOLUTIONS.with_borrow_mut(|resolutions| {
        if !resolutions.open.is_empty() || resolutions.recalls > 0 {
            *resolutions = Resolutions::default();
        }
        resolutions.built.iter_mut().for_each(HashMap::clear);
    });
}

/// Runs `convert`, the schema of a generic instance that is an object of its own
/// (the type of a field) inside the definitions being resolved. Their keys are
/// no part of that object, so one it flattens itself is resolved for it too:
/// the `Page<Post>` in `struct Links { related: Vec<Page<Post>> }` has the
/// `related` of the `Links` every page flattens. An instance inside itself is a
/// `$ref`, so this ends; in a conversion near one of its bounds nothing is
/// resolved twice (each instance nests the next one in it).
pub(in crate::parser::schema) fn resolved_apart<R>(convert: impl FnOnce() -> R) -> R {
    let around = if halfway_to_a_bound() {
        Vec::new()
    } else {
        RESOLUTIONS.with_borrow_mut(|resolutions| std::mem::take(&mut resolutions.open))
    };
    let built = convert();
    if !around.is_empty() {
        RESOLUTIONS.with_borrow_mut(|resolutions| resolutions.open = around);
    }
    built
}

/// The schema of the definition stored under `name` in the current view. A
/// definition already being resolved yields an empty object: its keys are
/// already part of the object being built.
pub(super) fn resolve_name(
    name: &str,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Option<Schema> {
    let definition = struct_definitions.get(name)?;
    let view = usize::from(request_view::in_request_view());
    let answer = RESOLUTIONS.with_borrow_mut(|resolutions| {
        if resolutions.open.iter().any(|open| open == name) {
            note_limited_answer();
            return Some(Schema::object_empty());
        }
        if !generic_instances::none_open() {
            return None;
        }
        let schema = resolutions.built[view].get(name)?;
        resolutions.recalls += 1;
        if resolutions.recalls > MAX_RECALLS {
            note_limited_answer();
            return Some(stopped_schema(name, Bound::Resolutions(MAX_RECALLS)));
        }
        Some(schema.clone())
    });
    if answer.is_some() {
        return answer;
    }
    let item = named_alone(parse_item(definition.as_ref())?);
    let limited = limited_answers();
    // Each definition resolved inside another one is a level of the recursion
    // (a chain of structs that each flatten the next), and the definitions one
    // conversion builds are budgeted.
    let schema = resolve_definition(
        || {
            #[cfg(test)]
            BUILDS.set(BUILDS.get() + 1);
            RESOLUTIONS.with_borrow_mut(|resolutions| resolutions.open.push(name.to_string()));
            let schema = match &*item {
                syn::Item::Struct(item) => Some(parse_struct_to_schema(
                    item,
                    known_schemas,
                    struct_definitions,
                )),
                syn::Item::Enum(item) => Some(parse_enum_to_schema(
                    item,
                    known_schemas,
                    struct_definitions,
                )),
                _ => None,
            };
            RESOLUTIONS.with_borrow_mut(|resolutions| resolutions.open.pop());
            schema
        },
        |bound| Some(stopped_schema(name, bound)),
    )?;
    #[cfg(test)]
    if KEEP_NOTHING.get() {
        return Some(schema);
    }
    // Inside another resolution only: that one's `$ref` to this definition is
    // looked into next, while a member of the converted struct itself is not
    // asked for again (so the usual flattened struct is not copied).
    RESOLUTIONS.with_borrow_mut(|resolutions| {
        if !resolutions.open.is_empty()
            && limited == limited_answers()
            && generic_instances::none_open()
        {
            resolutions.built[view].insert(name.to_string(), schema.clone());
        }
    });
    Some(schema)
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use quote::ToTokens;

    use super::*;
    use crate::parser::schema::{
        parse_type_to_schema_ref, request_view::with_request_view, take_stopped,
        type_schema::one_level_deeper,
    };

    type Definitions = HashMap<String, String>;

    /// The items of `source` by name.
    fn definitions(source: &str) -> Definitions {
        let file: syn::File = syn::parse_str(source).unwrap();
        let named = file.items.iter().map(|item| {
            let ident = match item {
                syn::Item::Struct(item) => &item.ident,
                syn::Item::Enum(item) => &item.ident,
                other => panic!("{}", other.to_token_stream()),
            };
            (ident.to_string(), item.to_token_stream().to_string())
        });
        named.collect()
    }

    /// The schema of `name` in the current view.
    fn convert(name: &str, definitions: &Definitions) -> String {
        let known: HashSet<&str> = definitions.keys().map(String::as_str).collect();
        let schema = match syn::parse_str(&definitions[name]).unwrap() {
            syn::Item::Struct(item) => parse_struct_to_schema(&item, &known, definitions),
            syn::Item::Enum(item) => parse_enum_to_schema(&item, &known, definitions),
            other => panic!("{}", other.to_token_stream()),
        };
        serde_json::to_string(&schema).unwrap()
    }

    /// The request schema of `name`, how many definitions it built, and whether
    /// a limit stopped it.
    fn request(name: &str, definitions: &Definitions) -> (String, usize, bool) {
        let _ = take_stopped();
        let before = BUILDS.get();
        let json = with_request_view(|| convert(name, definitions));
        (json, BUILDS.get() - before, !take_stopped().is_empty())
    }

    /// The events of an envelope share two flattened groups, which flatten a
    /// base each, and keep every other key as a string. The delivery's numbers
    /// are no strings, so every event must be reopened for them. Each event
    /// used to resolve the groups and their bases again, so the conversion was
    /// out of its 1024 resolutions after 146 events and the later ones stayed a
    /// `$ref` to a component that refuses the delivery.
    #[test]
    fn an_envelope_reopens_all_its_events() {
        let events = 200;
        let mut source = String::from(
            "struct Id { id: u64 }
            struct User { user: String }
            struct Meta { #[serde(flatten)] id: Id, at: String }
            struct Actor { #[serde(flatten)] user: User, ip: String }
            struct Envelope { seq: u64, #[serde(flatten)] event: Event }
            struct Delivery { attempt: u32, #[serde(flatten)] envelope: Envelope,
                #[serde(flatten)] rest: HashMap<String, serde_json::Value> }",
        );
        let mut variants = String::new();
        for index in 0..events {
            write!(
                source,
                "struct Event{index} {{ #[serde(flatten)] meta: Meta,
                    #[serde(flatten)] actor: Actor, detail{index}: String,
                    #[serde(flatten)] extra: HashMap<String, String> }}",
            )
            .unwrap();
            write!(variants, "Kind{index}(Event{index}),").unwrap();
        }
        write!(
            source,
            "#[serde(tag = \"type\")] enum Event {{ {variants} }}"
        )
        .unwrap();
        let (json, builds, stopped) = request("Delivery", &definitions(&source));
        assert!(!stopped);
        assert!(!json.contains("#/components/schemas/Event"));
        for index in 0..events {
            assert!(json.contains(&format!("\"detail{index}\":")), "{index}");
        }
        assert!(builds < events + 20, "{builds}");
    }

    /// A chain of structs that each flatten the next builds each of them once
    /// (it used to build link n twice for each time link n - 1 was built).
    #[test]
    fn a_flatten_chain_builds_each_link_once() {
        let chain = |links: usize| {
            let mut source = String::from("struct Link0 { own0: u8 }");
            for index in 1..=links {
                write!(
                    source,
                    "struct Link{index} {{ #[serde(flatten)] next: Link{}, own{index}: u8 }}",
                    index - 1,
                )
                .unwrap();
            }
            write!(
                source,
                "#[serde(deny_unknown_fields)]
                struct Top {{ #[serde(flatten)] first: Link{links}, own: u8 }}",
            )
            .unwrap();
            definitions(&source)
        };
        for links in [4, 8, 16, 24] {
            let (json, builds, stopped) = request("Top", &chain(links));
            assert!(!stopped, "{links}");
            assert!((0..=links).all(|link| json.contains(&format!("\"own{link}\":"))));
            assert!(builds <= links + 1, "{links}: {builds}");
        }
    }

    /// A graph has a path per combination of its flattened members and a merge
    /// walks them all, so the answers one conversion takes are bounded too.
    #[test]
    fn the_paths_of_a_dense_graph_are_bounded() {
        let mut source = String::from("struct A0 { a0: u8 } struct B0 { b0: u8 }");
        for level in 1..=24 {
            let below = level - 1;
            write!(
                source,
                "struct A{level} {{ #[serde(flatten)] a: A{below}, #[serde(flatten)] b: B{below} }}
                struct B{level} {{ #[serde(flatten)] a: A{below}, b{level}: u8 }}",
            )
            .unwrap();
        }
        source.push_str("#[serde(deny_unknown_fields)] struct Top { #[serde(flatten)] a: A24 }");
        let (_, builds, stopped) = request("Top", &definitions(&source));
        assert!(stopped);
        assert!(builds < 3_000, "{builds}");
    }

    /// A `$ref` two members bring is a member of the merged object once.
    #[test]
    fn a_member_two_types_flatten_is_listed_once() {
        let source = "#[serde(tag = \"type\")] enum Kind { A { a: u8 }, B { b: u8 } }
            struct Left { #[serde(flatten)] kind: Kind, left: u8 }
            struct Right { #[serde(flatten)] kind: Kind, right: u8 }
            struct Both { #[serde(flatten)] left: Left, #[serde(flatten)] right: Right,
                #[serde(flatten)] rest: HashMap<String, u8> }";
        let json = convert("Both", &definitions(source));
        assert!(
            json.contains("\"left\":") && json.contains("\"right\":"),
            "{json}"
        );
        assert_eq!(
            json.matches("#/components/schemas/Kind").count(),
            1,
            "{json}"
        );
    }

    /// A generic type that flattens itself twice, once with a longer argument (rustc
    /// refuses to drop it, after the macro ran): each level brought the `$ref`s of
    /// the one below twice, and whoever merged them looked into each. The macro was
    /// still at it after 90 GB.
    #[test]
    fn a_type_that_flattens_itself_twice_is_read_once_per_level() {
        let page = "#[schema(name = \"PageOf\")] struct Page<T> {
            #[serde(flatten)] meta: Meta, #[serde(flatten)] wider: Page<HashMap<String, T>>,
            #[serde(flatten)] own: Page, last: HashMap<String, Meta> }";
        let mut definitions = definitions("struct Meta { total: u8 }");
        for name in ["Page", "PageOf"] {
            definitions.insert(name.to_string(), page.to_string());
        }
        let known: HashSet<&str> = definitions.keys().map(String::as_str).collect();
        let before = BUILDS.get();
        let ty = syn::parse_str("Page<u8>").unwrap();
        let schema = parse_type_to_schema_ref(&ty, &known, &definitions);
        let json = serde_json::to_string(&schema).unwrap();
        assert!(json.contains("\"total\":"), "{json}");
        let builds = BUILDS.get() - before;
        assert!(builds < 1_000 && json.len() < 50_000, "{builds} {json}");
        assert!(!take_stopped().is_empty(), "said to be cut: {json}");
    }

    /// What a bound leaves out is documented with that bound, not with the
    /// recursion depth whichever it was.
    #[test]
    fn a_stop_names_its_bound() {
        let definitions = definitions("struct Low { low: u8 }");
        let resolved = || resolve_name("Low", &HashSet::from(["Low"]), &definitions).unwrap();
        let budget = one_level_deeper(
            || {
                for _ in 0..1_024 {
                    resolve_definition(|| (), |_| ());
                }
                resolved()
            },
            |_| Schema::default(),
        );
        RESOLUTIONS.with_borrow_mut(|resolutions| {
            resolutions.recalls = MAX_RECALLS;
            resolutions.built[0].insert("Low".to_string(), Schema::object_empty());
        });
        let recalls = resolved();
        forget_resolutions();
        let whole = resolved();
        assert_eq!(take_stopped().len(), 1);
        let descriptions = [budget, recalls, whole].map(|schema| schema.description);
        let limit = |limit: &str| {
            let reached = "Schema generation stopped after reaching flatten resolution limit";
            Some(format!("{reached} ({limit}) for `Low`"))
        };
        assert_eq!(descriptions, [limit("1024"), limit("65536"), None]);
    }

    /// What a conversion kept ends with it: the next one on the thread reads
    /// its own definitions, which may declare the same names otherwise.
    #[test]
    fn the_next_conversion_reads_its_own_definitions() {
        for ty in ["u8", "u16", "u8"] {
            let source = format!(
                "#[serde(deny_unknown_fields)] struct Top {{ #[serde(flatten)] mid: Mid }}
                struct Mid {{ #[serde(flatten)] low: Low }}
                struct Low {{ low: {ty} }}",
            );
            let json = convert("Top", &definitions(&source));
            let format = format!("\"format\":\"{}\"", ty.replace('u', "uint"));
            assert!(json.contains(&format), "{json}");
        }
    }

    /// A definition of a generated flatten graph: a struct or an enum over the
    /// definitions before it (over any of them in a `cyclic` graph).
    fn generated(
        index: usize,
        count: usize,
        cyclic: bool,
        next: &mut dyn FnMut(usize) -> usize,
    ) -> String {
        let reference = |next: &mut dyn FnMut(usize) -> usize| {
            if cyclic && next(4) == 0 {
                return format!("Option<Box<D{}>>", next(count));
            }
            let target = next(index.max(1));
            match next(8) {
                0 => format!("Option<D{target}>"),
                1 => format!("Box<D{target}>"),
                2 => format!("HashMap<String, D{target}>"),
                _ => format!("D{target}"),
            }
        };
        let deny = if next(6) == 0 {
            "#[serde(deny_unknown_fields)]"
        } else {
            ""
        };
        if index == 0 {
            return "struct D0 { d0: u8 }".to_string();
        }
        match next(10) {
            0 => format!("struct D{index}(D{});", next(index)),
            1..=3 => {
                let repr = [
                    "tag = \"t\"",
                    "untagged",
                    "tag = \"t\", content = \"c\"",
                    "rename_all = \"snake_case\"",
                ];
                let repr = repr[next(repr.len())];
                let flattened = reference(next);
                format!(
                    "#[serde({repr})] {deny} enum D{index} {{ V1(D{}), V2(D{}),
                    V3 {{ #[serde(flatten)] f: {flattened}, v{index}: u8 }}, V4 }}",
                    next(index),
                    next(index),
                )
            }
            _ => {
                let mut fields = format!("shared: u{}, d{index}: String,", 8 << next(2));
                for member in 0..next(4) {
                    let flattened = reference(next);
                    write!(fields, "#[serde(flatten)] f{member}: {flattened},").unwrap();
                }
                format!("{deny} struct D{index} {{ {fields} }}")
            }
        }
    }

    /// Keeping what was built changes no document: every definition of 60
    /// generated graphs, in both views, against the conversion that builds each
    /// one again. A graph that runs out of its budget there is left out.
    #[test]
    fn a_kept_schema_is_the_one_built_again() {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            usize::try_from((state >> 16) % below as u64).unwrap()
        };
        let (mut compared, mut left_out, mut saved) = (0, 0, 0);
        for graph in 0..60 {
            let count = 9;
            let source: String = (0..count)
                .map(|index| generated(index, count, graph % 3 == 0, &mut next))
                .collect();
            let definitions = definitions(&source);
            for name in definitions.keys() {
                KEEP_NOTHING.set(true);
                let (request_again, builds_again, stopped) = request(name, &definitions);
                let response_again = convert(name, &definitions);
                KEEP_NOTHING.set(false);
                if stopped || !take_stopped().is_empty() {
                    left_out += 1;
                    continue;
                }
                let (request, builds, _) = request(name, &definitions);
                assert_eq!(request, request_again, "{name} of {source}");
                assert_eq!(
                    convert(name, &definitions),
                    response_again,
                    "{name} of {source}"
                );
                compared += 1;
                saved += builds_again - builds;
            }
        }
        assert!(
            compared > 450 && saved > 500,
            "{compared} {left_out} {saved}"
        );
    }
}
