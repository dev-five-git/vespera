use std::collections::HashSet;
use std::fmt::Write as _;

use quote::ToTokens as _;
use rstest::rstest;
use syn::ext::IdentExt as _;

use super::super::build_filtered_schema;
use super::*;
use crate::parser::schema::{generic_instances::take_materialized, take_stopped};
use crate::schema_macro::instantiate::instantiate;

#[rstest]
#[case::printed(
    "Vec < b :: Foo > , crate :: a :: r#type",
    &[("", "Vec"), ("", "b"), ("b", "Foo"), ("", "crate"), ("crate", "a"), ("a", "type")]
)]
#[case::as_written("Page::<b::r#mod::Foo>", &[("", "Page"), ("", "b"), ("b", "mod"), ("mod", "Foo")])]
#[case::over_a_line("a ::\r\n    Foo : :: b :: r#\"r\"#", &[("", "a"), ("a", "Foo"), ("", "b"), ("b", "r"), ("", "r")])]
#[case::in_a_string(
    "# [serde (into = \"b::Foo\")]",
    &[("", "serde"), ("", "into"), ("", "b"), ("b", "Foo")]
)]
#[case::not_a_segment("<Foo<T>>::Bar", &[("", "Foo"), ("", "T"), ("", "Bar")])]
#[case::non_ascii("m::사용자 (é_1)", &[("", "m"), ("m", "사용자"), ("", "é_1")])]
#[case::empty(" :: ", &[])]
fn words_with_their_segment(#[case] text: &str, #[case] expected: &[(&str, &str)]) {
    assert_eq!(words(text, &[true; 256]).collect::<Vec<_>>(), expected);

    // Fewer initials leave words out, never a segment.
    let mut initials = [false; 256];
    initials[usize::from(b'F')] = true;
    let of_f = expected.iter().filter(|(_, word)| word.starts_with('F'));
    let of_f: Vec<_> = of_f.copied().collect();
    assert_eq!(words(text, &initials).collect::<Vec<_>>(), of_f);
}

/// The types of `files` as `#[derive(Schema)]` stores them, in a crate on
/// disk (its `lib.rs` is empty unless given).
fn stored(files: &[(String, String)]) -> (tempfile::TempDir, HashMap<String, StructMetadata>) {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    let mut storage = HashMap::new();
    for (name, source) in [(String::from("lib.rs"), String::new())]
        .iter()
        .chain(files)
    {
        let file = src.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, source).unwrap();
        let parsed = syn::parse_file(source).unwrap_or_else(|error| panic!("{error}: {source}"));
        store(&parsed.items, &file, &mut storage);
    }
    (dir, storage)
}

fn store(items: &[syn::Item], file: &Path, storage: &mut HashMap<String, StructMetadata>) {
    for item in items {
        let (ident, attrs) = match item {
            syn::Item::Struct(item) => (&item.ident, &item.attrs),
            syn::Item::Enum(item) => (&item.ident, &item.attrs),
            syn::Item::Mod(module) => {
                store(&module.content.as_ref().unwrap().1, file, storage);
                continue;
            }
            _ => unreachable!("a type or a module"),
        };
        let rust = ident.unraw().to_string();
        let mut name = rust.clone();
        for attr in attrs.iter().filter(|attr| attr.path().is_ident("schema")) {
            // The walk stops at a key it does not read (a `value_type`).
            let _ = attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("name") {
                    name = meta.value()?.parse::<syn::LitStr>()?.value();
                }
                Ok(())
            });
        }
        let line = ident.span().start().line;
        let entry = StructMetadata {
            rust_ident: (name != rust).then_some(rust),
            source_identity: Some(format!("{}::{ident}@{line}:0", file.display())),
            ..StructMetadata::new(name.clone(), item.to_token_stream().to_string())
        };
        assert!(storage.insert(name, entry).is_none(), "one type per name");
    }
}

