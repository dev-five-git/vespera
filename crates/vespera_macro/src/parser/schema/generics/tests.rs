//! Unit tests of the generic-parameter substitution (sidecar of `generics`;
//! `use super::*` semantics preserved).

use rstest::rstest;

use super::*;

fn tokens(ty: &impl quote::ToTokens) -> String {
    quote::ToTokens::to_token_stream(ty).to_string()
}

/// A projection and an associated-type binding carry the parameter too:
/// `<T as Tr>::Out`, `Source<Item = T>`, and `T::Out` (the parameter's
/// trait qualifies it, see [`parameter_bounds`]).
#[rstest]
#[case::qualified_self("<T as Tr>::Out", "Foo", None, "<Foo as Tr>::Out")]
#[case::assoc_binding("Source<Item = T>", "Foo", None, "Source<Item = Foo>")]
#[case::leading_param("T::Out", "Foo", Some("Tr"), "<Foo as Tr>::Out")]
#[case::leading_param_boxed_concrete(
    "T::Target",
    "Box<Foo>",
    Some("std::ops::Deref"),
    "<Box<Foo> as std::ops::Deref>::Target"
)]
#[case::leading_param_nested_projection(
    "T::Out::Inner",
    "Foo",
    Some("Tr"),
    "<Foo as Tr>::Out::Inner"
)]
// No trait is known: the projection is left as written.
#[case::leading_param_without_trait("T::Out", "Foo", None, "_")]
#[case::unrelated_leading("Other::Out", "Foo", Some("Tr"), "Other::Out")]
// A leading parameter that carries arguments is not a parameter.
#[case::leading_with_arguments("Wrap<u8>::Out", "Foo", Some("Tr"), "Wrap<u8>::Out")]
// Any concrete type can be qualified (`<&Foo as Tr>::Out`).
#[case::leading_reference_concrete("T::Out", "&Foo", Some("Tr"), "<&Foo as Tr>::Out")]
// A binding of the bound pins the projection to its type: `T::Item` with
// `IntoIterator<Item = u8>` is `u8` whatever `T` is.
#[case::leading_param_binding_pins_projection(
    "T::Item",
    "Vec<u8>",
    Some("IntoIterator<Item = u8>"),
    "u8"
)]
// Raw-identifier projections and bindings name the same associated type as
// their plain spellings: `T::r#Item` with `IntoIterator<r#Item = u8>` is `u8`.
#[case::raw_projection_raw_binding("T::r#Item", "Vec<u8>", Some("IntoIterator<r#Item = u8>"), "u8")]
#[case::raw_projection_plain_binding("T::r#Item", "Vec<u8>", Some("IntoIterator<Item = u8>"), "u8")]
#[case::raw_projection_fn_binding(
    "T::r#Output",
    "Foo",
    Some("FnOnce<(u8,), r#Output = u16>"),
    "u16"
)]
// A binding of another associated type does not pin this one, and the
// bound's bindings stay off the qualified trait (E0229 otherwise).
#[case::leading_param_drops_other_binding(
    "T::Item",
    "Vec<u8>",
    Some("IntoIterator<Other = u8>"),
    "<Vec<u8> as IntoIterator>::Item"
)]
// The binding's type is substituted too: `T::Out` with `Out = Wrap<T>` is
// `Wrap<Foo>`.
#[case::leading_param_binding_names_the_parameter(
    "T::Out",
    "Foo",
    Some("Tr<Out = Wrap<T>>"),
    "Wrap<Foo>"
)]
#[case::leading_param_keeps_trait_arguments(
    "T::Out",
    "Foo",
    Some("Tr<u8, Out: Clone>"),
    "<Foo as Tr<u8>>::Out"
)]
fn substitutes_projections_and_bindings(
    #[case] ty: &str,
    #[case] concrete: &str,
    #[case] trait_path: Option<&str>,
    #[case] expected: &str,
) {
    let ty: Type = syn::parse_str(ty).unwrap();
    let concrete: Type = syn::parse_str(concrete).unwrap();
    let bounds: Vec<Vec<syn::Path>> = vec![
        trait_path
            .map(|path| syn::parse_str(path).unwrap())
            .into_iter()
            .collect(),
    ];
    let (substituted, error) = substitute_checked(&ty, &["T".to_string()], &[&concrete], &bounds);
    assert!(error.is_none(), "{error:?}");
    let expected: Type = syn::parse_str(expected).unwrap();
    assert_eq!(tokens(&substituted), tokens(&expected));
}

