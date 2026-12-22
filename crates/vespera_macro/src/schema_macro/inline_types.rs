//! Inline type generation for circular references
//!
//! When schemas have circular references, we generate inline types that
//! exclude the circular fields to prevent infinite recursion.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use proc_macro2::TokenStream;
use quote::{ToTokens as _, quote};

use super::{
    default_checks::default_check,
    field_attrs::{carried_field_attrs, reroot_schema_attr},
    file_cache::{get_circular_analysis, get_module_path_from_schema_path},
    file_lookup::{call_site_module, find_model_from_schema_path},
    module_scope::readable_from,
    seaorm::{RelationFieldInfo, convert_type_with_chrono},
    transformation::{RenameAll, reroot_serde_paths, serde_only_attrs, unreadable_serde_path},
    type_utils::{is_seaorm_relation_type, snake_to_pascal_case},
};
use crate::parser::{extract_rename_all, extract_skip};

/// Information about an inline relation type to generate
pub struct InlineRelationType {
    /// Name of the inline type (e.g., `MemoResponseRel_User`)
    pub type_name: syn::Ident,
    /// The first kept field's serde function path the call site cannot read
    /// (a private `default_title` of the related model's module): the type
    /// is emitted at the call site, so the caller refuses it (R41-B2-02).
    pub serde_path_error: Option<syn::Error>,
    /// Fields to include (excluding circular references)
    pub fields: Vec<InlineField>,
    /// The target model's `rename_all`, per serde side (camelCase when it
    /// has none)
    pub rename_all: RenameAll,
}

impl InlineRelationType {
    /// Refuses the type when a kept field's serde path is unreadable from the
    /// call site, where the type is emitted (R41-B2-02).
    pub fn check_serde_path(&self) -> syn::Result<()> {
        self.serde_path_error.clone().map_or(Ok(()), Err)
    }

    /// The names of the kept fields (the circular-field list the parent keeps).
    pub fn field_names(&self) -> Vec<String> {
        self.fields.iter().map(|f| f.name.to_string()).collect()
    }
}

/// The inline relation types of one `schema_type!`, keyed by type name.
///
/// The name is the parent's name plus the relation field's Rust name in
/// PascalCase with every `_` dropped, so `user_1` and `user1` both name
/// `Parent_User1`: two structs of one name (E0428) and a duplicate OpenAPI
/// component. The name is public, so it stays; the second of two colliding
/// relation fields is refused with a spanned error instead (R84-SM3-L1).
/// Only fields whose `cfg`s are provably exclusive (one `#[cfg(P)]`, the
/// other `#[cfg(not(P))]`) may share a name: any other pair, an ungated
/// field included, can be active together (R85-SM3-L1).
#[derive(Default)]
pub struct InlineTypeClaims(BTreeMap<String, Vec<(TokenStream, syn::Ident)>>);

impl InlineTypeClaims {
    /// Refuses `ty` when its serde paths are unreadable (R41-B2-02) or when
    /// another relation field that is not provably exclusive with `cfg`
    /// already named it.
    pub fn claim(
        &mut self,
        ty: &InlineRelationType,
        rel: &RelationFieldInfo,
        cfg: &TokenStream,
    ) -> syn::Result<()> {
        ty.check_serde_path()?;
        let field = &rel.field_name;
        let claims = self.0.entry(ty.type_name.to_string()).or_default();
        if let Some((_, other)) = claims
            .iter()
            .find(|(other_cfg, _)| !provably_exclusive(other_cfg, cfg))
        {
            return Err(syn::Error::new_spanned(
                field,
                format!(
                    "schema_type!: relation fields `{other}` and `{field}` both name their inline type `{}` (the field name in PascalCase with `_` dropped); rename one of the two Rust fields so the names differ, keeping the JSON key with `#[serde(rename = \"..\")]`",
                    ty.type_name
                ),
            ));
        }
        claims.push((cfg.clone(), field.clone()));
        Ok(())
    }
}

/// The predicate of a field's single `#[cfg(..)]` (the `field_cfg` tokens).
/// `None` for no `cfg` and for several stacked ones: those are not
/// compared, so they stay refused.
fn single_cfg_predicate(cfg: &TokenStream) -> Option<syn::Meta> {
    let attrs = syn::parse::Parser::parse2(syn::Attribute::parse_outer, cfg.clone()).ok()?;
    match attrs.as_slice() {
        [
            syn::Attribute {
                meta: syn::Meta::List(list),
                ..
            },
        ] if list.path.is_ident("cfg") => syn::parse2(list.tokens.clone()).ok(),
        _ => None,
    }
}