/// The schema of `asked` as `ty`, resolved among `types`, with what its
/// conversion leaves behind: materialised instances and the types it gave up on.
fn schema_of(asked: &StructMetadata, ty: &syn::Type, types: &CollectedMetadata) -> String {
    let item = syn::parse_str(&asked.definition).unwrap();
    let item = instantiate(item, ty, "schema!").unwrap();
    let every_field = HashSet::new();
    let schema = build_filtered_schema(&item, &every_field, &every_field, types);
    format!(
        "{}\n{:?}\n{:?}",
        serde_json::to_string_pretty(&schema).unwrap(),
        take_materialized(),
        take_stopped()
    )
}

/// Every type of `storage`, sorted: what a call used to be given.
fn whole(storage: &HashMap<String, StructMetadata>) -> CollectedMetadata {
    let mut types = CollectedMetadata::new();
    types.structs = storage.values().cloned().collect();
    types.structs.sort_by(|a, b| a.name.cmp(&b.name));
    types
}

/// `types` without the one named `name`.
fn without(types: &CollectedMetadata, name: &str) -> CollectedMetadata {
    let mut fewer = types.clone();
    fewer.structs.retain(|entry| entry.name != name);
    fewer
}

/// Each rule: the types taken for `schema!(<ty>)` of the struct `Asked`, which
/// are enough for the schema all types give and, but for the ones marked `?`,
/// needed for it.
#[rstest]
#[case::a_reference_is_not_opened(
    "Asked",
    &[("lib.rs", "struct Asked { by: User } struct User { card: Card } struct Card { no: u8 }")],
    "Asked User"
)]
#[case::type_in_a_string(
    "Asked",
    &[("lib.rs", "#[serde(into = \"Wire\")] struct Asked { id: u8 } struct Wire { by: User } struct User { no: u8 }")],
    "Asked Wire"
)]
#[case::escaped_type_in_a_string(
    "Asked",
    &[("lib.rs", "#[serde(into = \"\\u{57}ire\")] struct Asked { id: u8 } struct Wire { by: User } struct User { no: u8 }")],
    "Asked User? Wire"
)]
#[case::value_type(
    "Asked",
    &[("lib.rs", "struct Asked { #[schema(value_type = Vec<Wire>)] at: u8 } struct Wire { by: User } struct User { no: u8 }")],
    "Asked Wire"
)]
#[case::flattened(
    "Asked",
    &[("lib.rs", "struct Asked { before: Base, #[serde(flatten)] base: Base } struct Base(Inner); \
       #[serde(deny_unknown_fields)] struct Inner { at: Stamp } struct Stamp { by: User } struct User { no: u8 } \
       struct Other { by: User }")],
    "Asked Base Inner Stamp User?"
)]
#[case::component_override(
    "Asked",
    &[("lib.rs", "struct Asked { #[serde(flatten)] tree: Tree } #[schema(ref = \"Tree.Dto\")] struct Tree { no: u8 } \
       #[schema(name = \"Tree.Dto\")] #[serde(deny_unknown_fields)] struct Other { leaf: u8 }")],
    "Asked Tree"
)]
#[case::generic(
    "Asked",
    &[("lib.rs", "struct Asked { page: Page<User> } struct Page<T> { items: Vec<T>, meta: Meta } \
       struct Meta { by: Other } struct User { by: Other } struct Other { no: u8 }")],
    "Asked Meta Page User"
)]
#[case::generic_itself(
    "Asked<User>",
    &[("lib.rs", "struct Asked<T> { item: T, meta: Meta } struct Meta { by: Other } struct User { by: Other } struct Other { no: u8 }")],
    "Asked Meta User"
)]
#[case::tagged_payload(
    "Asked",
    &[("lib.rs", "struct Asked { event: Event<Paid> } #[serde(tag = \"kind\")] enum Event<T> { Paid(T), Note(Note) } \
       struct Paid { by: User } struct Note(Text); #[serde(deny_unknown_fields)] struct Text { body: Body } \
       struct Body { no: u8 } struct User { no: u8 }")],
    "Asked Body Event Note Paid Text User?"
)]
#[case::renamed(
    "Asked",
    &[
        ("lib.rs", "struct Asked { by: User } #[schema(name = \"UserDto\")] struct User { no: u8 }"),
    ],
    "Asked UserDto"
)]
#[case::two_renamed_to_one_name(
    "Asked",
    &[
        ("lib.rs", "struct Asked { by: User } #[schema(name = \"UserDto\")] struct User { no: u8 }"),
        ("m.rs", "#[schema(name = \"UserRow\")] struct User { no: u8 }"),
    ],
    "Asked UserDto UserRow"
)]
#[case::of_the_crate_root(
    "Asked",
    &[
        ("lib.rs", "struct Asked { by: crate::User } #[schema(name = \"UserZ\")] struct User { no: u8 }"),
        ("a.rs", "#[schema(name = \"UserA\")] struct User { no: u8 }"),
        ("b.rs", "#[schema(name = \"UserB\")] struct User { no: u8 }"),
    ],
    "Asked UserA? UserB? UserZ"
)]
#[case::of_a_module(
    "Asked",
    &[
        ("lib.rs", "struct Asked { a: a::Foo, b: crate::b::Foo, c: super::c::Foo }"),
        ("a.rs", "#[schema(name = \"FooA\")] struct Foo { no: u8 }"),
        ("b/mod.rs", "#[schema(name = \"FooB\")] struct Foo { no: u8 }"),
        ("d.rs", "mod c { #[schema(name = \"FooC\")] struct Foo { no: u8 } }"),
        ("e.rs", "#[schema(name = \"Foo0\")] struct Foo { no: u8 }"),
        ("f.rs", "#[schema(name = \"FooF\")] struct Foo { no: u8 }"),
    ],
    "Asked Foo0? FooA FooB FooC"
)]
#[case::of_two_modules_of_one_name(
    "Asked",
    &[
        ("lib.rs", "struct Asked { foo: m::Foo }"),
        ("a.rs", "#[schema(name = \"FooA\")] struct Foo { no: u8 }"),
        ("x/m.rs", "#[schema(name = \"FooX\")] struct Foo { no: u8 }"),
        ("y/m.rs", "#[schema(name = \"FooY\")] struct Foo { no: u8 }"),
    ],
    "Asked FooA? FooX FooY"
)]
#[case::cfg_twins(
    "Asked",
    &[
        ("lib.rs", "struct Asked { foo: m::Foo }"),
        ("a.rs", "#[schema(name = \"FooA\")] struct Foo { no: u8 }"),
        ("m.rs", "#[cfg(x)] #[schema(name = \"FooM\")] struct Foo { no: u8 } \
                  #[cfg(not(x))] #[schema(name = \"FooN\")] struct Foo { no: u16 }"),
    ],
    "Asked FooA? FooM FooN?"
)]
#[case::relations(
    "Asked",
    &[
        ("lib.rs", "struct Asked { by: HasOne<super::user::Entity>, memos: HasMany<super::memo::Entity>, \
          card: BelongsTo<Option<super::user_card::Entity>>, tag: Box<super::tag::Schema> } \
          struct MemoSchema { no: u8 } struct UserCard { no: u8 } struct TagSchema { no: u8 }"),
        ("a.rs", "#[schema(name = \"A\")] struct Schema { no: u8 }"),
        ("user.rs", "#[schema(name = \"Owner\")] struct Schema { no: u8 }"),
    ],
    "A? Asked MemoSchema Owner TagSchema UserCard"
)]
#[case::written_by_a_codec(
    "Asked",
    &[("lib.rs", "struct Asked { #[serde(with = \"humantime_serde\")] at: u8 } struct String { no: u8 }")],
    "Asked String"
)]
fn takes_what_the_schema_depends_on(
    #[case] ty: &str,
    #[case] files: &[(&str, &str)],
    #[case] expected: &str,
) {
    let files: Vec<_> = files
        .iter()
        .map(|&(name, source)| (name.to_string(), source.to_string()))
        .collect();
    let (_dir, storage) = stored(&files);
    let asked = &storage["Asked"];
    let types = reachable_types(asked, ty, &storage);
    let taken: Vec<&str> = types.structs.iter().map(|ty| ty.name.as_str()).collect();
    let listed = expected.split(' ').map(|name| name.trim_end_matches('?'));
    assert_eq!(taken, listed.collect::<Vec<_>>());

    let ty: syn::Type = syn::parse_str(ty).unwrap();
    let schema = schema_of(asked, &ty, &whole(&storage));
    assert_eq!(schema_of(asked, &ty, &types), schema);
    for name in expected.split(' ').filter(|name| *name != "Asked") {
        let spare = name.trim_end_matches('?');
        let kept = schema_of(asked, &ty, &without(&types, spare)) == schema;
        assert_eq!(kept, name.ends_with('?'), "{name}\n{schema}");
    }
}