/// A `Fn(A) -> R` bound declares `Output` as `R`, and a raw `r#Output`
/// projection names that same associated type.
#[test]
fn raw_fn_sugar_output_names_the_return_type() {
    let item: syn::ItemStruct =
        syn::parse_str("struct H<F: Fn(u8) -> u16> { x: F::r#Output }").unwrap();
    let ty: Type = syn::parse_str("F::r#Output").unwrap();
    let concrete: Type = syn::parse_str("Foo").unwrap();
    let (substituted, error) = substitute_checked(
        &ty,
        &["F".to_string()],
        &[&concrete],
        &parameter_bounds(&item.generics),
    );
    assert!(error.is_none(), "{error:?}");
    assert_eq!(tokens(&substituted), "u16");
}

/// A call-site argument of a projection is inserted unchanged, so a name it
/// shares with another parameter of the source (`U` here) is not replaced
/// a second time: `T::Out` with `T` = `Vec<U>` and `U` = `u8` stays
/// `<Vec<U> as Tr>::Out`.
#[test]
fn projection_keeps_call_site_argument_names() {
    let ty: Type = syn::parse_str("T::Out").unwrap();
    let concrete: Type = syn::parse_str("Vec<U>").unwrap();
    let other: Type = syn::parse_str("u8").unwrap();
    let bounds: Vec<Vec<syn::Path>> = vec![vec![syn::parse_str("Tr").unwrap()], vec![]];
    let (substituted, error) = substitute_checked(
        &ty,
        &["T".to_string(), "U".to_string()],
        &[&concrete, &other],
        &bounds,
    );
    assert!(error.is_none(), "{error:?}");
    let expected: Type = syn::parse_str("<Vec<U> as Tr>::Out").unwrap();
    assert_eq!(tokens(&substituted), tokens(&expected));
}

/// A binding (`Tr<Out = u8>`) pins the projection even when another bound is
/// a trait the derive cannot see (`Other`): rustc accepts the struct, so no
/// strict "no bound declares `Out`" error is recorded (R67-P2-1).
#[test]
fn binding_pins_a_projection_beside_an_unknown_bound() {
    let item: syn::ItemStruct =
        syn::parse_str("struct Wrap<T: Tr<Out = u8> + Other> { x: T::Out }").unwrap();
    let ty: Type = syn::parse_str("T::Out").unwrap();
    let concrete: Type = syn::parse_str("Foo").unwrap();
    let (substituted, error) = substitute_checked(
        &ty,
        &["T".to_string()],
        &[&concrete],
        &parameter_bounds(&item.generics),
    );
    assert!(error.is_none(), "{error:?}");
    assert_eq!(tokens(&substituted), "u8");
}

#[test]
fn parameter_bounds_reads_inline_and_where_bounds() {
    // A lifetime bound before the trait, a `?Sized` bound, and a where
    // predicate on a non-parameter type are skipped.
    let item: syn::ItemStruct = syn::parse_quote! {
        struct S<A: 'static + Iterator, B, C: ?Sized, D>
        where
            B: std::ops::Deref,
            Vec<A>: Clone,
            D: Clone + Send,
        {
            a: A,
        }
    };
    let bounds: Vec<Vec<String>> = parameter_bounds(&item.generics)
        .iter()
        .map(|bounds| bounds.iter().map(tokens).collect())
        .collect();
    assert_eq!(
        bounds,
        vec![
            vec!["Iterator".to_string()],
            vec!["std :: ops :: Deref".to_string()],
            vec![],
            vec!["Clone".to_string(), "Send".to_string()],
        ]
    );
}

#[test]
fn parameter_bounds_keeps_every_trait_bound() {
    let item: syn::ItemStruct = syn::parse_quote! {
        struct S<T: 'static + Clone + Deref + ?Sized> where T: Iterator { a: T }
    };
    let bounds: Vec<Vec<String>> = parameter_bounds(&item.generics)
        .iter()
        .map(|bounds| bounds.iter().map(tokens).collect())
        .collect();
    assert_eq!(
        bounds,
        vec![vec![
            "Clone".to_string(),
            "Deref".to_string(),
            "Iterator".to_string(),
        ]]
    );
}

