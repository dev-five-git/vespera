use super::*;
use quote::quote;
use syn::parse_quote;

fn parse_ty(src: &str) -> Type {
    syn::parse_str::<Type>(src).expect("valid type")
}

/// The site of an item about which its file says `facts`.
pub(super) fn site_with(facts: ScopeFacts) -> ItemSite {
    let mut site = ItemSite::default();
    site.facts = std::sync::Arc::new(facts);
    site
}

/// The leaves of the field type `ty` a derive asserts in a file that says nothing about it.
fn leaves_of_type(ty: &Type) -> Vec<String> {
    let (generics, site) = (HashSet::new(), ItemSite::default());
    let mut leaves = Leaves::new(&generics, &site);
    leaves.document(ty, Span::call_site);
    assert!(leaves.refused.is_empty());
    leaves
        .asserted
        .iter()
        .flat_map(|(leaves, _)| leaves)
        .map(|ty| quote!(#ty).to_string().replace(' ', ""))
        .collect()
}

fn leaves_of(src: &str) -> Vec<String> {
    leaves_of_type(&parse_ty(src))
}

fn empty_path_type() -> Type {
    Type::Path(syn::TypePath {
        attrs: Vec::new(),
        qself: None,
        path: syn::Path {
            leading_colon: None,
            segments: syn::punctuated::Punctuated::new(),
        },
    })
}

/// What the derive of `input` reads off its attributes.
pub(super) fn checked(input: &syn::DeriveInput) -> Checked {
    Checked::read(input).expect("the attributes are well-formed")
}

/// The leaf assertions of `input` in a file that says nothing about its names.
pub(super) fn assertions(input: &syn::DeriveInput) -> String {
    emit_field_assertions(input, &checked(input), &ItemSite::default()).to_string()
}

/// Both supplements of `input` in such a file.
fn supplements(input: &syn::DeriveInput) -> String {
    emit_schema_supplements(input, &checked(input), &ItemSite::default()).to_string()
}

// ── Leaves::walk ───────────────────────────────────────────────

#[test]
fn leaf_of_plain_path_is_itself() {
    assert_eq!(leaves_of("MyType"), vec!["MyType"]);
}

#[test]
fn leaf_of_vec_unwraps_inner() {
    assert_eq!(leaves_of("Vec<MyType>"), vec!["MyType"]);
}

#[test]
fn leaf_of_option_unwraps_inner() {
    assert_eq!(leaves_of("Option<MyType>"), vec!["MyType"]);
}

#[test]
fn leaf_of_box_unwraps_inner() {
    assert_eq!(leaves_of("Box<MyType>"), vec!["MyType"]);
}

#[test]
fn leaf_of_hashset_unwraps_inner() {
    assert_eq!(leaves_of("HashSet<MyType>"), vec!["MyType"]);
}

#[test]
fn leaf_of_btreeset_unwraps_inner() {
    assert_eq!(leaves_of("BTreeSet<MyType>"), vec!["MyType"]);
}

/// Smart pointers / extra std collections are transparent like `Box`/`Vec`.
#[rstest::rstest]
#[case::arc("Arc<MyType>")]
#[case::rc("std::rc::Rc<MyType>")]
#[case::cow("Cow<'static, MyType>")]
#[case::vec_deque("VecDeque<MyType>")]
#[case::linked_list("LinkedList<MyType>")]
#[case::nested("Arc<Vec<Cow<'a, MyType>>>")]
fn leaf_of_smart_pointers_and_collections_unwraps_inner(#[case] src: &str) {
    assert_eq!(leaves_of(src), vec!["MyType"]);
}

#[rstest::rstest]
#[case::non_zero_u32("NonZeroU32")]
#[case::non_zero_generic("NonZero<u64>")]
#[case::cow_str("Cow<'a, str>")]
#[case::arc_string("Arc<String>")]
#[case::ip_addr("std::net::IpAddr")]
#[case::ipv4("Ipv4Addr")]
#[case::ipv6("Option<Ipv6Addr>")]
#[case::socket_addr("Vec<SocketAddr>")]
#[case::socket_addr_v4("SocketAddrV4")]
#[case::socket_addr_v6("SocketAddrV6")]
#[case::path_buf("std::path::PathBuf")]
#[case::duration("std::time::Duration")]
fn builtin_wrapped_leaves_need_no_assertion(#[case] src: &str) {
    assert_eq!(leaves_of(src), Vec::<String>::new());
}

/// The `const _` assertion of a field of type `src` (`import` says whether the file
/// imports a bare `Map` / `JsonValue` from serde_json).
fn pushed_assertions(src: &str, import: bool) -> String {
    pushed_with_aliases(src, import, &[])
}

/// [`pushed_assertions`] with the call-site file's crate aliases `aliases`
/// (`(alias, crate)` pairs, as `use vespera::serde_json as sj;` reads).
fn pushed_with_aliases(src: &str, import: bool, aliases: &[(&str, &str)]) -> String {
    let mut facts = ScopeFacts::default();
    facts.bare = BareNames {
        map: import,
        json_value: import,
    };
    facts.aliases = aliases
        .iter()
        .map(|(alias, name)| ((*alias).to_string(), (*name).to_string()))
        .collect();
    let (generics, site) = (HashSet::new(), site_with(facts));
    let mut leaves = Leaves::new(&generics, &site);
    leaves.document(&parse_ty(src), Span::call_site);
    leaves.assertion().unwrap_or_default().to_string()
}

/// MR4-M1: a leaf through a crate alias (`use vespera::serde_json as sj;`,
/// `use uuid as u;`) is classified as the crate it names, so serde_json's
/// `Value` / `Map` and a builtin like `Uuid` are exempt, and their value
/// types are still asserted. Without the alias the same spelling is a user path.
#[test]
fn crate_alias_leaves_are_classified_as_the_crate_they_name() {
    assert_eq!(
        pushed_with_aliases("sj::Value", false, &[("sj", "serde_json")]),
        ""
    );
    assert_eq!(
        pushed_with_aliases("sj::Map<String, u8>", false, &[("sj", "serde_json")]),
        ""
    );
    let wire = pushed_with_aliases("sj::Map<String, Wire>", false, &[("sj", "serde_json")]);
    assert!(wire.contains("< Wire >"), "{wire}");
    assert!(!wire.contains("sj"), "{wire}");
    let unaliased = pushed_with_aliases("sj::Map<String, u8>", false, &[]);
    assert!(unaliased.contains("sj :: Map"), "{unaliased}");
}

/// Round 45: a bare `Map` is the serde_json object only when the file imports
/// it from serde_json. A user `Map` keeps its `Schema` assertion, so a
/// forgotten derive is a build break (MR4-M1).
#[test]
fn bare_map_without_a_serde_json_import_is_asserted() {
    let pushed = pushed_assertions("Map", false);
    assert!(
        pushed.contains("__vespera_assert_schema :: < Map >"),
        "{pushed}"
    );
}

#[test]
fn bare_map_with_a_serde_json_import_is_exempt() {
    assert_eq!(pushed_assertions("Map", true), "");
    assert_eq!(pushed_assertions("Map<String, Value>", true), "");
}

/// A bare `JsonValue` is SeaORM's alias (exempt) only when the file imports it.
#[test]
fn bare_json_value_is_exempt_only_when_the_file_imports_it() {
    assert_eq!(pushed_assertions("JsonValue", true), "");
    let user = pushed_assertions("JsonValue", false);
    assert!(
        user.contains("__vespera_assert_schema :: < JsonValue >"),
        "{user}"
    );
}

/// MR4-M1 (R94): a bare `std` item alias is the item. `Map<String, Wire>` for
/// `use std::collections::HashMap as Map;` walks the value type like a
/// `HashMap`, and `D` for `use std::time::Duration as D;` is a builtin (no
/// `Schema` impl is asserted for std types).
#[test]
fn std_item_alias_leaves_are_the_std_item() {
    let aliases = [
        ("Map", "std::collections::HashMap"),
        ("D", "std::time::Duration"),
    ];
    assert_eq!(pushed_with_aliases("Map<String, u8>", false, &aliases), "");
    let wire = pushed_with_aliases("Map<String, Wire>", false, &aliases);
    assert!(wire.contains("< Wire >"), "{wire}");
    assert!(!wire.contains("Map"), "{wire}");
    assert_eq!(pushed_with_aliases("D", false, &aliases), "");
}

/// A serde_json `Map<String, V>` documents `V`, so `V` is asserted in its
/// place, through a bare (imported) or a qualified path.
#[test]
fn serde_json_map_asserts_its_value_type() {
    let imported = pushed_assertions("Map<String, Wire>", true);
    assert!(imported.contains("< Wire >"), "{imported}");
    assert!(!imported.contains("Map"), "{imported}");
    let qualified = pushed_assertions("serde_json::Map<String, Wire>", false);
    assert!(qualified.contains("< Wire >"), "{qualified}");
    assert!(!qualified.contains("Map"), "{qualified}");
}

#[test]
fn serde_json_map_of_a_user_module_value_asserts_the_user_type() {
    let pushed = pushed_assertions("serde_json::Map<String, crate::models::Job>", false);
    assert!(pushed.contains("crate :: models :: Job"), "{pushed}");
}

#[test]
fn qualified_map_without_a_value_type_asserts_nothing() {
    assert_eq!(pushed_assertions("serde_json::Map", false), "");
}

#[test]
fn leaf_of_hashmap_unwraps_value_not_key() {
    // Key is always String by JSON convention; only the value gets
    // an OpenAPI schema reference, so only the value gets asserted.
    assert_eq!(leaves_of("HashMap<String, MyType>"), vec!["MyType"]);
}

#[test]
fn leaf_of_btreemap_unwraps_value_not_key() {
    assert_eq!(leaves_of("BTreeMap<String, MyType>"), vec!["MyType"]);
}

#[test]
fn leaf_of_nested_wrappers() {
    assert_eq!(
        leaves_of("Vec<Option<Box<HashMap<String, MyType>>>>"),
        vec!["MyType"]
    );
}

/// References, slices, arrays, tuples, parentheses and `$t:ty` groups
/// are documented through their elements, so their custom leaves are
/// asserted too.
#[rstest::rstest]
#[case::tuple("(MyType, u32, Vec<Other>)", &["MyType", "Other"])]
#[case::reference("&'a MyType", &["MyType"])]
#[case::slice("&[MyType]", &["MyType"])]
#[case::array("[Vec<MyType>; 2]", &["MyType"])]
#[case::paren("(MyType)", &["MyType"])]
#[case::unit("()", &[])]
#[case::fn_pointer("fn(MyType)", &[])]
fn leaf_of_structural_types(#[case] src: &str, #[case] expected: &[&str]) {
    assert_eq!(leaves_of(src), expected);
}

#[test]
fn leaf_of_macro_type_group() {
    let group = Type::Group(syn::TypeGroup {
        attrs: Vec::new(),
        group_token: syn::token::Group::default(),
        elem: Box::new(parse_ty("Option<MyType>")),
    });
    assert_eq!(leaves_of_type(&group), ["MyType"]);
}

#[test]
fn leaf_of_empty_wrapper_is_empty() {
    // `Vec` with no type args (degenerate) has no leaf.
    assert_eq!(leaves_of("Vec"), Vec::<String>::new());
}

#[test]
fn leaf_of_empty_path_is_empty() {
    assert_eq!(leaves_of_type(&empty_path_type()), Vec::<String>::new());
}

/// Only the type arguments of a segment count, a missing one is none.
#[rstest::rstest]
#[case::lifetime_only("Vec<'a>", 0, None)]
#[case::after_a_lifetime("Cow<'a, str>", 0, Some("str"))]
#[case::no_arguments("HashMap", 1, None)]
#[case::lifetimes_only("HashMap<'a, 'b>", 1, None)]
#[case::the_second("HashMap<K, V, S>", 1, Some("V"))]
#[case::only_one("HashMap<K>", 1, None)]
fn type_argument_counts_types_only(
    #[case] src: &str,
    #[case] nth: usize,
    #[case] expected: Option<&str>,
) {
    let segment: syn::PathSegment = syn::parse_str(src).expect("valid segment");
    let argument = type_argument(&segment, nth).map(|ty| quote!(#ty).to_string());
    assert_eq!(argument.as_deref(), expected);
}

#[test]
fn a_leaf_is_asserted_under_the_path_it_is_written_with() {
    assert_eq!(
        leaves_of("Vec<Option<crate::models::User>>"),
        ["crate::models::User"]
    );
}

// A qualified projection is any value in the schema, so it has no leaf to
// assert (its last ident is the projected name, not the resolved type).
#[test]
fn qualified_projection_leaf_is_not_asserted() {
    assert_eq!(
        pushed_assertions("<Vec<u8> as IntoIterator>::Item", false),
        ""
    );
    assert_eq!(
        pushed_assertions("<IntoIter<Foo> as Iterator>::Item", false),
        ""
    );
}

#[test]
fn qualified_projection_inside_a_wrapper_is_not_asserted() {
    assert_eq!(
        pushed_assertions("Vec<<IntoIter<u8> as Iterator>::Item>", false),
        ""
    );
    assert_eq!(leaves_of("Option<<T as Base>::Out>"), Vec::<String>::new());
}

#[test]
fn unqualified_projection_path_is_still_asserted() {
    // `T::Item` is not qualified, so a user `Item` type keeps its assertion.
    assert_eq!(
        leaves_of("Vec<crate::Item>"),
        vec!["crate::Item".to_string()]
    );
}

// ── is_serde_json_value_leaf ────────────────────────────────────

#[test]
fn bare_value_is_allowlisted() {
    assert!(is_serde_json_value_leaf(&parse_ty("Value")));
}

#[test]
fn serde_json_value_is_allowlisted() {
    assert!(is_serde_json_value_leaf(&parse_ty("serde_json::Value")));
}

#[test]
fn leading_colon_serde_json_value_is_allowlisted() {
    assert!(is_serde_json_value_leaf(&parse_ty("::serde_json::Value")));
}

#[test]
fn vespera_reexport_serde_json_value_is_allowlisted() {
    assert!(is_serde_json_value_leaf(&parse_ty(
        "vespera::serde_json::Value"
    )));
}

#[test]
fn unrelated_value_segment_is_not_allowlisted() {
    // `foo::bar::Value` is some user enum named Value — not the
    // serde_json sentinel, so the strict-schema check still fires.
    assert!(!is_serde_json_value_leaf(&parse_ty("foo::bar::Value")));
}

#[test]
fn last_segment_not_value_is_not_allowlisted() {
    assert!(!is_serde_json_value_leaf(&parse_ty("serde_json::Map")));
}

/// R62-MR4-L1: a `serde_json` segment under `crate` / `self` / `super` is this
/// crate's own module, so its `Value` (and SeaORM-style `JsonValue`) keeps its
/// `Schema` assertion, while the external spellings stay allowlisted.
#[test]
fn crate_rooted_serde_json_value_is_not_allowlisted() {
    for src in [
        "crate::serde_json::Value",
        "self::serde_json::Value",
        "super::serde_json::Value",
        "crate::serde_json::JsonValue",
        // R95-MR5-L3: the same holds for a SeaORM `JsonValue` under those roots,
        // which is the user's own type, not serde_json's alias.
        "crate::sea_orm::JsonValue",
        "self::sea_orm::JsonValue",
        "super::sea_orm::JsonValue",
    ] {
        assert!(!is_serde_json_value_leaf(&parse_ty(src)), "{src}");
    }
    assert!(is_serde_json_value_leaf(&parse_ty(
        "vespera::serde_json::Value"
    )));
    assert!(is_serde_json_value_leaf(&parse_ty("sea_orm::JsonValue")));
    assert!(is_serde_json_value_leaf(&parse_ty("::sea_orm::JsonValue")));
}

#[test]
fn serde_json_allowlist_rejects_non_path_and_empty_path_types() {
    assert!(!is_serde_json_value_leaf(&parse_ty("&Value")));
    assert!(!is_serde_json_value_leaf(&empty_path_type()));
}

// ── type_contains_generic ───────────────────────────────────────

#[test]
fn generic_param_directly() {
    let mut generics = HashSet::new();
    generics.insert("T".to_string());
    assert!(type_contains_generic(&parse_ty("T"), &generics));
}

#[test]
fn generic_param_inside_vec() {
    let mut generics = HashSet::new();
    generics.insert("T".to_string());
    assert!(type_contains_generic(&parse_ty("Vec<T>"), &generics));
}

/// A generic named like a later segment of a qualified path does not
/// shadow the path (`models::User` under `struct Page<User>` is still
/// asserted), while a generic leading a path (`T::Item`) is skipped.
#[test]
fn qualified_path_is_not_shadowed_by_a_later_generic_segment() {
    let mut generics = HashSet::new();
    generics.insert("User".to_string());
    assert!(!type_contains_generic(&parse_ty("models::User"), &generics));
    assert!(!type_contains_generic(
        &parse_ty("::models::User"),
        &generics
    ));
    assert!(type_contains_generic(&parse_ty("Vec<User>"), &generics));
    assert!(type_contains_generic(&parse_ty("User::Item"), &generics));
    assert!(type_contains_generic(&parse_ty("Self"), &generics));
}

#[test]
fn generic_param_inside_box_inside_option() {
    let mut generics = HashSet::new();
    generics.insert("T".to_string());
    assert!(type_contains_generic(
        &parse_ty("Option<Box<HashMap<String, T>>>"),
        &generics
    ));
}

#[test]
fn no_generic_param_present() {
    let mut generics = HashSet::new();
    generics.insert("T".to_string());
    assert!(!type_contains_generic(&parse_ty("Vec<String>"), &generics));
    assert!(!type_contains_generic(
        &parse_ty("HashMap<String, MyType>"),
        &generics
    ));
}

#[test]
fn empty_generics_set_never_matches() {
    let generics = HashSet::new();
    assert!(!type_contains_generic(&parse_ty("T"), &generics));
}

#[test]
fn generic_detection_descends_through_references_and_rejects_other_types() {
    let generics = HashSet::from(["T".to_string()]);

    assert!(type_contains_generic(&parse_ty("&T"), &generics));
    assert!(type_contains_generic(&parse_ty("(T, String)"), &generics));
    assert!(!type_contains_generic(&parse_ty("&MyType"), &generics));
    assert!(!type_contains_generic(&parse_ty("(u8, String)"), &generics));
}

// ── emit_marker_impl preserves generics ─────────────────────────

#[test]
fn marker_impl_for_plain_struct() {
    let input: syn::DeriveInput = parse_quote! {
        pub struct Plain { x: i32 }
    };
    let out = emit_marker_impl(&input).to_string();
    assert!(out.contains("impl :: vespera :: Schema for Plain"));
}

#[test]
fn marker_impl_preserves_generics_and_bounds() {
    let input: syn::DeriveInput = parse_quote! {
        pub struct Container<T: Serialize> { value: T }
    };
    let out = emit_marker_impl(&input).to_string();
    assert!(out.contains("impl < T : Serialize > :: vespera :: Schema for Container < T >"));
}

#[test]
fn marker_impl_for_enum() {
    let input: syn::DeriveInput = parse_quote! {
        pub enum E { A, B(i32) }
    };
    let out = emit_marker_impl(&input).to_string();
    assert!(out.contains("impl :: vespera :: Schema for E"));
}

// ── emit_field_assertions exemption surface ─────────────────────

#[test]
fn no_assertion_for_builtin_only_struct() {
    let input: syn::DeriveInput = parse_quote! {
        pub struct Plain {
            id: i32,
            name: String,
            tags: Vec<String>,
            map: HashMap<String, bool>,
        }
    };
    let out = assertions(&input);
    assert!(
        out.is_empty(),
        "builtins-only struct must emit zero assertions, got: {out}"
    );
}

#[test]
fn assertion_for_unknown_custom_leaf() {
    let input: syn::DeriveInput = parse_quote! {
        pub struct Holder {
            inner: MyUnknown,
        }
    };
    let out = assertions(&input);
    assert!(
        out.contains("__vespera_assert_schema") && out.contains("MyUnknown"),
        "expected assertion on MyUnknown, got: {out}"
    );
}

#[test]
fn no_assertion_for_serde_json_value() {
    let input: syn::DeriveInput = parse_quote! {
        pub struct Holder {
            raw: serde_json::Value,
            bare: Value,
            via: Option<Vec<serde_json::Value>>,
        }
    };
    let out = assertions(&input);
    assert!(
        out.is_empty(),
        "Value fields must not emit assertions, got: {out}"
    );
}

#[test]
fn no_assertion_for_phantom_data_of_a_user_type() {
    // Non-generic struct: `PhantomData<User>` has no `Schema` impl, so an
    // assertion on it would fail to compile (round-27 macrorest-4 M1).
    let input: syn::DeriveInput = parse_quote! {
        pub struct UserId {
            pub raw: u64,
            pub _marker: PhantomData<User>,
            pub other: std::marker::PhantomData<Account>,
        }
    };
    let out = assertions(&input);
    assert!(
        out.is_empty(),
        "PhantomData fields must emit no assertions, got: {out}"
    );
}

#[test]
fn phantom_data_of_a_user_module_path_is_still_asserted() {
    // `api::PhantomData` is a user's own type, not `core::marker::PhantomData`.
    let input: syn::DeriveInput = parse_quote! {
        pub struct Holder {
            inner: api::PhantomData,
        }
    };
    let out = assertions(&input);
    assert!(
        out.contains("__vespera_assert_schema"),
        "expected assertion on api::PhantomData, got: {out}"
    );
}

#[test]
fn no_assertion_for_any_marked_field() {
    let input: syn::DeriveInput = parse_quote! {
        pub struct Holder {
            #[schema(any)]
            opaque: MyUnknown,
        }
    };
    let out = assertions(&input);
    assert!(
        out.is_empty(),
        "`#[schema(any)]` must skip the assertion, got: {out}"
    );
}

#[test]
fn no_assertion_for_generic_parameter_leaf() {
    let input: syn::DeriveInput = parse_quote! {
        pub struct Generic<T> {
            value: T,
            vec: Vec<T>,
            map: HashMap<String, T>,
            name: String,
        }
    };
    let out = assertions(&input);
    assert!(
        out.is_empty(),
        "fields whose leaf is the struct's generic param must not emit assertions, got: {out}"
    );
}

/// Leaves no module-level `const _` can name (a lifetime / const
/// parameter, `Self`) and fully skipped fields emit nothing.
#[rstest::rstest]
#[case::serde_skip(parse_quote!(struct S { #[serde(skip)] pool: PgPool }))]
#[case::skip_both_sides(parse_quote!(struct S {
    #[serde(skip_serializing)]
    #[serde(skip_deserializing)]
    pool: PgPool,
}))]
#[case::lifetime(parse_quote!(struct S<'a> { name: Name<'a> }))]
#[case::const_param(parse_quote!(struct S<const N: usize> { items: Items<N> }))]
#[case::self_type(parse_quote!(struct Node { children: Vec<Box<Self>> }))]
fn no_assertion_for_unnameable_or_skipped_leaf(#[case] input: syn::DeriveInput) {
    let out = assertions(&input);
    assert!(out.is_empty(), "expected no assertion, got: {out}");
}

