//! Shapes a `macro_rules!` expansion or a parenthesis writes around a type or
//! an array length: the `$t:ty` / `$n:expr` fragments arrive as invisible
//! `Type::Group` / `Expr::Group` wrappers and must map like the bare form
//! (sidecar of `conversion`; `use super::*` semantics preserved).

use super::*;

/// `NonZero<$t>` with `$t` a `Type::Group` around `u8`, the way a
/// `macro_rules!` fragment expands.
fn non_zero_of_grouped(inner: &str) -> Type {
    let mut ty: Type = syn::parse_str(&format!("NonZero<{inner}>")).unwrap();
    let Type::Path(path) = &mut ty else {
        panic!("a path type");
    };
    let syn::PathArguments::AngleBracketed(args) =
        &mut path.path.segments.last_mut().unwrap().arguments
    else {
        panic!("generic arguments");
    };
    let Some(syn::GenericArgument::Type(arg)) = args.args.first_mut() else {
        panic!("a type argument");
    };
    let elem = arg.clone();
    *arg = Type::Group(syn::TypeGroup {
        attrs: Vec::new(),
        group_token: syn::token::Group::default(),
        elem: Box::new(elem),
    });
    ty
}

fn empty_known() -> HashSet<String> {
    HashSet::new()
}

fn empty_struct_definitions() -> HashMap<String, String> {
    HashMap::new()
}

fn inline_schema(ty: &Type) -> Schema {
    let SchemaRef::Inline(schema) =
        parse_type_to_schema_ref(ty, &empty_known(), &empty_struct_definitions())
    else {
        panic!("an inline schema");
    };
    *schema
}

/// `NonZero<$t>` with `$t = u8` as a group, or parenthesised: the unsigned
/// width still carries `minimum: 1`, exactly as `NonZero<u8>` does.
#[rstest::rstest]
#[case::group_u8(non_zero_of_grouped("u8"))]
#[case::paren_u8(syn::parse_str("NonZero<(u8)>").unwrap())]
fn non_zero_through_groups_keeps_minimum_one(#[case] ty: Type) {
    let schema = inline_schema(&ty);
    assert_eq!(schema.minimum, Some(1.0));
    assert_eq!(schema.schema_type, Some(SchemaType::Integer));
}

/// `[u8; $n]` with `$n` an `expr` fragment (an `Expr::Group`) or `(4)` pins
/// the same `minItems` / `maxItems` as the literal length.
#[rstest::rstest]
#[case::group_literal("4")]
#[case::paren_literal("(4)")]
fn array_length_through_expr_groups_is_pinned(#[case] written: &str) {
    let len: syn::Expr = syn::parse_str(written).unwrap();
    let grouped = syn::Expr::Group(syn::ExprGroup {
        attrs: Vec::new(),
        group_token: syn::token::Group::default(),
        expr: Box::new(len),
    });
    let ty: Type = syn::parse_quote!([u8; #grouped]);
    let schema = inline_schema(&ty);
    assert_eq!(schema.min_items, Some(4));
    assert_eq!(schema.max_items, Some(4));
}