/// A projection with several bounds on its parameter is qualified by the
/// one bound declaring it (`T::Target` by `Deref` next to `Clone`, `T::Item`
/// by `Iterator` from a `where` clause).
#[rstest]
#[case::deref_next_to_clone(
    "struct Wrap<T: Clone + Deref> { x: T::Target }",
    "T::Target",
    "Box<Foo>",
    "<Box<Foo> as Deref>::Target"
)]
#[case::iterator_from_where_clause(
    "struct Wrap<T: Clone> where T: Iterator { x: T::Item }",
    "T::Item",
    "Vec<u8>",
    "<Vec<u8> as Iterator>::Item"
)]
#[case::second_bound_declares(
    "struct Wrap<T: Clone + Iterator + Send> { x: T::Item }",
    "T::Item",
    "Vec<u8>",
    "<Vec<u8> as Iterator>::Item"
)]
// Two subtraits of `Iterator` name the one `Item` (rustc accepts it), which
// they do not name themselves (`<T as DoubleEndedIterator>::Item` is E0576):
// the root trait does. A single subtrait is qualified by its root too.
#[case::iterator_subtraits_share_one_item(
    "struct Wrap<T: DoubleEndedIterator + ExactSizeIterator> { x: T::Item }",
    "T::Item",
    "Vec<u8>",
    "<Vec<u8> as ::core::iter::Iterator>::Item"
)]
#[case::single_subtrait_is_qualified_by_its_root(
    "struct Wrap<T: FusedIterator> { x: T::Item }",
    "T::Item",
    "Vec<u8>",
    "<Vec<u8> as ::core::iter::Iterator>::Item"
)]
#[case::iterator_with_its_subtrait(
    "struct Wrap<T: Iterator + FusedIterator> { x: T::Item }",
    "T::Item",
    "Vec<u8>",
    "<Vec<u8> as Iterator>::Item"
)]
// No bound is in the std table: the one bound that is not a std marker is
// the trait the projection names (a user trait with `type Out`).
#[case::std_marker_then_user_trait(
    "struct Wrap<T: Clone + Tr> { x: T::Out }",
    "T::Out",
    "Foo",
    "<Foo as Tr>::Out"
)]
#[case::user_trait_then_std_marker(
    "struct Wrap<T: Tr + Send> { x: T::Out }",
    "T::Out",
    "Foo",
    "<Foo as Tr>::Out"
)]
// A supertrait of another declaring bound is not a second candidate: the
// projection comes from the subtrait (`DerefMut: Deref`, both `Target`).
// `DerefMut` declares no `Target` itself (its supertrait `Deref` does), so the
// qualified form is `Deref`'s: `<Foo as DerefMut>::Target` is E0576.
#[case::subtrait_bound_wins_over_its_supertrait(
    "struct Wrap<T: Deref + DerefMut> { x: T::Target }",
    "T::Target",
    "Foo",
    "<Foo as ::core::ops::Deref>::Target"
)]
#[case::deref_mut_bound_qualifies_by_deref(
    "struct Wrap<T: DerefMut> { x: T::Target }",
    "T::Target",
    "Foo",
    "<Foo as ::core::ops::Deref>::Target"
)]
// A binding written on a subtrait pins the `Item` its root declares, even
// though the projection is qualified by that root (`::core::iter::Iterator`).
#[case::subtrait_binding_pins_the_shared_item(
    "struct Wrap<T: DoubleEndedIterator<Item = u8>> { x: T::Item }",
    "T::Item",
    "Vec<u8>",
    "u8"
)]
#[case::second_subtrait_binding_pins_the_shared_item(
    "struct Wrap<T: ExactSizeIterator<Item = u8> + DoubleEndedIterator> { x: T::Item }",
    "T::Item",
    "Vec<u8>",
    "u8"
)]
#[case::fused_subtrait_binding_pins_the_shared_item(
    "struct Wrap<T: FusedIterator<Item = u8>> { x: T::Item }",
    "T::Item",
    "Vec<u8>",
    "u8"
)]
fn projection_is_qualified_by_the_bound_declaring_it(
    #[case] src: &str,
    #[case] projection: &str,
    #[case] concrete: &str,
    #[case] expected: &str,
) {
    let item: syn::ItemStruct = syn::parse_str(src).unwrap();
    let ty: Type = syn::parse_str(projection).unwrap();
    let concrete: Type = syn::parse_str(concrete).unwrap();
    let (substituted, error) = substitute_checked(
        &ty,
        &["T".to_string()],
        &[&concrete],
        &parameter_bounds(&item.generics),
    );
    assert!(error.is_none(), "{error:?}");
    let expected: Type = syn::parse_str(expected).unwrap();
    assert_eq!(tokens(&substituted), tokens(&expected));
}