#[test]
fn one_sided_skip_still_asserts() {
    let input: syn::DeriveInput = parse_quote! {
        struct S<'a> { #[serde(skip_serializing)] pool: PgPool, other: Name<'static> }
    };
    let out = assertions(&input);
    assert!(out.contains("PgPool") && out.contains("Name"), "{out}");
}

#[test]
fn assertion_per_unknown_field_individually() {
    let input: syn::DeriveInput = parse_quote! {
        pub struct Holder {
            a: AlphaType,
            b: Vec<BetaType>,
            c: HashMap<String, GammaType>,
            d: i32,
            #[schema(any)]
            e: WhateverType,
        }
    };
    // One bound (a, b, c) per non-exempt leaf.
    assert_eq!(
        asserted(assertions(&input)),
        ["AlphaType", "BetaType", "GammaType"]
    );
}

#[test]
fn no_assertion_for_non_struct_kinds() {
    // Enums get the marker impl (separately) but the per-variant
    // field walk is intentionally out of scope for v1; their
    // variant fields fall back to silent `Object` as before.
    let input: syn::DeriveInput = parse_quote! {
        pub enum E { A(MyUnknown) }
    };
    assert_eq!(assertions(&input), "");

    let input: syn::DeriveInput = parse_quote! {
        pub struct Tuple(MyUnknown);
    };
    assert_eq!(assertions(&input), "");

    let input: syn::DeriveInput = parse_quote! {
        pub struct Unit;
    };
    assert_eq!(assertions(&input), "");
}