/// A walk that opens many of the types takes the others too, unread.
#[rstest]
#[case::short(60, false)]
#[case::long(80, true)]
fn a_long_walk_takes_every_type(#[case] opened: usize, #[case] takes_all: bool) {
    let types = 0..opened;
    let fields: Vec<_> = types.clone().map(|n| format!("f{n}: T{n}")).collect();
    let others: Vec<_> = types.map(|n| format!("struct T{n} {{ no: u8 }}")).collect();
    let source = format!(
        "struct Asked {{ #[serde(flatten)] {} }} struct Other {{ no: u8 }} {}",
        fields.join(", "),
        others.join(" ")
    );
    let (_dir, storage) = stored(&[("lib.rs".to_string(), source)]);
    let taken = reachable_types(&storage["Asked"], "Asked", &storage).structs;
    assert_eq!(taken.iter().any(|ty| ty.name == "Other"), takes_all);
    assert_eq!(taken.len(), opened + 1 + usize::from(takes_all));
}

/// A type stored without a source position, or by the hash of its tokens, is in
/// no module: only its names reach it.
#[rstest]
#[case::no_identity(None)]
#[case::by_tokens(Some("src/user.rs::User@tokens:1f"))]
#[case::unreadable_file(Some("no/such/user.rs::User@1:0"))]
fn an_unplaced_type_is_in_no_module(#[case] identity: Option<&str>) {
    let entry = StructMetadata {
        source_identity: identity.map(String::from),
        ..StructMetadata::new("UserDto".into(), "struct User ;".into())
    };
    assert_eq!(declaring_module(&entry), None);
}

