use std::collections::{HashMap, HashSet};
use syn::ext::IdentExt;

use syn::Type;
use vespera_core::schema::SchemaRef;

use crate::{
    parser::schema::{
        SerdeSide, definition_key, extract_field_codec, extract_field_rename_for,
        extract_rename_all_for, extract_serde_skip_flags, extract_transparent, is_primitive_type,
        nullable_schema_ref, rename_field, schema_attrs::extract_schema_constraints,
        single_emitted_field, strip_raw_prefix_owned, substitute_type,
        wire_override::container_override_type,
    },
    parser::type_groups::{strip_type_groups, unwrap_option},
    schema_macro::type_utils::is_primitive_like as utils_is_primitive_like,
};

pub(super) fn is_primitive_or_like(ty: &Type) -> bool {
    is_primitive_type(ty) || utils_is_primitive_like(ty)
}

pub(super) fn convert_to_inline_schema(field_schema: SchemaRef, is_optional: bool) -> SchemaRef {
    if is_optional {
        return nullable_schema_ref(field_schema);
    }
    field_schema
}

pub(super) fn is_known_type(
    ty: &Type,
    known_schemas: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
) -> bool {
    if is_primitive_type(ty) {
        return true;
    }

    if let Type::Path(type_path) = ty {
        // A segment-less path names no known type: report `false` rather than panic.
        let Some(segment) = type_path.path.segments.last() else {
            return false;
        };
        let ident_str = segment.ident.unraw().to_string();
        if struct_definitions.contains_key(ident_str.as_str())
            || known_schemas.contains(ident_str.as_str())
        {
            return true;
        }

        if let syn::PathArguments::AngleBracketed(args) = &segment.arguments {
            match ident_str.as_str() {
                "Vec" | "HashSet" | "BTreeSet" | "Option" => {
                    if let Some(syn::GenericArgument::Type(inner_ty)) = args.args.first() {
                        return is_known_type(inner_ty, known_schemas, struct_definitions);
                    }
                }
                _ => {}
            }
        }
    }

    false
}

/// The struct named by `ty`'s last path segment, when `struct_definitions`
/// holds it as a struct with **named** fields (see [`struct_definition`]).
pub(super) fn named_struct_fields(
    ty: &Type,
    struct_definitions: &HashMap<&str, &str>,
) -> Option<syn::ItemStruct> {
    struct_definition(ty, struct_definitions)
        .filter(|struct_item| matches!(struct_item.fields, syn::Fields::Named(_)))
}

/// The struct named by `ty`'s last path segment, of any shape (named, tuple
/// or unit), when `struct_definitions` holds it.
///
/// A generic struct's field types are instantiated with `ty`'s type
/// arguments (`Paged<Filter>` → `T` = `Filter`; a missing argument takes the
/// parameter's default), so a flattened `T` or a `T`-typed field documents
/// the concrete type.
pub(super) fn struct_definition(
    ty: &Type,
    struct_definitions: &HashMap<&str, &str>,
) -> Option<syn::ItemStruct> {
    struct_definition_keyed(ty, struct_definitions).map(|(_, struct_item)| struct_item)
}