/// The types the `const _` item of `emitted` asserts, in emission order: the generic
/// arguments each of its functions is named with, one per bound the function has. The first
/// function stands in the item's own block, each other one in a block inside it.
pub(super) fn asserted(emitted: impl AsRef<str>) -> Vec<String> {
    let file: syn::File = syn::parse_str(emitted.as_ref()).expect("the emission parses");
    let item = match file.items.as_slice() {
        [] => return Vec::new(),
        [syn::Item::Const(item)] => item,
        _ => panic!("one constant is emitted"),
    };
    let statements = |expr: &syn::Expr| match expr {
        syn::Expr::Block(block) => block.block.stmts.clone(),
        _ => panic!("a block"),
    };
    let mut own = statements(&item.expr);
    let blocks = own.split_off(2);
    let nested = blocks.iter().map(|block| match block {
        syn::Stmt::Expr(block, None) => statements(block),
        _ => panic!("a block per further function"),
    });
    let mut asserted = Vec::new();
    for check in std::iter::once(own).chain(nested) {
        let [
            syn::Stmt::Item(syn::Item::Fn(assert)),
            syn::Stmt::Local(call),
        ] = check.as_slice()
        else {
            panic!("a function and its use")
        };
        let bounds = &assert
            .sig
            .generics
            .where_clause
            .as_ref()
            .unwrap()
            .predicates;
        for (param, bound) in assert.sig.generics.type_params().zip(bounds) {
            let param = &param.ident;
            assert_eq!(
                quote!(#bound).to_string(),
                format!("{param} : :: vespera :: Schema")
            );
        }
        let syn::Expr::Path(named) = &*call.init.as_ref().unwrap().expr else {
            panic!("a path")
        };
        let segment = &named.path.segments[0];
        assert_eq!(segment.ident, assert.sig.ident);
        let leaves: Vec<String> = (0..)
            .map_while(|nth| type_argument(segment, nth))
            .map(|leaf| quote!(#leaf).to_string().replace(' ', ""))
            .collect();
        assert_eq!(leaves.len(), bounds.len());
        asserted.extend(leaves);
    }
    asserted
}

/// The leaf types asserted by `emit_field_assertions`, in emission order.
fn asserted_leaves(src: &str) -> Vec<String> {
    let input: syn::DeriveInput = syn::parse_str(src).unwrap();
    asserted(assertions(&input))
}

#[rstest::rstest]
#[case::json_value_aliases(
    "struct S { b: sea_orm::JsonValue, c: Option<Json>, d: sea_orm::prelude::Json }",
    &[]
)]
// A bare `JsonValue` is the alias only when the file imports it (the emission
// tests here read no file), so without one it keeps its assertion.
#[case::bare_json_value_without_import("struct S { a: JsonValue }", &["JsonValue"])]
#[case::field_value_type_replaces_field_type(
    "struct S { #[schema(value_type = Vec<Wire>)] a: Opaque, #[schema(value_type = i64)] b: Opaque }",
    &["Wire"]
)]
#[case::with_without_value_type_is_skipped(
    r#"struct S { #[serde(with = "m")] a: Opaque, #[serde(serialize_with = "f", deserialize_with = "g")] b: Opaque }"#,
    &[]
)]
#[case::one_sided_codec_keeps_the_field_type(
    r#"struct S { #[serde(serialize_with = "f")] a: Opaque }"#,
    &["Opaque"]
)]
#[case::container_into_keeps_fields(
    r#"#[serde(into = "Wire")] struct S { a: Opaque }"#,
    &["Wire", "Opaque"]
)]
#[case::container_both_sides_skip_fields(
    r#"#[serde(into = "Wire", try_from = "Raw")] struct S { a: Opaque }"#,
    &["Wire", "Raw"]
)]
#[case::container_value_type_skips_fields(
    "#[schema(value_type = Vec<Wire>)] struct S { a: Opaque }",
    &["Wire", "Wire"]
)]
#[case::enum_conversion(
    r#"#[serde(into = "String", from = "Raw")] enum E { A(Opaque) }"#,
    &["Raw"]
)]
#[case::generic_conversion_is_skipped(r#"#[serde(into = "Vec<T>")] struct S<T> { a: T }"#, &[])]
fn wire_override_assertions(#[case] src: &str, #[case] expected: &[&str]) {
    let _externs = with_externs(&LINKED_CRATES);
    assert_eq!(asserted_leaves(src), expected);
}