/// A projection that no bound declares, or that several bounds could
/// declare, is an error asking for the qualified form, spanned at the
/// projection; the projection itself is not guessed at.
#[rstest]
#[case::no_bound_declares(
    "struct Wrap<T: Clone + Deref> { x: T::Out }",
    "T::Out",
    "no bound of `T` declares `Out`"
)]
#[case::several_declare(
    "struct Wrap<T: Iterator + IntoIterator> { x: T::Item }",
    "T::Item",
    "`T::Item` is ambiguous"
)]
#[case::several_declare_with_std_marker(
    "struct Wrap<T: Clone + Iterator + IntoIterator + Send> { x: T::Item }",
    "T::Item",
    "`T::Item` is ambiguous"
)]
fn ambiguous_projection_asks_for_the_qualified_form(
    #[case] src: &str,
    #[case] projection: &str,
    #[case] problem: &str,
) {
    let item: syn::ItemStruct = syn::parse_str(src).unwrap();
    let ty: Type = syn::parse_str(projection).unwrap();
    let concrete: Type = syn::parse_str("Foo").unwrap();
    let (substituted, error) = substitute_checked(
        &ty,
        &["T".to_string()],
        &[&concrete],
        &parameter_bounds(&item.generics),
    );
    // No trait is chosen: the projection becomes `_`, and the error names
    // the qualified form.
    let name = projection.rsplit("::").next().unwrap();
    let unknown: Type = syn::parse_str("_").unwrap();
    assert_eq!(tokens(&substituted), tokens(&unknown));
    let error = error.expect(projection).to_string();
    assert!(
        error.contains(problem) && error.contains(&format!("<T as Trait>::{name}")),
        "{error}"
    );
}

/// Several bounds outside the std table, none known to declare the projection,
/// may declare it through their own supertraits. The derive (which cannot see
/// those) does not refuse it: the projection is `_` with no error there, and
/// rustc, which knows the traits, judges the source itself. `schema!` /
/// `schema_type!` still refuse it: the generated code must name the trait.
#[rstest]
#[case::two_user_traits("struct Wrap<T: Tr + Other> { x: T::Out }", "T::Out")]
// `Sub` is a std operator trait name in the table, so a user trait is `Child`.
#[case::subtrait_of_user_trait("struct Wrap<T: Base + Child> { x: T::Out }", "T::Out")]
#[case::std_looking_non_table_traits(
    "struct Wrap<T: ToString + AsRef<str> + Tr> { x: T::Out }",
    "T::Out"
)]
#[case::std_marker_and_two_user_traits("struct Wrap<T: Clone + Tr1 + Tr2> { x: T::Out }", "T::Out")]
fn unknown_bounds_may_declare_the_projection_silently(#[case] src: &str, #[case] projection: &str) {
    let item: syn::ItemStruct = syn::parse_str(src).unwrap();
    let ty: Type = syn::parse_str(projection).unwrap();
    let concrete: Type = syn::parse_str("Foo").unwrap();
    let names = ["T".to_string()];
    let bounds = parameter_bounds(&item.generics);
    let error = declared_projection_error(&ty, &names, &[&concrete], &bounds);
    assert!(error.is_none(), "{error:?}");
    let (substituted, strict) = substitute_checked(&ty, &names, &[&concrete], &bounds);
    assert_eq!(tokens(&substituted), "_");
    let strict = strict
        .expect("schema! refuses an unknown declarer")
        .to_string();
    assert!(
        strict.contains("no bound of `T` declares `Out`") && strict.contains("<T as Trait>::Out"),
        "{strict}"
    );
}