/// [`struct_definition`] with the resolved definition key of `ty` (see
/// [`definition_key`]), which tells two same-named structs apart.
pub(super) fn struct_definition_keyed(
    ty: &Type,
    struct_definitions: &HashMap<&str, &str>,
) -> Option<(String, syn::ItemStruct)> {
    let Type::Path(type_path) = strip_type_groups(ty) else {
        return None;
    };
    let segment = type_path.path.segments.last()?;
    let key = definition_key(&type_path.path, |key| struct_definitions.contains_key(key))?;
    let mut struct_item =
        syn::parse_str::<syn::ItemStruct>(struct_definitions.get(key.as_str())?).ok()?;
    let names: Vec<String> = struct_item
        .generics
        .type_params()
        .map(|param| param.ident.unraw().to_string())
        .collect();
    if names.is_empty() {
        return Some((key, struct_item));
    }
    let args = type_param_arguments(&struct_item.generics, &segment.arguments);
    // Each parameter: its argument, else its default (which may name earlier
    // parameters, already concrete), else itself (left unresolved).
    let mut concrete: Vec<Type> = Vec::with_capacity(names.len());
    for (index, param) in struct_item.generics.type_params().enumerate() {
        let ty = args.get(index).copied().flatten().map_or_else(
            || {
                param.default.as_ref().map_or_else(
                    || {
                        let ident = &param.ident;
                        syn::parse_quote!(#ident)
                    },
                    |(_, default)| {
                        let earlier: Vec<&Type> = concrete.iter().collect();
                        substitute_type(default, &names[..index], &earlier)
                    },
                )
            },
            Type::clone,
        );
        concrete.push(ty);
    }
    let concrete: Vec<&Type> = concrete.iter().collect();
    let substitute = |ty: &Type| substitute_type(ty, &names, &concrete);
    for field in &mut struct_item.fields {
        field.ty = substitute(&field.ty);
        substitute_attr_types(&mut field.attrs, &substitute);
    }
    substitute_attr_types(&mut struct_item.attrs, &substitute);
    Some((key, struct_item))
}

/// Substitutes the type parameters inside the `#[schema(value_type = T)]` and
/// container `#[serde(from = "T" | try_from = "T" | into = "T")]` attributes of
/// a generic definition, so the instance a walk reads documents its concrete
/// types (`Key<u64>` with `from = "(T, String)"` reads `(u64, String)`).
/// Other attribute keys are left as they are.
fn substitute_attr_types(attrs: &mut [syn::Attribute], substitute: &impl Fn(&Type) -> Type) {
    for attr in attrs {
        if let syn::Meta::List(list) = &mut attr.meta
            && (list.path.is_ident("schema") || list.path.is_ident("serde"))
        {
            list.tokens = substitute_attr_tokens(list.tokens.clone(), substitute);
        }
    }
}

/// [`substitute_attr_types`] over one attribute's token list.
fn substitute_attr_tokens(
    tokens: proc_macro2::TokenStream,
    substitute: &impl Fn(&Type) -> Type,
) -> proc_macro2::TokenStream {
    use proc_macro2::{Literal, TokenTree};
    use quote::ToTokens;
    let trees: Vec<TokenTree> = tokens.into_iter().collect();
    let mut out = proc_macro2::TokenStream::new();
    let mut index = 0;
    while index < trees.len() {
        let key = match &trees[index] {
            TokenTree::Ident(key) if key == "value_type" => Some(key),
            TokenTree::Ident(key) if key == "from" || key == "try_from" || key == "into" => {
                Some(key)
            }
            _ => None,
        };
        let is_assign =
            matches!(trees.get(index + 1), Some(TokenTree::Punct(eq)) if eq.as_char() == '=');
        if let (Some(key), true) = (key, is_assign) {
            let value = index + 2;
            if key == "value_type" {
                // A type runs to the next comma outside its angle brackets.
                let mut end = value;
                let mut depth = 0_usize;
                while let Some(tree) = trees.get(end) {
                    // The `>` of a `->` arrow (`fn() -> u8`) closes no angle bracket.
                    if let TokenTree::Punct(dash) = tree
                        && dash.as_char() == '-'
                        && matches!(trees.get(end + 1), Some(TokenTree::Punct(next)) if next.as_char() == '>')
                    {
                        end += 2;
                        continue;
                    }
                    match tree {
                        TokenTree::Punct(punct) if punct.as_char() == '<' => depth += 1,
                        TokenTree::Punct(punct) if punct.as_char() == '>' => {
                            depth = depth.saturating_sub(1);
                        }
                        TokenTree::Punct(punct) if punct.as_char() == ',' && depth == 0 => break,
                        _ => {}
                    }
                    end += 1;
                }
                let ty_tokens: proc_macro2::TokenStream =
                    trees[value..end].iter().cloned().collect();
                if let Ok(ty) = syn::parse2::<Type>(ty_tokens) {
                    out.extend([trees[index].clone(), trees[index + 1].clone()]);
                    out.extend(quote::ToTokens::to_token_stream(&substitute(&ty)));
                    index = end;
                    continue;
                }
            } else if let Some(TokenTree::Literal(literal)) = trees.get(value)
                && let Ok(text) = syn::parse2::<syn::LitStr>(literal.to_token_stream())
                && let Ok(ty) = text.parse::<Type>()
            {
                out.extend([trees[index].clone(), trees[index + 1].clone()]);
                let rewritten = quote::ToTokens::to_token_stream(&substitute(&ty)).to_string();
                out.extend([TokenTree::Literal(Literal::string(&rewritten))]);
                index = value + 1;
                continue;
            }
        }
        out.extend([trees[index].clone()]);
        index += 1;
    }
    out
}

/// The use-site argument of each type parameter of `generics`, in declaration
/// order (`None` where the use site omits it). Arguments are matched to
/// parameters by position over the non-lifetime parameters, so a const
/// parameter takes its argument's slot even when that argument is written as
/// a bare path (`Buf<SIZE, u32>`: syn reads `SIZE` as a type argument).
fn type_param_arguments<'a>(
    generics: &syn::Generics,
    arguments: &'a syn::PathArguments,
) -> Vec<Option<&'a Type>> {
    let given: Vec<&syn::GenericArgument> = match arguments {
        syn::PathArguments::AngleBracketed(args) => args
            .args
            .iter()
            .filter(|arg| !matches!(arg, syn::GenericArgument::Lifetime(_)))
            .collect(),
        _ => Vec::new(),
    };
    let mut given = given.into_iter();
    let mut types = Vec::new();
    for param in generics
        .params
        .iter()
        .filter(|param| !matches!(param, syn::GenericParam::Lifetime(_)))
    {
        let arg = given.next();
        if let syn::GenericParam::Type(_) = param {
            types.push(match arg {
                Some(syn::GenericArgument::Type(ty)) => Some(ty),
                _ => None,
            });
        }
    }
    types
}