/// Repeatable choices (a linear congruential sequence).
struct Choices(u64);

impl Choices {
    fn below(&mut self, bound: usize) -> usize {
        let next = self.0.wrapping_mul(6_364_136_223_846_793_005);
        self.0 = next.wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(self.0 >> 33).unwrap() % bound
    }

    fn one_in(&mut self, times: usize) -> bool {
        self.below(times) == 0
    }

    fn of<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.below(from.len())]
    }
}

/// The modules generated types live in: file, inline module, and path. Two are
/// named `c` and two `user`.
const MODULES: [(&str, &str, &str); 7] = [
    ("lib.rs", "", "crate"),
    ("a.rs", "", "crate::a"),
    ("a.rs", "c", "crate::a::c"),
    ("b/mod.rs", "", "crate::b"),
    ("c.rs", "", "crate::c"),
    ("user.rs", "", "crate::user"),
    ("b/user.rs", "", "crate::b::user"),
];

/// A type to generate: where it is, its Rust name, its schema name, and whether
/// it is generic.
struct Planned {
    module: usize,
    ident: String,
    name: String,
    generic: bool,
}

/// A type set: some types share a Rust name (each renamed), some are named by
/// the convention of a module's schema.
fn plan(choices: &mut Choices, count: usize) -> Vec<Planned> {
    let mut conventional = vec![
        "UserSchema",
        "userSchema",
        "User",
        "CSchema",
        "cSchema",
        "C",
        "ASchema",
        "B",
        "String",
    ];
    (0..count)
        .map(|index| {
            let shared = choices.one_in(2);
            let ident = if shared {
                choices
                    .of(&["Schema", "Item", "Page", "Entity"])
                    .to_string()
            } else {
                format!("T{index}")
            };
            let name = if choices.one_in(3) && !conventional.is_empty() {
                conventional
                    .remove(choices.below(conventional.len()))
                    .to_string()
            } else if shared {
                format!("{}{index}", choices.of(&["Y", "N.", "a-"]))
            } else {
                ident.clone()
            };
            Planned {
                module: choices.below(MODULES.len()),
                ident,
                name,
                generic: choices.one_in(4),
            }
        })
        .collect()
}