/// Whether two field `cfg`s are never active together: one predicate is
/// `not(..)` around exactly the other.
fn provably_exclusive(a: &TokenStream, b: &TokenStream) -> bool {
    let (Some(a), Some(b)) = (single_cfg_predicate(a), single_cfg_predicate(b)) else {
        return false;
    };
    let negated = |meta: &syn::Meta| match meta {
        syn::Meta::List(list) if list.path.is_ident("not") => Some(list.tokens.to_string()),
        _ => None,
    };
    let (a_text, b_text) = (
        a.to_token_stream().to_string(),
        b.to_token_stream().to_string(),
    );
    negated(&a).is_some_and(|inner| inner == b_text)
        || negated(&b).is_some_and(|inner| inner == a_text)
}

/// A field in an inline relation type
pub struct InlineField {
    pub name: syn::Ident,
    pub ty: TokenStream,
    pub attrs: Vec<syn::Attribute>,
}

/// Generate inline relation type definition for circular references.
///
/// When `MemoSchema.user` (a `BelongsTo<user::Entity>`) would embed the user
/// model whose own `memo: HasOne<memo::Entity>` / `BelongsTo` field points
/// back at the memo (a `HasMany` back-reference is never circular: it is not
/// loaded recursively), we instead generate an inline type `MemoSchema_User`
/// holding the user's plain columns: the circular field AND every other
/// relation field are left out. `None` when no field is circular.
///
/// The `schema_name_override` parameter allows using a custom schema name (e.g., "`MemoSchema`")
/// instead of the Rust struct name (e.g., "Schema") for the inline type name.
pub fn generate_inline_relation_type(
    parent_type_name: &syn::Ident,
    rel_info: &RelationFieldInfo,
    source_module_path: &[String],
    schema_name_override: Option<&str>,
) -> Option<InlineRelationType> {
    // Find the target model definition
    let schema_path_str = rel_info.schema_path.to_string();
    let model_metadata = find_model_from_schema_path(&schema_path_str)?;
    let model_def = &model_metadata.definition;

    generate_inline_relation_type_from_def(
        parent_type_name,
        rel_info,
        source_module_path,
        schema_name_override,
        model_def,
    )
}

/// Internal version that accepts model definition directly (for testing)
pub fn generate_inline_relation_type_from_def(
    parent_type_name: &syn::Ident,
    rel_info: &RelationFieldInfo,
    source_module_path: &[String],
    schema_name_override: Option<&str>,
    model_def: &str,
) -> Option<InlineRelationType> {
    generate_inline_type_core(
        parent_type_name,
        rel_info,
        source_module_path,
        schema_name_override,
        model_def,
        true, // check circular fields
    )
}

/// Generate inline relation type for `HasMany` with ALL relations stripped.
///
/// When a `HasMany` relation is explicitly picked, the nested items should have
/// NO relation fields at all (not even FK relations). This prevents infinite
/// nesting and keeps the schema simple.
///
/// Example: If `UserSchema` picks "memos", each memo in the list will have
/// id, `user_id`, title, content, etc. but NO user or comments relations.
pub fn generate_inline_relation_type_no_relations(
    parent_type_name: &syn::Ident,
    rel_info: &RelationFieldInfo,
    source_module_path: &[String],
    schema_name_override: Option<&str>,
) -> Option<InlineRelationType> {
    // Find the target model definition
    let schema_path_str = rel_info.schema_path.to_string();
    let model_metadata = find_model_from_schema_path(&schema_path_str)?;
    let model_def = &model_metadata.definition;

    generate_inline_relation_type_no_relations_from_def(
        parent_type_name,
        rel_info,
        source_module_path,
        schema_name_override,
        model_def,
    )
}

/// Internal version that accepts model definition directly (for testing)
pub fn generate_inline_relation_type_no_relations_from_def(
    parent_type_name: &syn::Ident,
    rel_info: &RelationFieldInfo,
    source_module_path: &[String],
    schema_name_override: Option<&str>,
    model_def: &str,
) -> Option<InlineRelationType> {
    generate_inline_type_core(
        parent_type_name,
        rel_info,
        source_module_path,
        schema_name_override,
        model_def,
        false, // skip all relations without circular check
    )
}

