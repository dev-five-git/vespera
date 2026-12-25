//! Looking through the invisible wrappers a type can carry without changing
//! its meaning: `Type::Group` (a `$t:ty` fragment of a `macro_rules!`
//! expansion) and `Type::Paren` (`(T)`).
//!
//! Only these two are peeled. `Box` / `Arc` / `Rc` are real wrappers that
//! the callers classify on their own terms.
//!
//! The values of attribute and macro arguments come in such groups too
//! (`#[schema(minimum = $n)]`): whoever reads one as an expression or a type
//! takes it from [`parse_value`], [`parse_values`] or [`parse_type`]. (syn
//! reads a `LitStr`, `LitInt`, `LitBool`, `Ident` or `Path` through a group.)

use syn::{Expr, ReturnType, Type, parse::ParseStream};

use crate::tree_walk::{NodeMut, Rewriter, walk_mut};

/// Removes the group a `macro_rules!` hands a `$x:expr`, `$x:literal`,
/// `$x:path` or `$x:ty` on in: around `value`, around the operand of its `-`,
/// and around the elements of its arrays and tuples. Parentheses stay: whether
/// a value may stand in some is for its reader to say.
fn remove_groups(value: &mut Expr) {
    while let Expr::Group(group) = value {
        *value = std::mem::replace(&mut *group.expr, Expr::PLACEHOLDER);
    }
    match value {
        Expr::Unary(unary) => remove_groups(&mut unary.expr),
        Expr::Array(array) => array.elems.iter_mut().for_each(remove_groups),
        Expr::Tuple(tuple) => tuple.elems.iter_mut().for_each(remove_groups),
        _ => {}
    }
}

/// The value `input` goes on with, as if it were written by hand: without the
/// invisible groups of a macro's fragments.
pub fn parse_value(input: ParseStream) -> syn::Result<Expr> {
    let mut value = input.parse()?;
    remove_groups(&mut value);
    Ok(value)
}

/// The `[..]` `input` goes on with, its elements as [`parse_value`] reads them.
pub fn parse_values(input: ParseStream) -> syn::Result<syn::ExprArray> {
    let mut values: syn::ExprArray = input.parse()?;
    values.elems.iter_mut().for_each(remove_groups);
    Ok(values)
}

/// The type `input` goes on with, without the invisible group of a `$t:ty` around it.
pub fn parse_type(input: ParseStream) -> syn::Result<Type> {
    let mut ty = input.parse()?;
    while let Type::Group(group) = ty {
        ty = *group.elem;
    }
    Ok(ty)
}

/// `ty` with every [`Type::Group`] / [`Type::Paren`] wrapper removed.
pub fn strip_type_groups(mut ty: &Type) -> &Type {
    while let Type::Group(syn::TypeGroup { elem, .. }) | Type::Paren(syn::TypeParen { elem, .. }) =
        ty
    {
        ty = elem.as_ref();
    }
    ty
}

/// `expr` with the [`syn::Expr::Group`] / [`syn::Expr::Paren`] wrappers
/// removed: an array length written as a `$n:expr` fragment or `(4)`.
pub(super) fn strip_expr_groups(mut expr: &syn::Expr) -> &syn::Expr {
    while let syn::Expr::Group(syn::ExprGroup { expr: inner, .. })
    | syn::Expr::Paren(syn::ExprParen { expr: inner, .. }) = expr
    {
        expr = inner.as_ref();
    }
    expr
}

/// `ty` with the [`Type::Group`] / [`Type::Paren`] wrappers removed at every
/// depth (`Result<$t, E>` with `$t` a group is `Result<T, E>`): the shape a
/// parser classifies by, whatever macro_rules fragment or parentheses wrote it.
struct Ungroup;

impl Rewriter for Ungroup {
    fn rewrite(&mut self, mut node: NodeMut<'_>) {
        if let NodeMut::Type(ty) = &mut node {
            while let Type::Group(syn::TypeGroup { elem, .. })
            | Type::Paren(syn::TypeParen { elem, .. }) = &**ty
            {
                **ty = elem.as_ref().clone();
            }
        }
        walk_mut(self, node);
    }
}

/// The return type with [`Ungroup`] applied (a copy; the input is untouched).
pub(super) fn ungroup_return(return_type: &ReturnType) -> ReturnType {
    let mut out = return_type.clone();
    Ungroup.rewrite(NodeMut::ReturnType(&mut out));
    out
}