/// Registers `crates` as the `--extern` crates of the compilation under test.
/// A unit-test binary links none, so the compiler-args seam supplies them.
fn with_externs(crates: &[&str]) -> crate::env_access::test_env::EnvGuard {
    let args = std::iter::once("rustc".to_owned())
        .chain(crates.iter().flat_map(|name| {
            [
                "--extern".to_owned(),
                format!("{name}=/deps/lib{name}.rlib"),
            ]
        }))
        .collect::<Vec<_>>()
        .join("\n");
    crate::env_access::test_env::set_var(crate::env_access::COMPILER_ARGS_KEY, args)
}

/// The crates the builtin-named cases below are written against.
const LINKED_CRATES: [&str; 9] = [
    "chrono",
    "axum",
    "rust_decimal",
    "vespera",
    "sea_orm",
    "serde_json",
    "url",
    "http",
    "tempfile",
];

/// A builtin-named type under a user module is checked, so a forgotten
/// derive there cannot document as the builtin. Bare names and the paths
/// into a crate the compilation links (or into std) keep their builtin
/// exemption; a root that is neither is the user's.
#[rstest::rstest]
#[case::user_module_builtin_name("struct S { a: api::Header }", &["api::Header"])]
#[case::crate_path_builtin_name("struct S { a: crate::models::Date }", &["crate::models::Date"])]
#[case::unlinked_crate_builtin_name("struct S { a: unlinked::Url }", &["unlinked::Url"])]
#[case::dependency_builtin_names(
    "struct S { a: url::Url, b: http::StatusCode, c: tempfile::NamedTempFile }",
    &[]
)]
#[case::external_builtin_names(
    "struct S { a: chrono::DateTime<Utc>, b: axum::Json<u8>, c: rust_decimal::Decimal, d: vespera::Json<u8> }",
    &[]
)]
#[case::std_path_builtin_names("struct S { a: std::path::PathBuf, b: std::time::Duration }", &[])]
#[case::bare_builtin_names("struct S { a: Header, b: Decimal }", &[])]
#[case::user_json_value_alias("struct S { a: models::JsonValue }", &["models::JsonValue"])]
#[case::external_json_value_aliases("struct S { a: sea_orm::JsonValue, b: serde_json::Value }", &[])]
#[case::wrapped_linked_url("struct S { a: Option<url::Url> }", &[])]
#[case::chrono_durations(
    "struct S { a: chrono::TimeDelta, b: vespera::chrono::TimeDelta, c: TimeDelta }",
    &["TimeDelta"]
)]
fn builtin_named_leaves_follow_their_path(#[case] src: &str, #[case] expected: &[&str]) {
    let _externs = with_externs(&LINKED_CRATES);
    assert_eq!(asserted_leaves(src), expected);
}