/// A definition without type parameters projects nothing: `T::Out` is an
/// ordinary path there, never an error (the early return agrees with the walk).
#[test]
fn no_parameters_declare_no_projection() {
    let ty: Type = syn::parse_str("T::Out").unwrap();
    assert!(declared_projection_error(&ty, &[], &[], &[]).is_none());
    assert!(substitute_checked(&ty, &[], &[], &[]).1.is_none());
}

#[rstest]
#[case("$invalid", "String")]
fn verbatim_type_passes_through_unchanged(#[case] invalid: &str, #[case] concrete_src: &str) {
    use std::str::FromStr;

    use proc_macro2::TokenStream;

    let ty = Type::Verbatim(TokenStream::from_str(invalid).unwrap());
    let concrete: Type = syn::parse_str(concrete_src).unwrap();
    let substituted = substitute_type(&ty, &[String::from("T")], &[&concrete]);
    assert_eq!(substituted, ty);
}

#[rstest]
// Direct generic param substitution
#[case("T", &["T"], &["String"], "String")]
// Vec<T> substitution
#[case("Vec<T>", &["T"], &["String"], "Vec < String >")]
// Option<T> substitution
#[case("Option<T>", &["T"], &["i32"], "Option < i32 >")]
// Nested: Vec<Option<T>>
#[case("Vec<Option<T>>", &["T"], &["String"], "Vec < Option < String > >")]
// Deeply nested: Option<Vec<Option<T>>>
#[case("Option<Vec<Option<T>>>", &["T"], &["bool"], "Option < Vec < Option < bool > > >")]
// Multiple generic params
#[case("HashMap<K, V>", &["K", "V"], &["String", "i32"], "HashMap < String , i32 >")]
// Generic param not in list (unchanged)
#[case("Vec<U>", &["T"], &["String"], "Vec < U >")]
// Non-generic type (unchanged)
#[case("String", &["T"], &["i32"], "String")]
// Reference type: &T
#[case("&T", &["T"], &["String"], "& String")]
// Mutable reference: &mut T
#[case("&mut T", &["T"], &["i32"], "& mut i32")]
// Slice type: [T]
#[case("[T]", &["T"], &["String"], "[String]")]
// Array type: [T; 5]
#[case("[T; 5]", &["T"], &["u8"], "[u8 ; 5]")]
// Tuple type: (T, U)
#[case("(T, U)", &["T", "U"], &["String", "i32"], "(String , i32)")]
// Complex nested tuple
#[case("(Vec<T>, Option<U>)", &["T", "U"], &["String", "bool"], "(Vec < String > , Option < bool >)")]
// Parenthesized: (T) and Vec<(T)>
#[case("(T)", &["T"], &["String"], "(String)")]
#[case("Vec<(T)>", &["T"], &["String"], "Vec < (String) >")]
// Reference to Vec<T>
#[case("&Vec<T>", &["T"], &["String"], "& Vec < String >")]
// Multi-segment path (no substitution for crate::Type)
#[case("std::vec::Vec<T>", &["T"], &["String"], "std :: vec :: Vec < String >")]
// Raw pointer: *const T
#[case("*const T", &["T"], &["String"], "* const String")]
// Bare function pointer: fn(T) -> U, and a `PhantomData` of one
#[case("fn(T) -> U", &["T", "U"], &["String", "i32"], "fn (String) -> i32")]
#[case("PhantomData<fn() -> T>", &["T"], &["String"], "PhantomData < fn () -> String >")]
#[case("fn(T)", &["T"], &["String"], "fn (String)")]
// A lifetime bound of a trait object is kept as written
#[case("Box<dyn Iterator<Item = T> + 'static>", &["T"], &["String"], "Box < dyn Iterator < Item = String > + 'static >")]
// Trait object and `impl Trait`: the bounds' arguments
#[case("Box<dyn Iterator<Item = T>>", &["T"], &["String"], "Box < dyn Iterator < Item = String > >")]
#[case("impl Iterator<Item = T>", &["T"], &["String"], "impl Iterator < Item = String >")]
// An associated-type bound (`Item: Into<T>`) of a trait object's argument
#[case("Box<dyn Source<Item: Into<T>>>", &["T"], &["u8"], "Box < dyn Source < Item : Into < u8 > > >")]
fn test_substitute_type_comprehensive(
    #[case] input: &str,
    #[case] params: &[&str],
    #[case] concrete: &[&str],
    #[case] expected: &str,
) {
    let ty: Type = syn::parse_str(input).unwrap();
    let generic_params: Vec<String> = params
        .iter()
        .map(std::string::ToString::to_string)
        .collect();
    let concrete_types: Vec<Type> = concrete
        .iter()
        .map(|s| syn::parse_str(s).unwrap())
        .collect();
    let concrete_refs: Vec<&Type> = concrete_types.iter().collect();

    let result = substitute_type(&ty, &generic_params, &concrete_refs);
    let result_str = quote::quote!(#result).to_string();

    assert_eq!(result_str, expected, "Input: {input}");
}

/// A macro-expanded `$ty` reaches the walker as an invisible group.
#[test]
fn substitutes_inside_invisible_group() {
    let ty = Type::Group(syn::TypeGroup {
        attrs: Vec::new(),
        group_token: syn::token::Group::default(),
        elem: Box::new(syn::parse_str("Vec<T>").unwrap()),
    });
    let concrete: Type = syn::parse_str("String").unwrap();
    let Type::Group(result) = substitute_type(&ty, &[String::from("T")], &[&concrete]) else {
        panic!("group preserved");
    };
    let elem = &result.elem;
    assert_eq!(quote::quote!(#elem).to_string(), "Vec < String >");
}

#[test]
fn test_substitute_type_empty_path_segments() {
    // Create a TypePath with empty segments
    let ty = Type::Path(syn::TypePath {
        attrs: Vec::new(),
        qself: None,
        path: syn::Path {
            leading_colon: None,
            segments: syn::punctuated::Punctuated::new(),
        },
    });
    let concrete: Type = syn::parse_str("String").unwrap();
    let result = substitute_type(&ty, &[String::from("T")], &[&concrete]);
    // Should return the original type unchanged
    assert_eq!(result, ty);
}

#[test]
fn matching_parameter_without_concrete_type_is_preserved() {
    let ty: Type = syn::parse_str("T").unwrap();
    let result = substitute_type(&ty, &[String::from("T")], &[]);

    assert_eq!(result, ty);
}

#[test]
fn test_substitute_type_with_lifetime_generic_argument() {
    // Test type with lifetime: Cow<'static, T>
    // The lifetime argument should be preserved while T is substituted
    let ty: Type = syn::parse_str("std::borrow::Cow<'static, T>").unwrap();
    let concrete: Type = syn::parse_str("String").unwrap();
    let result = substitute_type(&ty, &[String::from("T")], &[&concrete]);
    let result_str = quote::quote!(#result).to_string();
    // Lifetime 'static should be preserved, T should be substituted
    assert_eq!(result_str, "std :: borrow :: Cow < 'static , String >");
}

#[test]
fn test_substitute_type_parenthesized_args() {
    // A bare `fn(T) -> U` pointer: both its parameters and its return type
    // are substituted.
    let ty: Type = syn::parse_str("fn(T) -> U").unwrap();
    let concrete_t: Type = syn::parse_str("String").unwrap();
    let concrete_u: Type = syn::parse_str("i32").unwrap();
    let result = substitute_type(
        &ty,
        &[String::from("T"), String::from("U")],
        &[&concrete_t, &concrete_u],
    );
    assert_eq!(tokens(&result), "fn (String) -> i32");
}

#[test]
fn test_substitute_type_path_without_angle_brackets() {
    // A trait object whose bound is `Fn(T) -> U`: the bound's parenthesized
    // arguments are substituted too.
    let ty: Type = syn::parse_str("dyn Fn(T) -> U").unwrap();
    let concrete_t: Type = syn::parse_str("String").unwrap();
    let concrete_u: Type = syn::parse_str("i32").unwrap();
    let result = substitute_type(
        &ty,
        &[String::from("T"), String::from("U")],
        &[&concrete_t, &concrete_u],
    );
    assert_eq!(tokens(&result), "dyn Fn (String) -> i32");
}

#[test]
fn test_substitute_type_path_with_parenthesized_arguments() {
    // A `Type::Path` whose segment carries `PathArguments::Parenthesized`
    // (`Fn(T) -> U`): its inputs and output are walked.
    let bound: syn::TraitBound = syn::parse_str("Fn(T) -> U").unwrap();
    assert!(matches!(
        bound.path.segments[0].arguments,
        syn::PathArguments::Parenthesized(_)
    ));
    let mut ty: Type = syn::parse_str("Placeholder").unwrap();
    if let Type::Path(path) = &mut ty {
        path.path = bound.path;
    }
    let concrete_t: Type = syn::parse_str("String").unwrap();
    let result = substitute_type(&ty, &[String::from("T")], &[&concrete_t]);
    assert_eq!(tokens(&result), "Fn (String) -> U");
}

/// A projection of a parameter bounded by a parenthesized `Fn`-family trait:
/// `F::Output` is the return type the bound pins (`()` without one), and any
/// other projection is qualified by the trait written with angle brackets
/// (`Fn(A, B)` as `Fn<(A, B)>`, `Fn(A)` as `Fn<(A,)>`), never with the sugar.
#[rstest]
#[case::fn_output_is_the_return_type(
    "struct H<F: Fn(u8) -> u32> { x: F::Output }",
    "F::Output",
    "fn(u8) -> u32",
    "u32"
)]
#[case::fn_output_without_return_is_unit(
    "struct H<F: FnMut(u8)> { x: F::Output }",
    "F::Output",
    "fn(u8)",
    "()"
)]
#[case::fn_sugar_single_input_is_a_one_tuple(
    "struct H<F: FnOnce(u8)> { x: F::Other }",
    "F::Other",
    "Foo",
    "<Foo as FnOnce<(u8,)>>::Other"
)]
#[case::fn_sugar_no_input_is_unit(
    "struct H<F: Fn() -> u8> { x: F::Other }",
    "F::Other",
    "Foo",
    "<Foo as Fn<()>>::Other"
)]
#[case::fn_sugar_several_inputs_are_a_tuple(
    "struct H<F: Fn(u8, bool) -> u8> { x: F::Other }",
    "F::Other",
    "Foo",
    "<Foo as Fn<(u8, bool)>>::Other"
)]
fn fn_sugar_bound_projections(
    #[case] src: &str,
    #[case] projection: &str,
    #[case] concrete: &str,
    #[case] expected: &str,
) {
    let item: syn::ItemStruct = syn::parse_str(src).unwrap();
    let ty: Type = syn::parse_str(projection).unwrap();
    let concrete: Type = syn::parse_str(concrete).unwrap();
    let (substituted, error) = substitute_checked(
        &ty,
        &["F".to_string()],
        &[&concrete],
        &parameter_bounds(&item.generics),
    );
    assert!(error.is_none(), "{error:?}");
    let expected: Type = syn::parse_str(expected).unwrap();
    assert_eq!(tokens(&substituted), tokens(&expected));
}