/// A type expression over `planned`; `parameter`: a `T` is in scope.
fn type_text(choices: &mut Choices, planned: &[Planned], parameter: bool, depth: usize) -> String {
    if depth > 2 || choices.one_in(6) {
        return choices
            .of(&["u8", "String", "bool", "chrono::NaiveDate"])
            .to_string();
    }
    let inner = |choices: &mut Choices| type_text(choices, planned, parameter, depth + 1);
    match choices.below(16) {
        0 => format!("Vec<{}>", inner(choices)),
        1 => format!("Option<Box<{}>>", inner(choices)),
        2 => format!("std::collections::HashMap<String, {}>", inner(choices)),
        3 => format!("({}, {})", inner(choices), inner(choices)),
        4 => format!("[{}; 2]", inner(choices)),
        5 => {
            let kind = choices.of(&["HasOne", "HasMany", "BelongsTo"]);
            format!(
                "{kind}<super::{}::Entity>",
                choices.of(&["user", "c", "a", "b", "memo"])
            )
        }
        6 => format!(
            "{}::Schema",
            choices.of(&["user", "crate::b::user", "self::c", "crate"])
        ),
        7 if parameter => "T".to_string(),
        _ => {
            let named = &planned[choices.below(planned.len())];
            let path = MODULES[named.module].2;
            let ident = &named.ident;
            let path = match choices.below(4) {
                0 => format!("{path}::{ident}"),
                1 => format!("super::{}::{ident}", path.rsplit("::").next().unwrap()),
                _ => ident.clone(),
            };
            if named.generic {
                format!("{path}<{}>", inner(choices))
            } else {
                path
            }
        }
    }
}

/// The definition of `planned[index]`, of a random shape.
fn definition(choices: &mut Choices, planned: &[Planned], index: usize) -> String {
    let own = &planned[index];
    let (ident, parameters) = (&own.ident, if own.generic { "<T>" } else { "" });
    let ty = |choices: &mut Choices| type_text(choices, planned, own.generic, 0);
    let mut attrs = String::new();
    if own.name != own.ident {
        write!(attrs, "#[schema(name = \"{}\")] ", own.name).unwrap();
    }
    attrs.push_str(choices.of(&[
        "",
        "",
        "",
        "#[serde(rename_all = \"camelCase\")] ",
        "#[serde(deny_unknown_fields)] ",
        "#[doc = \" it's a \\\"flat\\\" type\"] ",
    ]));
    if choices.one_in(12) {
        write!(attrs, "#[serde(into = \"{}\")] ", ty(choices)).unwrap();
    }
    if choices.one_in(16) {
        let other = &planned[choices.below(planned.len())].name;
        write!(attrs, "#[schema(ref = \"{other}\")] ").unwrap();
    }
    let mut fields = String::new();
    for field in 0..=choices.below(4) {
        match choices.below(14) {
            0..3 => fields.push_str("#[serde(flatten)] "),
            3 => write!(fields, "#[schema(value_type = {})] ", ty(choices)).unwrap(),
            4 => fields.push_str("#[serde(with = \"humantime_serde::option\")] "),
            5 => fields.push_str("#[serde(skip_serializing_if = \"skip\")] "),
            _ => {}
        }
        write!(fields, "f{field}: {}, ", ty(choices)).unwrap();
    }
    let single = ty(choices);
    match choices.below(8) {
        0 => format!("{attrs}struct {ident}{parameters}({single});"),
        1 => {
            let tagging = choices.of(&[
                "",
                "#[serde(tag = \"kind\")] ",
                "#[serde(tag = \"t\", content = \"c\")] ",
                "#[serde(untagged)] ",
            ]);
            format!(
                "{attrs}{tagging}enum {ident}{parameters} {{ Unit, Of({single}), With {{ {fields} }} }}"
            )
        }
        2 => format!("{attrs}#[serde(transparent)] struct {ident}{parameters} {{ f: {single} }}"),
        _ => format!("{attrs}struct {ident}{parameters} {{ {fields} }}"),
    }
}