/// The origin decision itself: `true` only for a user-module path.
#[rstest::rstest]
#[case::user_module("api::Header", true)]
#[case::crate_root("crate::models::Date", true)]
#[case::self_module("self::Date", true)]
#[case::super_module("super::Uuid", true)]
#[case::unlinked_root("unlinked::Url", true)]
#[case::linked_dependency("url::Url", false)]
#[case::linked_leading_colon("::http::StatusCode", false)]
#[case::std_root("std::path::PathBuf", false)]
#[case::core_root("core::time::Duration", false)]
#[case::alloc_root("alloc::string::String", false)]
#[case::bare_name("Header", false)]
#[case::array_is_not_a_path("[u8; 2]", false)]
fn user_module_path_is_decided_by_origin(#[case] src: &str, #[case] user: bool) {
    let _externs = with_externs(&LINKED_CRATES);
    assert_eq!(is_user_module_path(&parse_ty(src)), user, "{src}");
}

// An ambiguous projection of a generic parameter is refused by the derive as
// `schema!` refuses it, wherever it is written (fields of a struct or variants
// of an enum); an unambiguous one is not.
#[rstest::rstest]
#[case::struct_field("struct Wrap<T: Iterator + IntoIterator> { x: T::Item }")]
#[case::enum_variant("enum Wrap<T: Iterator + IntoIterator> { A(T::Item) }")]
fn ambiguous_projection_is_a_compile_error(#[case] src: &str) {
    let input: syn::DeriveInput = syn::parse_str(src).unwrap();
    let out = supplements(&input);
    assert!(
        out.contains("compile_error") && out.contains("`T::Item` is ambiguous"),
        "{out}"
    );
}

