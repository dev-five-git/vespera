//! Circular reference detection and handling
//!
//! Provides functions to detect and handle circular references between
//! `SeaORM` models when generating schema types.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use proc_macro2::TokenStream;
use quote::quote;

use super::{
    seaorm::{path_target_module, relation_target_module},
    type_utils::{
        SeaOrmRelationKind, capitalize_first, first_generic_type_arg, is_seaorm_relation_type,
        seaorm_relation_inner_type, seaorm_relation_kind,
    },
};
use crate::parser::extract_skip;

/// Combined result of circular reference analysis.
///
/// Produced by [`analyze_circular_refs()`] which parses a definition string once
/// and extracts both pieces of information in one field walk.
#[derive(Clone)]
pub struct CircularAnalysis {
    /// Field names that would create circular references.
    pub circular_fields: Vec<String>,
    /// Whether the model has any `BelongsTo` or `HasOne` relations (FK-based).
    pub has_fk_relations: bool,
}

/// Analyze the related model `definition` (defined in `related_module_path`)
/// of a relation of the model in `source_module_path`: which of its fields
/// lead back to the source, and whether it has FK relations at all.
///
/// A `HasOne` / `BelongsTo` field is circular when the entity it targets is
/// the source model, or reaches the source through further `HasOne` /
/// `BelongsTo` relations (`a -> b -> c -> a`): loading it through the
/// target's own `from_model` would recurse forever (and does not compile —
/// `E0733`). A self-referential relation of the source (`parent:
/// BelongsTo<Entity>`) is circular too. Without a related module the
/// historical name heuristics apply (`<source>::Schema` / `<Source>Schema`).
pub fn analyze_circular_refs(
    source_module_path: &[String],
    related_module_path: &[String],
    definition: &str,
) -> CircularAnalysis {
    let mut analysis = CircularAnalysis {
        circular_fields: Vec::new(),
        has_fk_relations: false,
    };
    let Ok(parsed) = super::file_cache::parse_struct_cached(definition) else {
        return analysis;
    };
    let syn::Fields::Named(fields_named) = &parsed.fields else {
        return analysis;
    };

    let source_module = source_module_path
        .last()
        .map_or("", std::string::String::as_str);
    let capitalized_pattern = format!("{}Schema", capitalize_first(source_module));
    let absolute = |path: &[String]| path.first().is_some_and(|first| first == "crate");
    let module_aware = absolute(source_module_path) && absolute(related_module_path);

    for field in &fields_named.named {
        // FieldsNamed guarantees all fields have identifiers
        let field_name = field
            .ident
            .as_ref()
            .expect("named field has ident")
            .to_string();
        let kind = seaorm_relation_kind(&field.ty);
        if let Some(kind) = kind {
            analysis.has_fk_relations |= kind.is_fk_backed();
        }

        let circular = match kind {
            // HasMany is excluded by default and is never loaded recursively.
            Some(SeaOrmRelationKind::HasMany) => false,
            Some(_) if module_aware => relation_target_module(&field.ty, related_module_path)
                .is_some_and(|target| {
                    target == source_module_path
                        || reaches_module(&target, source_module_path, &mut HashSet::new())
                }),
            Some(_) => seaorm_relation_inner_type(&field.ty).is_some_and(|inner| {
                type_targets_source_schema(inner, source_module, &capitalized_pattern)
            }),
            None if module_aware => plain_field_targets_source(
                &field.ty,
                source_module_path,
                related_module_path,
                &capitalized_pattern,
            ),
            None => type_targets_source_schema(&field.ty, source_module, &capitalized_pattern),
        };
        if circular {
            analysis.circular_fields.push(field_name);
        }
    }
    analysis
}