/// The type a syntactic newtype struct (`struct Ids(TwoIds);`) is read as:
/// its field's type, or the field's `#[schema(value_type = T)]`. `None` for
/// any other struct, a skipped field, and a field whose wire shape is not
/// known (`#[schema(any)]`, a custom `deserialize_with`).
pub(super) fn newtype_source(struct_item: &syn::ItemStruct) -> Option<Type> {
    let syn::Fields::Unnamed(fields) = &struct_item.fields else {
        return None;
    };
    let [field] = fields.unnamed.iter().collect::<Vec<_>>()[..] else {
        return None;
    };
    let flags = extract_serde_skip_flags(&field.attrs);
    let constraints = extract_schema_constraints(&field.attrs);
    if flags.skip
        || flags.skip_deserializing
        || constraints.any_decides()
        || extract_field_codec(&field.attrs).custom_for(SerdeSide::Deserialize)
    {
        return None;
    }
    Some(
        constraints
            .value_type
            .map_or_else(|| field.ty.clone(), |value_type| value_type.0),
    )
}

/// How many container `from` / `try_from` / `transparent` hops are followed
/// (a cycle stops).
pub(super) const MAX_CONVERSION_DEPTH: usize = 8;

/// The type serde reads INSTEAD of `struct_item`'s own fields (named or
/// tuple): the container `from` / `try_from` (or `#[schema(value_type)]`)
/// source, or the transparent field of a `#[serde(transparent)]` struct —
/// serde's rule: the only field that is not `PhantomData`, not skipped and
/// not `#[serde(default)]` on the deserialize side.
pub(super) fn deserialized_instead(struct_item: &syn::ItemStruct) -> Option<Type> {
    container_override_type(&struct_item.attrs, SerdeSide::Deserialize).or_else(|| {
        extract_transparent(&struct_item.attrs)
            .then(|| single_emitted_field(struct_item.fields.iter(), SerdeSide::Deserialize))
            .flatten()
            .map(|field| field.ty.clone())
    })
}