// An ambiguous projection named by an attribute (`value_type`, serde `into`)
// is refused too: the attribute is the type the schema documents.
#[rstest::rstest]
#[case::container_value_type(
    "#[schema(value_type = Vec<T::Item>)] struct Wrap<T: Iterator + IntoIterator> { x: u8 }"
)]
#[case::field_value_type(
    "struct Wrap<T: Iterator + IntoIterator> { #[schema(value_type = Vec<T::Item>)] x: u8 }"
)]
#[case::field_serde_into(
    r#"struct Wrap<T: Iterator + IntoIterator> { #[serde(into = "Vec<T::Item>")] x: u8 }"#
)]
#[case::variant_value_type(
    "enum Wrap<T: Iterator + IntoIterator> { #[schema(value_type = Vec<T::Item>)] A(u8) }"
)]
fn ambiguous_projection_in_an_attribute_is_a_compile_error(#[case] src: &str) {
    let input: syn::DeriveInput = syn::parse_str(src).unwrap();
    let out = supplements(&input);
    assert!(
        out.contains("compile_error") && out.contains("`T::Item` is ambiguous"),
        "{out}"
    );
}

#[test]
fn unambiguous_projection_in_an_attribute_is_no_compile_error() {
    let input: syn::DeriveInput = parse_quote! {
        #[schema(value_type = Vec<T::Item>)]
        struct Wrap<T: Iterator> { #[serde(into = "Vec<T::Item>")] x: u8 }
    };
    let out = supplements(&input);
    assert!(!out.contains("compile_error"), "{out}");
}

#[test]
fn unambiguous_projection_is_no_compile_error() {
    let input: syn::DeriveInput = parse_quote! { struct Wrap<T: Iterator> { x: T::Item } };
    let out = supplements(&input);
    assert!(!out.contains("compile_error"), "{out}");
}

#[test]
fn union_projection_is_not_checked_here() {
    let input: syn::DeriveInput =
        parse_quote! { union Wrap<T: Iterator + IntoIterator> { a: u32, b: T::Item } };
    let out = supplements(&input);
    assert!(!out.contains("compile_error"), "{out}");
}

#[test]
fn supertrait_bounds_are_not_an_ambiguous_projection() {
    let input: syn::DeriveInput =
        parse_quote! { struct Wrap<T: Fn() -> u8 + FnOnce() -> u8> { x: T::Output } };
    let out = supplements(&input);
    assert!(!out.contains("compile_error"), "{out}");
}

// rustc accepts each of these (the bounds elaborate to one associated type, or
// a user supertrait declares it), so the derive must not refuse them.
#[rstest::rstest]
#[case::shared_iterator_root(
    "struct Page<I: DoubleEndedIterator + ExactSizeIterator> { next: I::Item }"
)]
#[case::fused_and_exact_size("struct Page<I: FusedIterator + ExactSizeIterator> { next: I::Item }")]
#[case::two_user_traits_one_declares("struct W<T: Tr1 + Tr2> { x: T::Out }")]
#[case::enum_variant_shared_root("enum E<I: FusedIterator + ExactSizeIterator> { A(I::Item) }")]
fn accepted_projection_is_not_refused_by_the_derive(#[case] src: &str) {
    let input: syn::DeriveInput = syn::parse_str(src).unwrap();
    let out = supplements(&input);
    assert!(!out.contains("compile_error"), "{out}");
}