/// Over generated type sets (shared Rust names, modules of one name, generics,
/// cycles, flattening, tagged enums, conversions, relations) every struct gets
/// the schema all types give it, and leaving out one of the taken types often
/// does not: the comparison sees a missing rule.
#[test]
fn reachable_types_answer_as_the_whole_storage() {
    let [schemas, in_storage, taken, needed] = compare_as_in_rustc(1..=24);
    assert!(
        schemas > 200 && taken * 3 < in_storage * 2 && needed * 5 > taken,
        "{schemas} schemas, {in_storage} types in storage, {taken} taken, {needed} needed"
    );
}

/// The same for a thousand sets from `FIRST_SEED` on.
#[test]
#[ignore = "about a minute"]
fn reachable_types_answer_as_the_whole_storage_for_many_sets() {
    let first = std::env::var("FIRST_SEED").map_or(1, |seed| seed.parse().unwrap());
    let compared = compare_as_in_rustc(first..=first + 999);
    println!("schemas, types in storage, taken, needed: {compared:?}");
}

/// [`compare`] with the stack rustc gives a macro (8 MB): the types nest deeper
/// than the 2 MB of a test thread hold in a build without optimisations.
fn compare_as_in_rustc(seeds: std::ops::RangeInclusive<u64>) -> [usize; 4] {
    let thread = std::thread::Builder::new().stack_size(8 << 20);
    thread.spawn(|| compare(seeds)).unwrap().join().unwrap()
}

/// Compares the schemas of every struct of the type sets `seeds` give; returns
/// how many there were and, summed over them, the types in storage, the types
/// taken, and the ones of these the schema changes without.
fn compare(seeds: std::ops::RangeInclusive<u64>) -> [usize; 4] {
    let (mut schemas, mut in_storage, mut taken, mut needed) = (0, 0, 0, 0);
    for seed in seeds {
        let mut choices = Choices(seed);
        let planned = plan(&mut choices, 14);
        let mut files: BTreeMap<&str, String> = BTreeMap::new();
        for (index, ty) in planned.iter().enumerate() {
            let (file, inline, _) = MODULES[ty.module];
            let source = definition(&mut choices, &planned, index);
            let file = files.entry(file).or_default();
            if inline.is_empty() {
                writeln!(file, "{source}").unwrap();
            } else {
                writeln!(file, "mod {inline} {{ {source} }}").unwrap();
            }
        }
        let files: Vec<_> = files
            .into_iter()
            .map(|(file, source)| (file.to_string(), source))
            .collect();
        let (_dir, storage) = stored(&files);
        let all = whole(&storage);
        for planned_type in &planned {
            let asked = &storage[&planned_type.name];
            let argument = type_text(&mut choices, &planned, false, 0);
            if asked.definition.contains("enum ") {
                continue;
            }
            let ty = if planned_type.generic {
                format!("{}<{argument}>", planned_type.ident)
            } else {
                planned_type.ident.clone()
            };
            let types = reachable_types(asked, &ty, &storage);
            let ty: syn::Type = syn::parse_str(&ty).unwrap();
            let schema = schema_of(asked, &ty, &all);
            assert_eq!(
                schema_of(asked, &ty, &types),
                schema,
                "seed {seed}, {}:\n{files:#?}",
                asked.definition
            );
            schemas += 1;
            in_storage += all.structs.len();
            taken += types.structs.len();
            needed += types
                .structs
                .iter()
                .filter(|entry| schema_of(asked, &ty, &without(&types, &entry.name)) != schema)
                .count();
        }
    }
    [schemas, in_storage, taken, needed]
}