/// `ty` with every container conversion / `transparent` hop followed: the
/// type a `Query<ty>` / `Path<ty>` actually reads (`ty` itself when it is
/// not such a struct).
pub(super) fn deserialized_source(ty: &Type, struct_definitions: &HashMap<&str, &str>) -> Type {
    let mut current = ty.clone();
    for _ in 0..MAX_CONVERSION_DEPTH {
        match struct_definition(&current, struct_definitions)
            .as_ref()
            .and_then(deserialized_instead)
        {
            Some(source) => current = source,
            None => break,
        }
    }
    current
}

/// Whether `struct_definitions` holds `ty`'s last path segment as a struct of
/// any shape (named, tuple or unit).
pub(super) fn is_defined_struct(ty: &Type, struct_definitions: &HashMap<&str, &str>) -> bool {
    let Type::Path(type_path) = ty else {
        return false;
    };
    definition_key(&type_path.path, |key| struct_definitions.contains_key(key))
        .and_then(|key| struct_definitions.get(key.as_str()))
        .is_some_and(|definition| syn::parse_str::<syn::ItemStruct>(definition).is_ok())
}

/// The struct definition a documented field type names, for inlining the
/// `$ref` its field schema carries. The definition is read from the type, not
/// looked up by the ref's component name: `#[schema(name)]` may give another
/// struct that name (`Pagination` documented as `Page`, beside an unrelated
/// `Page`). `Option` and the transparent pointers are read through; a generic
/// instance keeps its `$ref` (a materialised component).
pub(super) fn nested_struct_definition(
    ty: &Type,
    struct_definitions: &HashMap<&str, &str>,
) -> Option<syn::ItemStruct> {
    let mut ty = unwrap_option(ty);
    while let Some(inner) = transparent_pointer_inner(ty) {
        ty = inner;
    }
    let generic = matches!(
        strip_type_groups(ty),
        Type::Path(type_path) if type_path.path.segments.last().is_some_and(|segment| !segment.arguments.is_none())
    );
    if generic {
        return None;
    }
    struct_definition(ty, struct_definitions)
}

/// The `T` of a `Box<T>` / `Arc<T>` / `Rc<T>` / `Cow<'_, T>`, which a schema
/// reads through (see `parse_type_impl`).
fn transparent_pointer_inner(ty: &Type) -> Option<&Type> {
    let Type::Path(type_path) = strip_type_groups(ty) else {
        return None;
    };
    let segment = type_path.path.segments.last()?;
    let transparent = matches!(
        segment.ident.unraw().to_string().as_str(),
        "Box" | "Arc" | "Rc" | "Cow"
    );
    match &segment.arguments {
        syn::PathArguments::AngleBracketed(args) if transparent => {
            args.args.iter().find_map(|arg| match arg {
                syn::GenericArgument::Type(inner) => Some(inner),
                _ => None,
            })
        }
        _ => None,
    }
}

/// The container `rename_all` rule serde applies when DESERIALIZING — path
/// and query parameters are input only.
pub(super) fn input_rename_all(attrs: &[syn::Attribute]) -> Option<String> {
    extract_rename_all_for(attrs, SerdeSide::Deserialize)
}