/// The `T` of an `Option<T>` written through groups (`ty` itself, groups
/// removed, when it is no `Option`): the optional field's or argument's type as
/// a parser reads it.
pub(super) fn unwrap_option(ty: &Type) -> &Type {
    let ty = strip_type_groups(ty);
    crate::schema_macro::type_utils::option_inner(ty).map_or(ty, strip_type_groups)
}

#[cfg(test)]
pub mod test_support {
    use proc_macro2::{Delimiter, Group, TokenStream, TokenTree};

    /// `tokens` as a `macro_rules!` writes them that is given the literals in
    /// them as fragments: each in an invisible group. The sign of a negative one
    /// is in the group too when it is part of the fragment (`signed`).
    pub fn literals_in_groups(tokens: TokenStream, signed: bool) -> TokenStream {
        let mut out = Vec::new();
        let mut tokens = tokens.into_iter().peekable();
        while let Some(token) = tokens.next() {
            let mut fragment = vec![token.clone()];
            let is_literal = match &token {
                TokenTree::Group(group) => {
                    let content = literals_in_groups(group.stream(), signed);
                    fragment = vec![Group::new(group.delimiter(), content).into()];
                    false
                }
                TokenTree::Literal(_) => true,
                TokenTree::Ident(ident) => ident == "true" || ident == "false",
                TokenTree::Punct(punct) => {
                    let sign = signed && punct.as_char() == '-';
                    fragment.extend(tokens.next_if(|_| sign));
                    sign
                }
            };
            if is_literal {
                out.push(in_group(fragment.into_iter().collect()));
            } else {
                out.extend(fragment);
            }
        }
        out.into_iter().collect()
    }

    /// The fragment `tokens` of a macro.
    pub fn in_group(tokens: TokenStream) -> TokenTree {
        Group::new(Delimiter::None, tokens).into()
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use syn::Type;

    use super::{
        parse_type, parse_value, parse_values, strip_expr_groups, strip_type_groups,
        test_support::{in_group, literals_in_groups},
        unwrap_option,
    };

    /// The kinds of the expressions a value is made of.
    fn shape(value: &syn::Expr) -> String {
        match value {
            syn::Expr::Lit(_) => "lit".to_owned(),
            syn::Expr::Path(_) => "path".to_owned(),
            syn::Expr::Unary(inner) => format!("-{}", shape(&inner.expr)),
            syn::Expr::Array(array) => shapes(&array.elems),
            syn::Expr::Tuple(tuple) => format!("tuple{}", shapes(&tuple.elems)),
            _ => "group".to_owned(),
        }
    }

    fn shapes<'a>(values: impl IntoIterator<Item = &'a syn::Expr>) -> String {
        let shapes: Vec<_> = values.into_iter().map(shape).collect();
        format!("[{}]", shapes.join(" "))
    }

    /// A value holds none of the groups of a macro's fragments.
    #[rstest]
    #[case::literal("5", "lit")]
    #[case::negative("-5", "-lit")]
    #[case::array(r#"["a", -1, x]"#, "[lit -lit path]")]
    #[case::tuple(r#"("a", ["b", ("c", 1)])"#, "tuple[lit [lit tuple[lit lit]]]")]
    fn a_value_is_read_without_groups(#[case] written: &str, #[case] expected: &str) {
        use syn::parse::Parser;

        let written: proc_macro2::TokenStream = written.parse().unwrap();
        let grouped = [false, true].map(|signed| literals_in_groups(written.clone(), signed));
        let nested = in_group(in_group(written.clone()).into());
        for tokens in grouped.into_iter().chain([written, nested.into()]) {
            let value = parse_value.parse2(tokens.clone()).unwrap();
            assert_eq!(shape(&value), expected, "{tokens:?}");
            if matches!(value, syn::Expr::Array(_)) {
                let values = parse_values.parse2(tokens).unwrap();
                assert_eq!(shapes(&values.elems), expected);
            }
        }
    }