/// Core implementation shared by both circular-reference and no-relations variants.
///
/// When `check_circular` is `true`:
///   - Detects circular fields via `get_circular_analysis`
///   - Returns `None` if no circular fields exist (no inline type needed)
///   - Excludes circular fields from the generated type
///
/// When `check_circular` is `false`:
///   - Skips ALL relation types unconditionally
///   - Always proceeds (no early return)
fn generate_inline_type_core(
    parent_type_name: &syn::Ident,
    rel_info: &RelationFieldInfo,
    source_module_path: &[String],
    schema_name_override: Option<&str>,
    model_def: &str,
    check_circular: bool,
) -> Option<InlineRelationType> {
    // Parse the model struct
    let mut parsed_model: syn::ItemStruct =
        super::file_cache::parse_struct_cached(model_def).ok()?;
    super::instantiate::name_self_in_types(&mut parsed_model);
    let self_path = parsed_model.ident.clone().into();
    super::transformation::name_self_in_paths(&mut parsed_model, &self_path);
    super::field_attrs::hoist_cfg_attr_cfgs(&mut parsed_model);

    // IMPORTANT: Use the TARGET model's module path for type resolution, not the parent's.
    // This ensures enum types are resolved to the correct module path
    // instead of incorrectly using the parent module path.
    let target_module_path = get_module_path_from_schema_path(&rel_info.schema_path);
    let effective_module_path = if target_module_path.is_empty() {
        source_module_path
    } else {
        &target_module_path
    };

    // Detect circular fields only when requested
    let circular_fields: Vec<String> = if check_circular {
        let fields = get_circular_analysis(source_module_path, &target_module_path, model_def)
            .circular_fields;
        // If no circular fields, no need for inline type
        if fields.is_empty() {
            return None;
        }
        fields
    } else {
        Vec::new()
    };

    // The model's rename_all (or camelCase), both sides: a split
    // `rename_all(serialize = .., deserialize = ..)` used to collapse to the
    // serialize side, so the inline type read the wrong keys.
    // The inline type derives serde, which never reads the model's
    // `try_from_multipart(rename_all)` fallback (R24-SM4-M1): serde's own rule.
    let serde_attrs = serde_only_attrs(&parsed_model.attrs);
    let effective = extract_rename_all(&serde_attrs).unwrap_or_else(|| "camelCase".to_string());
    let rename_all = RenameAll::new(None, &serde_attrs, &effective);

    // Generate inline type name: {SchemaName}_{Field}
    // Use custom schema name if provided, otherwise use the Rust struct name
    let parent_name = schema_name_override.map_or_else(
        || crate::parser::strip_raw_prefix_owned(parent_type_name.to_string()),
        std::string::ToString::to_string,
    );
    let field_name_pascal = snake_to_pascal_case(&crate::parser::strip_raw_prefix_owned(
        rel_info.field_name.to_string(),
    ));
    let inline_type_name = syn::Ident::new(
        &ident_safe(&format!("{parent_name}_{field_name_pascal}")),
        proc_macro2::Span::call_site(),
    );

    // Collect fields, excluding circular ones and/or relation types
    let mut fields = Vec::with_capacity(8);
    let call_site = call_site_module();
    let mut serde_path_error: Option<syn::Error> = None;
    if let syn::Fields::Named(fields_named) = &parsed_model.fields {
        for field in &fields_named.named {
            let field_ident = field.ident.as_ref()?;

            // Skip circular fields (only when check_circular is true)
            if check_circular {
                let field_name_str = field_ident.to_string();
                if circular_fields.contains(&field_name_str) {
                    continue;
                }
            }

            // Skip relation types (HasOne, HasMany, BelongsTo)
            if is_seaorm_relation_type(&field.ty) {
                continue;
            }

            // Skip fields with serde(skip)
            if extract_skip(&field.attrs) {
                continue;
            }

            // Skip a field the call site cannot read (private, in the related
            // model's module): the `from_model` construction reads every inline
            // field, which would be E0616 there (R22-SM2-L1).
            if !readable_from(&field.vis, effective_module_path, call_site.as_deref()) {
                continue;
            }

            // Keep serde (function paths re-rooted at the target module, the
            // type is emitted at the call site), schema (the inline type
            // derives `Schema`: an explicit `#[schema(default)]` documents a
            // `#[serde(default = "fn")]` whose value is not a literal), doc
            // and cfg attributes (the construction repeats the cfg), plus the
            // `serde` / `schema` items of a `cfg_attr` (its `rename` keeps
            // the wire name the target's own Schema has).
            let mut kept_attrs: Vec<syn::Attribute> =
                reroot_serde_paths(&field.attrs, effective_module_path)
                    .into_iter()
                    .map(|attr| {
                        if attr.path().is_ident("schema") {
                            reroot_schema_attr(&attr, effective_module_path)
                        } else {
                            attr
                        }
                    })
                    .filter(|attr| {
                        let path = attr.path();
                        ["serde", "schema", "doc", "cfg"]
                            .iter()
                            .any(|key| path.is_ident(key))
                    })
                    .collect();
            serde_path_error = serde_path_error.or_else(|| {
                unreadable_serde_path(&field.attrs, effective_module_path, call_site.as_deref())
            });
            let scope = (effective_module_path, [].as_slice());
            let carried = carried_field_attrs(&field.attrs, true, scope, false);
            let cfg_attrs = carried.cfg_serde_attrs().into_iter();
            kept_attrs.extend(
                cfg_attrs
                    .chain(carried.cfg_schema_attrs())
                    .map(|tokens| syn::parse_quote!(#tokens)),
            );

            // Convert SeaORM datetime types to chrono equivalents
            // Use the target model's module path to correctly resolve enum types
            let converted_ty = convert_type_with_chrono(&field.ty, effective_module_path);
            fields.push(InlineField {
                name: field_ident.clone(),
                ty: converted_ty,
                attrs: kept_attrs,
            });
        }
    }

    Some(InlineRelationType {
        type_name: inline_type_name,
        fields,
        rename_all,
        serde_path_error,
    })
}

/// `name` as a valid Rust identifier: a `name = "..."` schema override may
/// contain characters (`-`, `.`, spaces) or start with a digit, which used
/// to panic `syn::Ident::new` for the inline relation type. Identifier
/// characters (non-ASCII ones such as `메모` too) are kept and every other
/// one becomes `_u{hex}_`, so distinct names stay distinct (`"메모"` /
/// `"회원"` and `"memo-detail"` / `"memo.detail"` all used to collapse into
/// one ident: E0428). Intentionally, every `_` before a `u` is escaped too
/// (`get_users` gives `get_u5f_users`): changing that would rename public
/// OpenAPI components (R48-SM3-L2).
fn ident_safe(name: &str) -> String {
    // Intentional (R48-SM3-L2, kept so public component names do not change):
    // every `_` followed by `u` is escaped too, so `get_users` becomes
    // `get_u5f_users`. The escape is injective, so the extra `_u5f` is only a
    // cosmetic cost of the rule, not a collision.
    // `_u<hex>_` escapes one character, so the escape is injective only if a
    // literal `_u` is escaped too (`memo-detail` and `memo_u2d_detail` both
    // became `memo_u2d_detail`), as is a leading `_` and a leading digit
    // (`1x` against `_1x`). Every character then yields a valid identifier
    // part, and the caller appends `_<Field>`, so the result is never a
    // keyword and never empty: no fallback is needed.
    let mut ident = String::with_capacity(name.len());
    let mut chars = name.chars().peekable();
    let mut first = true;
    while let Some(c) = chars.next() {
        let escape = match c {
            '_' => first || chars.peek() == Some(&'u'),
            c if c.is_ascii_digit() => first,
            c if c.is_ascii_alphanumeric() => false,
            // Every other ASCII character escapes (`syn` would accept a
            // trailing space in a probe).
            c if c.is_ascii() => true,
            c => {
                let probe = if first {
                    c.to_string()
                } else {
                    format!("a{c}")
                };
                syn::parse_str::<syn::Ident>(&probe).is_err()
            }
        };
        if escape {
            let _ = write!(ident, "_u{:x}_", u32::from(c));
        } else {
            ident.push(c);
        }
        first = false;
    }
    ident
}

/// Generate the struct definition `TokenStream` for an inline relation type.
pub fn generate_inline_type_definition(inline_type: &InlineRelationType) -> TokenStream {
    let type_name = &inline_type.type_name;
    let rename_all = inline_type.rename_all.attr();

    let field_tokens: Vec<TokenStream> = inline_type
        .fields
        .iter()
        .map(|f| {
            let name = &f.name;
            let ty = &f.ty;
            let attrs = &f.attrs;
            quote! {
                #(#attrs)*
                pub #name: #ty
            }
        })
        .collect();

    // The derived `Deserialize` fills a `skip_deserializing` / `default` field
    // with `Default::default()` (R58-SM3-L1).
    let default_checks: Vec<TokenStream> = inline_type
        .fields
        .iter()
        .filter_map(|f| default_check(type_name, &f.name, &f.attrs, &f.ty, false))
        .collect();

    quote! {
        #[derive(Clone, serde::Serialize, serde::Deserialize, vespera::Schema)]
        #rename_all
        pub struct #type_name {
            #(#field_tokens),*
        }
        #(#default_checks)*
    }
}

#[cfg(test)]
mod tests;