/// A binding that leads back to the projection it pins (`T: Iterator<Item =
/// T::Item>`, also when wrapped) has no finite type: it is an error and reads
/// as `_`, instead of recursing until the stack overflows.
#[rstest]
#[case::binding_is_the_projection("T::Item", "Iterator<Item = T::Item>", "_")]
#[case::binding_wraps_the_projection("T::Item", "Iterator<Item = Vec<T::Item>>", "Vec<_>")]
fn self_referential_binding_is_an_error_not_a_recursion(
    #[case] projection: &str,
    #[case] bound: &str,
    #[case] expected: &str,
) {
    let item: syn::ItemStruct =
        syn::parse_str(&format!("struct Wrap<T: {bound}> {{ x: T::Item }}")).unwrap();
    let ty: Type = syn::parse_str(projection).unwrap();
    let concrete: Type = syn::parse_str("Vec<u8>").unwrap();
    let (substituted, error) = substitute_checked(
        &ty,
        &["T".to_string()],
        &[&concrete],
        &parameter_bounds(&item.generics),
    );
    let expected: Type = syn::parse_str(expected).unwrap();
    assert_eq!(tokens(&substituted), tokens(&expected));
    let error = error.expect("a cycle must be reported").to_string();
    assert!(error.contains("bound to itself"), "{error}");
}