    /// A `$t:ty` is the type in it, and a `$p:path` the start of a longer one.
    #[test]
    fn a_type_is_read_without_the_group_around_it() {
        use syn::parse::Parser;

        let read = |tokens| {
            let ty = parse_type.parse2(tokens).unwrap();
            assert!(!matches!(ty, Type::Group(_)));
            quote::quote!(#ty).to_string()
        };
        let list = in_group(quote::quote!(Vec<u8>));
        assert_eq!(read(list.clone().into()), "Vec < u8 >");
        assert_eq!(read(in_group(list.into()).into()), "Vec < u8 >");
        let module = in_group(quote::quote!(crate::models));
        assert_eq!(
            read(quote::quote!(#module::User)),
            "crate :: models :: User"
        );
    }

    #[rstest]
    #[case::plain("Option<String>", "Option < String >")]
    #[case::paren("(Option<String>)", "Option < String >")]
    #[case::nested("((u8))", "u8")]
    fn strips_parens_and_groups(#[case] written: &str, #[case] expected: &str) {
        let ty: Type = syn::parse_str(written).unwrap();
        let stripped = strip_type_groups(&ty);
        assert_eq!(quote::quote!(#stripped).to_string(), expected);
    }

    #[rstest]
    #[case::plain("4", "4")]
    #[case::paren("(4)", "4")]
    #[case::nested("((N))", "N")]
    fn strips_expr_parens_and_groups(#[case] written: &str, #[case] expected: &str) {
        let expr: syn::Expr = syn::parse_str(written).unwrap();
        let stripped = strip_expr_groups(&expr);
        assert_eq!(quote::quote!(#stripped).to_string(), expected);
    }

    #[test]
    fn strips_an_expr_group_wrapper() {
        let inner: syn::Expr = syn::parse_str("N").unwrap();
        let grouped = syn::Expr::Group(syn::ExprGroup {
            attrs: Vec::new(),
            group_token: syn::token::Group::default(),
            expr: Box::new(inner),
        });
        let stripped = strip_expr_groups(&grouped);
        assert_eq!(quote::quote!(#stripped).to_string(), "N");
    }

    #[test]
    fn strips_a_group_wrapper() {
        let inner: Type = syn::parse_str("Option<String>").unwrap();
        let grouped = Type::Group(syn::TypeGroup {
            attrs: Vec::new(),
            group_token: syn::token::Group::default(),
            elem: Box::new(inner),
        });
        let stripped = strip_type_groups(&grouped);
        assert_eq!(quote::quote!(#stripped).to_string(), "Option < String >");
    }

    #[rstest]
    #[case::option("Option<(u8, u16)>", "(u8 , u16)")]
    #[case::option_in_paren("(Option<String>)", "String")]
    #[case::not_an_option("Vec<u8>", "Vec < u8 >")]
    fn unwraps_an_option_through_groups(#[case] written: &str, #[case] expected: &str) {
        let ty: Type = syn::parse_str(written).unwrap();
        let inner = unwrap_option(&ty);
        assert_eq!(quote::quote!(#inner).to_string(), expected);
    }

    #[test]
    fn unwraps_an_option_inside_a_group() {
        let inner: Type = syn::parse_str("Option<u8>").unwrap();
        let grouped = Type::Group(syn::TypeGroup {
            attrs: Vec::new(),
            group_token: syn::token::Group::default(),
            elem: Box::new(inner),
        });
        let inner = unwrap_option(&grouped);
        assert_eq!(quote::quote!(#inner).to_string(), "u8");
    }

    /// `Result<Json<T>, String>` where the success type is a `$t:ty` group and
    /// a parenthesised error type, at every depth.
    #[test]
    fn ungroup_return_removes_groups_at_every_depth() {
        let json: Type = syn::parse_str("Json<u8>").unwrap();
        let grouped = Type::Group(syn::TypeGroup {
            attrs: Vec::new(),
            group_token: syn::token::Group::default(),
            elem: Box::new(json),
        });
        let ty: Type = syn::parse_quote!(Result<#grouped, (String)>);
        let written: syn::ReturnType = syn::parse_quote!(-> #ty);
        let ungrouped = super::ungroup_return(&written);
        let syn::ReturnType::Type(_, out) = &ungrouped else {
            panic!("a typed return");
        };
        assert_eq!(
            quote::quote!(#out).to_string(),
            "Result < Json < u8 > , String >"
        );
        // The input keeps its group (the rewrite works on a copy).
        let syn::ReturnType::Type(_, original) = &written else {
            panic!("a typed return");
        };
        let Type::Path(path) = original.as_ref() else {
            panic!("a path type");
        };
        let syn::PathArguments::AngleBracketed(args) =
            &path.path.segments.last().unwrap().arguments
        else {
            panic!("generic arguments");
        };
        assert!(matches!(
            args.args.first(),
            Some(syn::GenericArgument::Type(Type::Group(_)))
        ));
    }
}