/// Whether the `Model` of `module` reaches `target` through `HasOne` /
/// `BelongsTo` relations (the ones `from_model` loads recursively).
fn reaches_module(
    module: &[String],
    target: &[String],
    visited: &mut HashSet<Vec<String>>,
) -> bool {
    if !visited.insert(module.to_vec()) {
        return false;
    }
    fk_targets(module)
        .iter()
        .any(|next| next == target || reaches_module(next, target, visited))
}

/// The modules the `HasOne` / `BelongsTo` relations of the `Model` of `module` target
/// (none without a model).
///
/// Memoized per crate layout and module while every file the lookup read is unchanged
/// (`file_cache::Tracked`): every analysis walks the relation chain, and each step
/// was a cross-invocation path lookup plus a parse of the model's definition.
fn fk_targets(module: &[String]) -> Rc<[Vec<String>]> {
    use super::file_cache::{Tracked, TrackedMemo};
    type Key = (Option<super::crate_layout::CrateLayout>, Vec<String>);
    thread_local! {
        // Swept like every path-keyed cache (`file_cache::sweep`): a
        // long-lived host keeps no module it stopped asking about.
        static TARGETS: RefCell<TrackedMemo<Key, Rc<[Vec<String>]>>> =
            RefCell::new(TrackedMemo::new());
    }
    let key: Key = (super::crate_layout::crate_layout(), module.to_vec());
    if let Some(targets) = TARGETS.with(|memo| memo.borrow_mut().get(&key)) {
        return targets;
    }
    let entry = Tracked::compute(|| fk_targets_uncached(module));
    let targets = Rc::clone(entry.peek());
    TARGETS.with(|memo| memo.borrow_mut().insert(key, entry));
    targets
}

/// [`fk_targets`] without the memo.
fn fk_targets_uncached(module: &[String]) -> Rc<[Vec<String>]> {
    // A stored definition always parses.
    let Some(parsed) =
        super::file_cache::get_struct_from_schema_path(&format!("{}::Model", module.join("::")))
            .and_then(|model| super::file_cache::parse_struct_cached(&model.definition).ok())
    else {
        return Rc::from([]);
    };
    parsed
        .fields
        .iter()
        .filter(|field| {
            seaorm_relation_kind(&field.ty).is_some_and(SeaOrmRelationKind::is_fk_backed)
        })
        .filter_map(|field| relation_target_module(&field.ty, module))
        .collect()
}

fn transparent_inner_type<'a>(ty: &'a syn::Type, wrapper: &str) -> Option<&'a syn::Type> {
    let syn::Type::Path(type_path) = ty else {
        return None;
    };
    let segment = type_path.path.segments.last()?;
    if segment.ident != wrapper {
        return None;
    }
    first_generic_type_arg(segment)
}

fn type_targets_source_schema(
    ty: &syn::Type,
    source_module: &str,
    capitalized_schema: &str,
) -> bool {
    if let Some(inner) =
        transparent_inner_type(ty, "Option").or_else(|| transparent_inner_type(ty, "Box"))
    {
        return type_targets_source_schema(inner, source_module, capitalized_schema);
    }
    let syn::Type::Path(type_path) = ty else {
        return false;
    };
    let segments: Vec<_> = type_path
        .path
        .segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect();
    match segments.as_slice() {
        [last] => last == capitalized_schema,
        [.., module, last] => {
            module == source_module && (last == "Schema" || last == "Entity")
                || last == capitalized_schema
        }
        [] => false,
    }
}

/// `ty` without its `Option<..>` / `Box<..>` wrappers.
fn unwrap_transparent(ty: &syn::Type) -> &syn::Type {
    transparent_inner_type(ty, "Option")
        .or_else(|| transparent_inner_type(ty, "Box"))
        .map_or(ty, unwrap_transparent)
}