/// The wire name serde reads a named field from (the deserialize side, since
/// parameters are input only): `#[serde(rename)]` wins over the container's
/// `rename_all`; a raw identifier loses its `r#` prefix.
pub(super) fn serde_field_name(field: &syn::Field, rename_all: Option<&str>) -> String {
    extract_field_rename_for(&field.attrs, SerdeSide::Deserialize).unwrap_or_else(|| {
        let rust_name = field.ident.as_ref().map_or_else(String::new, |ident| {
            strip_raw_prefix_owned(ident.to_string())
        });
        rename_field(&rust_name, rename_all)
    })
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use rstest::rstest;
    use syn::Type;
    use vespera_core::schema::{Reference, Schema, SchemaRef, SchemaType};

    use super::*;
    use crate::schema_macro::type_utils::is_map_type as utils_is_map_type;

    #[rstest]
    #[case("String", true)]
    #[case("i32", true)]
    #[case("Vec<String>", true)]
    #[case("Option<bool>", true)]
    #[case("CustomType", false)]
    fn primitive_like(#[case] type_str: &str, #[case] expected: bool) {
        let ty: Type = syn::parse_str(type_str).unwrap();
        assert_eq!(is_primitive_or_like(&ty), expected);
    }

    #[rstest]
    #[case("HashMap<String, String>", true)]
    #[case("BTreeMap<String, String>", true)]
    #[case("String", false)]
    #[case("Vec<i32>", false)]
    fn map_type(#[case] type_str: &str, #[case] expected: bool) {
        let ty: Type = syn::parse_str(type_str).unwrap();
        assert_eq!(utils_is_map_type(&ty), expected);
    }

    #[rstest]
    #[case("i32", HashSet::new(), HashMap::new(), true)]
    #[case("User", HashSet::new(), {
        let mut map = HashMap::new();
        map.insert("User", "pub struct User { id: i32 }");
        map
    }, true)]
    #[case("Product", {
        let mut set = HashSet::new();
        set.insert("Product");
        set
    }, HashMap::new(), true)]
    #[case("Vec<i32>", HashSet::new(), HashMap::new(), true)]
    #[case("Option<String>", HashSet::new(), HashMap::new(), true)]
    #[case("UnknownType", HashSet::new(), HashMap::new(), false)]
    fn known_type(
        #[case] type_str: &str,
        #[case] known_schemas: HashSet<&str>,
        #[case] struct_definitions: HashMap<&str, &str>,
        #[case] expected: bool,
    ) {
        let ty: Type = syn::parse_str(type_str).unwrap();
        assert_eq!(
            is_known_type(&ty, &known_schemas, &struct_definitions),
            expected
        );
    }

    #[test]
    fn known_type_empty_segments() {
        use syn::punctuated::Punctuated;

        let ty = Type::Path(syn::TypePath {
            attrs: Vec::new(),
            qself: None,
            path: syn::Path {
                leading_colon: None,
                segments: Punctuated::new(),
            },
        });
        assert!(!is_known_type(&ty, &HashSet::new(), &HashMap::new()));
    }

    #[test]
    fn known_type_non_path_type_is_false() {
        let ty: Type = syn::parse_str("(i32, String)").unwrap();
        assert!(!is_known_type(&ty, &HashSet::new(), &HashMap::new()));
        assert!(!is_defined_struct(&ty, &HashMap::new()));
    }

    #[test]
    fn known_type_non_vec_option_generic() {
        let known_schemas = HashSet::new();
        let struct_definitions = HashMap::new();
        let ty: Type = syn::parse_str("Box<i32>").unwrap();
        assert!(!is_known_type(&ty, &known_schemas, &struct_definitions));
        let ty: Type = syn::parse_str("Result<i32, String>").unwrap();
        assert!(!is_known_type(&ty, &known_schemas, &struct_definitions));
    }

    #[test]
    fn convert_to_inline_schema_inline() {
        let schema = SchemaRef::Inline(Box::new(Schema::string()));
        let result = convert_to_inline_schema(schema, false);
        let SchemaRef::Inline(s) = result else {
            panic!("Expected Inline")
        };
        assert_eq!(s.schema_type, Some(SchemaType::String));
        assert!(s.nullable.is_none());
    }

    #[test]
    fn convert_to_inline_schema_inline_optional() {
        let schema = SchemaRef::Inline(Box::new(Schema::string()));
        let result = convert_to_inline_schema(schema, true);
        let SchemaRef::Inline(s) = result else {
            panic!("Expected Inline")
        };
        assert_eq!(s.schema_type, Some(SchemaType::String));
        assert_eq!(s.nullable, Some(true));
    }

    #[test]
    fn convert_to_inline_schema_ref_optional_preserves_ref_path() {
        let schema = SchemaRef::Ref(Reference {
            ref_path: "#/components/schemas/User".to_string(),
        });
        let result = convert_to_inline_schema(schema, true);
        let SchemaRef::Inline(s) = result else {
            panic!("Expected Inline wrapper")
        };
        assert_eq!(s.ref_path, Some("#/components/schemas/User".to_string()));
        assert_eq!(s.nullable, Some(true));
        assert_eq!(s.schema_type, None);
    }

    #[test]
    fn convert_to_inline_schema_ref_required_passes_through() {
        let schema = SchemaRef::Ref(Reference::schema("SomeType"));
        let result = convert_to_inline_schema(schema, false);
        let SchemaRef::Ref(r) = result else {
            panic!("Expected $ref")
        };
        assert_eq!(r.ref_path, "#/components/schemas/SomeType");
    }

    #[test]
    fn convert_to_inline_schema_ref_optional_wraps_nullable() {
        let schema = SchemaRef::Ref(Reference::schema("User"));
        let result = convert_to_inline_schema(schema, true);
        let SchemaRef::Inline(s) = result else {
            panic!("Expected Inline wrapper")
        };
        assert_eq!(s.ref_path, Some("#/components/schemas/User".to_string()));
        assert_eq!(s.nullable, Some(true));
        assert_eq!(s.schema_type, None);
    }

    #[test]
    fn value_type_generic_arguments_substitute_up_to_the_next_key() {
        // The `,` inside `HashMap<String, T>` is nested; the one after it ends the type.
        let defs = HashMap::from([(
            "Paged",
            "pub struct Paged<T> { #[schema(value_type = HashMap<String, T>, any)] pub page: String }",
        )]);
        let ty: Type = syn::parse_str("Paged<u64>").unwrap();
        let (_, item) = struct_definition_keyed(&ty, &defs).unwrap();
        let field = item.fields.iter().next().unwrap();
        let value_type = extract_schema_constraints(&field.attrs)
            .value_type
            .unwrap()
            .0;
        assert_eq!(
            quote::quote!(#value_type).to_string(),
            quote::quote!(HashMap<String, u64>).to_string()
        );
    }

    #[test]
    fn value_type_arrow_inside_generic_arguments_does_not_close_the_type() {
        // The `>` of `->` is not an angle bracket: the `,` after `fn() -> u8` is
        // still nested, so `T` is reached and substituted.
        let defs = HashMap::from([(
            "Paged",
            "pub struct Paged<T> { #[schema(value_type = HashMap<fn() -> u8, T>, any)] pub page: String }",
        )]);
        let ty: Type = syn::parse_str("Paged<u64>").unwrap();
        let (_, item) = struct_definition_keyed(&ty, &defs).unwrap();
        let field = item.fields.iter().next().unwrap();
        let value_type = extract_schema_constraints(&field.attrs)
            .value_type
            .unwrap()
            .0;
        assert_eq!(
            quote::quote!(#value_type).to_string(),
            quote::quote!(HashMap<fn() -> u8, u64>).to_string()
        );
    }

    /// R89-P0-L1: the nested definition is read from the documented type
    /// through `Option` and the transparent pointers; a generic instance and a
    /// type that is no path name none.
    #[rstest]
    #[case::plain("Inner", true)]
    #[case::option_box("Option<Box<Inner>>", true)]
    #[case::cow_lifetime_first("Cow<'static, Inner>", true)]
    #[case::generic_instance("Page<Inner>", false)]
    #[case::reference("&Inner", false)]
    #[case::unknown("Missing", false)]
    fn nested_struct_definition_reads_the_documented_type(#[case] src: &str, #[case] found: bool) {
        let definitions = HashMap::from([("Inner", "struct Inner { a: u8 }")]);
        let ty: Type = syn::parse_str(src).unwrap();
        let item = nested_struct_definition(&ty, &definitions);
        assert_eq!(
            item.map(|item| item.ident.to_string()),
            found.then(|| "Inner".to_string())
        );
    }
}