/// Whether a plain (non-relation) field's type names the source model's
/// schema. The module-aware call judges a path by the module it resolves to
/// (R42-SMB1-L1): `other::dto::MemoSchema` is another module's DTO, not the
/// source's, and `memo::Thing` is no schema at all. A bare name names no
/// module, so the name heuristic still applies to it.
fn plain_field_targets_source(
    ty: &syn::Type,
    source_module_path: &[String],
    related_module_path: &[String],
    capitalized_schema: &str,
) -> bool {
    let syn::Type::Path(type_path) = unwrap_transparent(ty) else {
        return false;
    };
    let Some(target) = path_target_module(&type_path.path, related_module_path) else {
        let source_module = source_module_path
            .last()
            .map_or("", std::string::String::as_str);
        return type_targets_source_schema(ty, source_module, capitalized_schema);
    };
    let last = type_path
        .path
        .segments
        .last()
        .map(|segment| segment.ident.to_string())
        .unwrap_or_default();
    target == source_module_path
        && (matches!(last.as_str(), "Schema" | "Entity") || last == capitalized_schema)
}

/// Generate inline type construction for `from_model`.
///
/// When we have an inline type (e.g., `MemoResponseRel_User`), this function generates
/// the construction code that only includes the fields present in the inline type
/// (each assignment keeps the field's `#[cfg(..)]`, like the inline type).
///
/// ```ignore
/// MemoResponseRel_User {
///     id: r.id,
///     name: r.name,
///     email: r.email,
///     // memos field is NOT included - it was excluded from inline type
/// }
/// ```
pub fn generate_inline_type_construction(
    inline_type_name: &syn::Ident,
    included_fields: &[String],
    related_model_def: &str,
    var_name: &str,
) -> TokenStream {
    // Parse the related model definition
    let Ok(parsed) = super::file_cache::parse_struct_cached(related_model_def) else {
        // Fallback to Default if parsing fails
        return quote! { Default::default() };
    };

    let var_ident = syn::Ident::new(var_name, proc_macro2::Span::call_site());

    // Get the named fields
    let syn::Fields::Named(fields_named) = &parsed.fields else {
        return quote! { Default::default() };
    };

    let field_assignments: Vec<TokenStream> = fields_named
        .named
        .iter()
        .filter_map(|field| {
            let field_ident = field.ident.as_ref()?;
            let field_name = field_ident.to_string();

            // Skip fields marked with serde(skip)
            if extract_skip(&field.attrs) {
                return None;
            }

            // Skip relation fields (they are not in the inline type)
            if is_seaorm_relation_type(&field.ty) {
                return None;
            }

            // Only include fields that are in the inline type's field list
            // (the others were excluded: circular reference or otherwise).
            included_fields.contains(&field_name).then(|| {
                // The inline type hoists a `cfg_attr(p, cfg(q))` too.
                let cfgs = super::field_attrs::field_cfgs(&field.attrs);
                quote! { #(#cfgs)* #field_ident: #var_ident.#field_ident }
            })
        })
        .collect();

    quote! {
        #inline_type_name {
            #(#field_assignments),*
        }
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn ident(name: &str) -> syn::Ident {
        syn::Ident::new(name, proc_macro2::Span::call_site())
    }

    fn path(segments: &[&str]) -> Vec<String> {
        segments.iter().map(ToString::to_string).collect()
    }

    #[rstest]
    #[case(&["crate", "models", "memo"], r"pub struct UserSchema { pub id: i32, pub memos: HasMany<memo::Entity>, }", vec![])]
    #[case(&["crate", "models", "user"], r"pub struct MemoSchema { pub id: i32, pub user: BelongsTo<user::Entity>, }", vec!["user".to_string()])]
    #[case(&["crate", "models", "user"], r"pub struct MemoSchema { pub id: i32, pub user: HasOne<user::Entity>, }", vec!["user".to_string()])]
    #[case(&["crate", "models", "user"], r"pub struct MemoSchema { pub id: i32, pub user: Box<user::Schema>, }", vec!["user".to_string()])]
    #[case(&["crate", "models", "memo"], r"pub struct UserSchema { pub id: i32, pub name: String, }", vec![])]
    fn test_detect_circular_fields(
        #[case] source_module_path: &[&str],
        #[case] related_schema_def: &str,
        #[case] expected: Vec<String>,
    ) {
        assert_eq!(
            analyze_circular_refs(&path(source_module_path), &[], related_schema_def)
                .circular_fields,
            expected
        );
    }

    #[test]
    fn test_detect_circular_fields_invalid_struct() {
        assert_eq!(
            analyze_circular_refs(&["crate".to_string()], &[], "not valid rust").circular_fields,
            Vec::<String>::new()
        );
    }

    #[test]
    fn test_detect_circular_fields_unnamed_fields() {
        assert_eq!(
            analyze_circular_refs(
                &path(&["crate", "models", "test"]),
                &[],
                "pub struct TupleStruct(i32, String);"
            )
            .circular_fields,
            Vec::<String>::new()
        );
    }

    #[rstest]
    #[case(
        r"pub struct Model { pub id: i32, pub user: BelongsTo<user::Entity>, }",
        true
    )]
    #[case(
        r"pub struct Model { pub id: i32, pub user: HasOne<user::Entity>, }",
        true
    )]
    #[case(r"pub struct Model { pub id: i32, pub name: String, }", false)]
    #[case(
        r"pub struct Model { pub id: i32, pub items: HasMany<item::Entity>, }",
        false
    )]
    fn test_has_fk_relations(#[case] model_def: &str, #[case] expected: bool) {
        assert_eq!(
            analyze_circular_refs(&[], &[], model_def).has_fk_relations,
            expected
        );
    }

    #[test]
    fn test_has_fk_relations_invalid_struct() {
        assert!(!analyze_circular_refs(&[], &[], "not valid rust").has_fk_relations);
    }

    #[test]
    fn test_has_fk_relations_unnamed_fields() {
        assert!(
            !analyze_circular_refs(&[], &[], "pub struct TupleStruct(i32, String);")
                .has_fk_relations
        );
    }

    // Module-aware detection (the related model's module is known): a
    // self-referential relation of the source (`parent: BelongsTo<Entity>`)
    // and SeaORM 2.0's `BelongsTo<Option<..>>` back-reference are circular;
    // a relation to a third module is not (no model on disk to reach back).
    #[rstest]
    #[case::self_reference(
        &["crate", "models", "category"],
        &["crate", "models", "category"],
        r"pub struct Model { pub id: i32, pub parent: BelongsTo<Option<Entity>>, }",
        vec!["parent".to_string()]
    )]
    #[case::optional_back_reference(
        &["crate", "models", "cake"],
        &["crate", "models", "bakery"],
        r"pub struct Model { pub id: i32, pub cake: BelongsTo<Option<super::cake::Entity>>, }",
        vec!["cake".to_string()]
    )]
    #[case::self_reference_of_another_model(
        &["crate", "models", "cake"],
        &["crate", "models", "bakery"],
        r"pub struct Model { pub id: i32, pub parent: HasOne<self::Entity>, }",
        vec![]
    )]
    #[case::unrelated_module(
        &["crate", "models", "cake"],
        &["crate", "models", "bakery"],
        r"pub struct Model { pub id: i32, pub owner: BelongsTo<super::owner::Entity>, }",
        vec![]
    )]
    #[case::has_many_back_reference(
        &["crate", "models", "cake"],
        &["crate", "models", "bakery"],
        r"pub struct Model { pub id: i32, pub cakes: HasMany<super::cake::Entity>, }",
        vec![]
    )]
    // R42-SMB1-L1: a plain (non-relation) field is judged by the module its
    // path resolves to. Another module's `MemoSchema` DTO is not the source
    // `memo`'s schema; the source's own `Schema` (through `super`, or
    // `Option<Box<..>>`) still is; a non-schema item of the source module,
    // or a non-path type, is not.
    #[case::plain_dto_of_another_module(
        &["crate", "models", "memo"],
        &["crate", "models", "user"],
        r"pub struct Model { pub id: i32, pub memo: other::dto::MemoSchema, }",
        vec![]
    )]
    // R43-SM4-L1: a leading `::` names another crate's module, so its
    // `MemoSchema` is not the source's even though the name matches.
    #[case::plain_dto_of_another_crate(
        &["crate", "models", "memo"],
        &["crate", "models", "user"],
        r"pub struct Model { pub id: i32, pub memo: ::shared_api::MemoSchema, }",
        vec![]
    )]
    #[case::plain_source_schema_through_super(
        &["crate", "models", "memo"],
        &["crate", "models", "user"],
        r"pub struct Model { pub id: i32, pub memo: Option<Box<super::memo::Schema>>, }",
        vec!["memo".to_string()]
    )]
    #[case::plain_source_item_is_not_a_schema(
        &["crate", "models", "memo"],
        &["crate", "models", "user"],
        r"pub struct Model { pub id: i32, pub memo: super::memo::Thing, }",
        vec![]
    )]
    #[case::plain_array_type(
        &["crate", "models", "memo"],
        &["crate", "models", "user"],
        r"pub struct Model { pub id: i32, pub bytes: [u8; 4], }",
        vec![]
    )]
    fn module_aware_circular_fields(
        #[case] source: &[&str],
        #[case] related: &[&str],
        #[case] definition: &str,
        #[case] expected: Vec<String>,
    ) {
        assert_eq!(
            analyze_circular_refs(&path(source), &path(related), definition).circular_fields,
            expected
        );
    }

    /// A cycle that passes THROUGH the related model: `a.next` targets `c`,
    /// `c.next` targets `b` (the related model), `b.next` targets `a`. The
    /// walk must not stop at the related module (it used to seed its visited
    /// set with it, which missed this cycle).
    #[test]
    fn cycle_through_the_related_model_is_circular() {
        let temp = tempfile::TempDir::new().unwrap();
        let models = temp.path().join("src").join("models");
        std::fs::create_dir_all(&models).unwrap();
        std::fs::write(
            models.join("b.rs"),
            "pub struct Model { pub id: i32, pub next: BelongsTo<super::a::Entity> }",
        )
        .unwrap();
        std::fs::write(
            models.join("c.rs"),
            "pub struct Model { pub id: i32, pub next: BelongsTo<super::b::Entity> }",
        )
        .unwrap();
        let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
        crate::schema_macro::file_cache::bump_epoch();
        let found = analyze_circular_refs(
            &path(&["crate", "models", "a"]),
            &path(&["crate", "models", "b"]),
            "pub struct Model { pub id: i32, pub next: BelongsTo<super::c::Entity> }",
        )
        .circular_fields;
        assert_eq!(found, ["next"], "cycle a->c->b->a must be circular");
    }

    /// A direct mutual cycle `a <-> b`: the field targets the related model
    /// itself, and that model points back at the source.
    #[test]
    fn direct_mutual_cycle_is_circular() {
        let temp = tempfile::TempDir::new().unwrap();
        let models = temp.path().join("src").join("models");
        std::fs::create_dir_all(&models).unwrap();
        std::fs::write(
            models.join("b.rs"),
            "pub struct Model { pub id: i32, pub next: BelongsTo<super::a::Entity> }",
        )
        .unwrap();
        let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
        crate::schema_macro::file_cache::bump_epoch();
        let found = analyze_circular_refs(
            &path(&["crate", "models", "a"]),
            &path(&["crate", "models", "b"]),
            "pub struct Model { pub id: i32, pub next: BelongsTo<super::b::Entity> }",
        )
        .circular_fields;
        assert_eq!(found, ["next"], "a->b->a must be circular");
    }

    /// `a -> b -> c -> a`: from `a`, the related `b`'s `next` reaches `a`
    /// through `c` (read from disk), so it is circular; a chain that ends
    /// (`d -> e`) is not, and a cycle not through the source (`f <-> g`) ends.
    #[test]
    fn transitive_cycles_are_circular() {
        let temp = tempfile::TempDir::new().unwrap();
        let models = temp.path().join("src").join("models");
        std::fs::create_dir_all(&models).unwrap();
        for (module, next) in [("c", "a"), ("e", "missing"), ("f", "g"), ("g", "f")] {
            std::fs::write(
                models.join(format!("{module}.rs")),
                format!(
                    "pub struct Model {{ pub id: i32, pub next: BelongsTo<Option<super::{next}::Entity>>, pub rows: HasMany<super::a::Entity> }}"
                ),
            )
            .unwrap();
        }
        let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
        let analysis = |related: &str, definition: &str| {
            analyze_circular_refs(
                &path(&["crate", "models", "a"]),
                &path(&["crate", "models", related]),
                definition,
            )
            .circular_fields
        };
        assert_eq!(
            analysis(
                "b",
                "pub struct Model { pub id: i32, pub next: BelongsTo<super::c::Entity> }"
            ),
            ["next"]
        );
        assert_eq!(
            analysis(
                "d",
                "pub struct Model { pub id: i32, pub next: BelongsTo<super::e::Entity> }"
            )
            .len(),
            0
        );
        assert_eq!(
            analysis(
                "d",
                "pub struct Model { pub id: i32, pub next: BelongsTo<super::f::Entity> }"
            )
            .len(),
            0
        );
        // A model that does not parse ends the walk: no circular field, while
        // the same file made valid (`h -> a`, a real back-reference) is circular.
        std::fs::write(models.join("h.rs"), "pub struct Model { broken").unwrap();
        assert_eq!(
            analysis(
                "d",
                "pub struct Model { pub id: i32, pub next: BelongsTo<super::h::Entity> }"
            )
            .len(),
            0
        );
        std::fs::write(
            models.join("h.rs"),
            "pub struct Model { pub id: i32, pub next: BelongsTo<super::a::Entity> }",
        )
        .unwrap();
        // The file metadata is cached per epoch: the rewrite is seen only after a bump.
        crate::schema_macro::file_cache::bump_epoch();
        assert_eq!(
            analysis(
                "d",
                "pub struct Model { pub id: i32, pub next: BelongsTo<super::h::Entity> }"
            ),
            ["next"]
        );
        // Asked twice (the second in the same invocation), the chain (`c -> a`) is served from the
        // relation-target memo, with the same answer.
        assert_eq!(
            analysis(
                "b",
                "pub struct Model { pub id: i32, pub next: BelongsTo<super::c::Entity> }"
            ),
            ["next"]
        );
        assert_eq!(
            analysis(
                "b",
                "pub struct Model { pub id: i32, pub next: BelongsTo<super::c::Entity> }"
            ),
            ["next"]
        );
    }

    #[test]
    fn test_generate_inline_type_construction_invalid_struct() {
        assert!(
            generate_inline_type_construction(
                &ident("TestInline"),
                &["id".to_string()],
                "not valid rust",
                "model"
            )
            .to_string()
            .contains("Default :: default ()")
        );
    }

    #[test]
    fn test_generate_inline_type_construction_tuple_struct() {
        assert!(
            generate_inline_type_construction(
                &ident("TestInline"),
                &["id".to_string()],
                "pub struct TupleStruct(i32, String);",
                "model"
            )
            .to_string()
            .contains("Default :: default ()")
        );
    }

    // The exact construction is the contract: included fields only, in
    // declaration order, relation / `serde(skip)` fields never, and a field's
    // `#[cfg(..)]` kept on its assignment.
    #[rstest]
    #[case::with_fields(
        &["id", "name"],
        r"pub struct Model { pub id: i32, pub name: String, pub email: String, }",
        "UserInline { id : r . id , name : r . name }"
    )]
    #[case::skips_relations(
        &["id", "memos"],
        r"pub struct Model { pub id: i32, pub memos: HasMany<memo::Entity>, }",
        "UserInline { id : r . id }"
    )]
    #[case::skips_serde_skip(
        &["id", "internal"],
        r"pub struct Model { pub id: i32, #[serde(skip)] pub internal: String, }",
        "UserInline { id : r . id }"
    )]
    #[case::empty_included(
        &[],
        r"pub struct Model { pub id: i32, pub name: String, }",
        "UserInline { }"
    )]
    #[case::keeps_cfg(
        &["id", "extra"],
        r#"pub struct Model { pub id: i32, #[cfg(feature = "x")] #[doc = "d"] pub extra: i32, }"#,
        "UserInline { id : r . id , # [cfg (feature = \"x\")] extra : r . extra }"
    )]
    // M2 (round 16): the inline type hoists a `cfg_attr(p, cfg(q))`, so the
    // assignment is gated alike (it was emitted unconditionally: E0560).
    #[case::hoists_cfg_attr_cfg(
        &["id", "note"],
        r#"pub struct Model { pub id: i32, #[cfg_attr(feature = "a", cfg(feature = "b"), doc = "d")] pub note: String, }"#,
        "UserInline { id : r . id , # [cfg (any (not (feature = \"a\") , feature = \"b\"))] note : r . note }"
    )]
    fn inline_type_construction(
        #[case] included: &[&str],
        #[case] definition: &str,
        #[case] expected: &str,
    ) {
        let included: Vec<String> = included.iter().map(ToString::to_string).collect();
        assert_eq!(
            generate_inline_type_construction(&ident("UserInline"), &included, definition, "r")
                .to_string(),
            expected
        );
    }

    #[test]
    fn test_circular_fields_empty_module_path() {
        assert_eq!(
            analyze_circular_refs(&[], &[], "pub struct Schema { pub id: i32 }").circular_fields,
            Vec::<String>::new()
        );
    }

    #[rstest]
    #[case::option_box(
        r"pub struct UserSchema { pub id: i32, pub memo: Option<Box<memo::Schema>>, }"
    )]
    #[case::schema_suffix(r"pub struct UserSchema { pub id: i32, pub memo: Box<MemoSchema>, }")]
    fn schema_reference_patterns_are_circular(#[case] definition: &str) {
        assert_eq!(
            analyze_circular_refs(&path(&["crate", "models", "memo"]), &[], definition)
                .circular_fields,
            ["memo"]
        );
    }

    /// A struct without any relation / schema-typed field: nothing is circular
    /// and there is no FK relation. (A named struct's fields always have an
    /// ident, so no "field without ident" case exists to test.)
    #[test]
    fn test_circular_fields_plain_struct_is_not_circular() {
        let analysis = analyze_circular_refs(
            &path(&["crate", "test"]),
            &[],
            r"pub struct Schema { pub id: i32, pub name: String, }",
        );
        assert_eq!(analysis.circular_fields, Vec::<String>::new());
        assert!(!analysis.has_fk_relations);
    }

    #[rstest]
    #[case::plain_source_schema("MemoSchema", true)]
    #[case::non_path_type("&str", false)]
    fn type_target_detection_handles_non_relation_types(
        #[case] type_source: &str,
        #[case] expected: bool,
    ) {
        let ty: syn::Type = syn::parse_str(type_source).unwrap();
        assert_eq!(
            type_targets_source_schema(&ty, "memo", "MemoSchema"),
            expected
        );
    }

    #[test]
    fn type_target_detection_rejects_empty_type_path() {
        let ty = syn::Type::Path(syn::TypePath {
            attrs: Vec::new(),
            qself: None,
            path: syn::Path {
                leading_colon: None,
                segments: syn::punctuated::Punctuated::new(),
            },
        });

        assert!(!type_targets_source_schema(&ty, "memo", "MemoSchema"));
    }
}
