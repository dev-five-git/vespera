//! Generic type resolution and substitution for `OpenAPI` schema generation.
//!
//! This module handles the substitution of generic type parameters with concrete types
//! when generating schemas for generic structs like `Wrapper<T>`.

use crate::gather::Gather as _;
use std::borrow::Cow;
use std::cell::RefCell;

use quote::ToTokens;
use syn::{Type, ext::IdentExt, punctuated::Punctuated};

/// The index of the generic parameter `segment` names: `T` with no arguments.
fn parameter_index(segment: &syn::PathSegment, generic_params: &[String]) -> Option<usize> {
    if !matches!(segment.arguments, syn::PathArguments::None) {
        return None;
    }
    generic_params
        .iter()
        .position(|param| segment.ident.unraw() == *param)
}

/// The type a bound pins the associated type `projection` to: `Entry` for
/// `IntoIterator<Item = Entry>` and `Item`; the return type of `Fn(A) -> R`
/// for `F::Output` (`()` without a return type).
fn assoc_binding(bound: &syn::Path, projection: &syn::Ident) -> Option<Type> {
    match &bound.segments.last()?.arguments {
        syn::PathArguments::AngleBracketed(args) => args.args.iter().find_map(|arg| match arg {
            syn::GenericArgument::AssocType(assoc) if assoc.ident.unraw() == projection.unraw() => {
                Some(assoc.ty.clone())
            }
            _ => None,
        }),
        syn::PathArguments::Parenthesized(sugar) if projection.unraw() == "Output" => {
            Some(match &sugar.output {
                syn::ReturnType::Default => syn::parse_quote!(()),
                syn::ReturnType::Type(_, ty) => (**ty).clone(),
            })
        }
        syn::PathArguments::Parenthesized(_) | syn::PathArguments::None => None,
    }
}

/// The parenthesized sugar of a `Fn`-family bound (`Fn(A, B) -> R`) as the
/// angle-bracketed argument list of the same trait (`Fn<(A, B)>`): one tuple
/// argument, with its trailing comma for a single input.
fn sugar_as_angle_args(sugar: &syn::ParenthesizedGenericArguments) -> syn::PathArguments {
    let mut inputs: Punctuated<Type, syn::token::Comma> =
        sugar.inputs.iter().map(|arg| arg.ty.clone()).collect();
    if inputs.len() == 1 {
        inputs.push_punct(syn::token::Comma::default());
    }
    let tuple = Type::Tuple(syn::TypeTuple {
        attrs: Vec::new(),
        paren_token: syn::token::Paren::default(),
        elems: inputs,
    });
    syn::PathArguments::AngleBracketed(syn::AngleBracketedGenericArguments {
        colon2_token: None,
        lt_token: syn::token::Lt::default(),
        args: std::iter::once(syn::GenericArgument::Type(tuple)).collect(),
        gt_token: syn::token::Gt::default(),
    })
}

/// A segment of a qualified path's trait (`<T as Trait<..>>::Out`) without its
/// associated-type bindings (`Item = u8`, `Item: Bound`): those belong to the
/// bound, and a qualified path rejects them (E0229). A `Fn(A) -> R` segment is
/// written as `Fn<(A,)>` (its return type is a binding of `Output`, not an
/// argument of the trait).
fn without_bindings(segment: &syn::PathSegment) -> syn::PathSegment {
    let mut segment = segment.clone();
    if let syn::PathArguments::Parenthesized(sugar) = &segment.arguments {
        segment.arguments = sugar_as_angle_args(sugar);
    }
    if let syn::PathArguments::AngleBracketed(args) = &mut segment.arguments {
        args.args = args
            .args
            .iter()
            .filter(|arg| {
                !matches!(
                    arg,
                    syn::GenericArgument::AssocType(_)
                        | syn::GenericArgument::AssocConst(_)
                        | syn::GenericArgument::Constraint(_)
                )
            })
            .cloned()
            .collect();
        if args.args.is_empty() {
            segment.arguments = syn::PathArguments::None;
        }
    }
    segment
}

/// Whether `ty` is the plain path `ident` (a type parameter's name).
fn is_parameter_type(ty: &Type, ident: &syn::Ident) -> bool {
    matches!(ty, Type::Path(type_path) if type_path.qself.is_none()
        && type_path.path.get_ident().is_some_and(|name| name.unraw() == ident.unraw()))
}

/// The trait bounds each type parameter of `generics` carries: every non-`?`
/// trait bound, inline (`T: Clone + Deref`) or in a `where` clause (`where
/// T: Deref`), in that order. One entry per type parameter, in declaration
/// order; empty when it has no trait bound.
///
/// A projection of a parameter (`T::Target`) names its trait through these:
/// the substitution picks the bound that declares the projection and writes it
/// as `<Concrete as Deref>::Target`, the only form that names an associated
/// type of a concrete type.
pub fn parameter_bounds(generics: &syn::Generics) -> Vec<Vec<syn::Path>> {
    generics
        .type_params()
        .map(|param| {
            let clause_bounds = generics
                .where_clause
                .iter()
                .flat_map(|clause| clause.predicates.iter())
                .filter_map(|predicate| match predicate {
                    syn::WherePredicate::Type(predicate)
                        if is_parameter_type(&predicate.bounded_ty, &param.ident) =>
                    {
                        Some(predicate.bounds.iter())
                    }
                    _ => None,
                })
                .flatten();
            param
                .bounds
                .iter()
                .chain(clause_bounds)
                .filter_map(|bound| match bound {
                    syn::TypeParamBound::Trait(trait_bound) if trait_bound.maybe.is_none() => {
                        Some(trait_bound.path.clone())
                    }
                    _ => None,
                })
                .into_list()
        })
        .collect()
}

/// The associated type names of the std traits a projection of a type
/// parameter is looked up in (`T::Target` with `Deref`). Traits not listed here
/// declare no projection this table knows.
const KNOWN_PROJECTIONS: &[(&str, &[&str])] = &[
    ("Deref", &["Target"]),
    ("DerefMut", &["Target"]),
    ("Iterator", &["Item"]),
    ("IntoIterator", &["Item", "IntoIter"]),
    ("Future", &["Output"]),
    ("IntoFuture", &["Output", "IntoFuture"]),
    ("FnOnce", &["Output"]),
    ("FnMut", &["Output"]),
    ("Fn", &["Output"]),
    ("ToOwned", &["Owned"]),
    ("FromStr", &["Err"]),
    ("TryFrom", &["Error"]),
    ("TryInto", &["Error"]),
    ("Index", &["Output"]),
    ("Add", &["Output"]),
    ("Sub", &["Output"]),
    ("Mul", &["Output"]),
    ("Div", &["Output"]),
    ("Rem", &["Output"]),
    ("Neg", &["Output"]),
    ("Not", &["Output"]),
    ("BitAnd", &["Output"]),
    ("BitOr", &["Output"]),
    ("BitXor", &["Output"]),
    ("Shl", &["Output"]),
    ("Shr", &["Output"]),
    // Each reaches `Iterator::Item` (see `PROJECTION_ROOTS`): `I: DoubleEndedIterator
    // + ExactSizeIterator` has one `Item`.
    ("DoubleEndedIterator", &["Item"]),
    ("ExactSizeIterator", &["Item"]),
    ("FusedIterator", &["Item"]),
];

/// The std trait each subtrait of [`KNOWN_PROJECTIONS`] reaches its associated
/// types through (its path segments): two bounds with the same root
/// (`DoubleEndedIterator` and `ExactSizeIterator`, both `Iterator`) name one
/// associated type. A subtrait does not name it (`<T as DoubleEndedIterator>::Item`
/// is E0576), so the qualified form is the root's.
const PROJECTION_ROOTS: &[(&str, &[&str])] = &[
    ("DoubleEndedIterator", &["core", "iter", "Iterator"]),
    ("ExactSizeIterator", &["core", "iter", "Iterator"]),
    ("FusedIterator", &["core", "iter", "Iterator"]),
    // `DerefMut` declares no `Target` itself: its supertrait `Deref` does.
    ("DerefMut", &["core", "ops", "Deref"]),
];

/// The root trait path of a subtrait in [`PROJECTION_ROOTS`] (`::core::iter::Iterator`).
fn root_path(segments: &[&str]) -> syn::Path {
    syn::Path {
        leading_colon: Some(syn::token::PathSep::default()),
        segments: segments
            .iter()
            .map(|segment| {
                syn::PathSegment::from(syn::Ident::new(segment, proc_macro2::Span::call_site()))
            })
            .collect(),
    }
}

/// The root trait's segments of `bound` in [`PROJECTION_ROOTS`], if it is one.
fn root_segments(bound: &syn::Path) -> Option<&'static [&'static str]> {
    let name = trait_name(bound)?;
    PROJECTION_ROOTS
        .iter()
        .find(|(sub, _)| *sub == name)
        .map(|(_, segments)| *segments)
}

/// The name of the trait `bound` reaches its associated types through: its
/// root in [`PROJECTION_ROOTS`], else its own name.
fn projection_root_name(bound: &syn::Path) -> Option<String> {
    root_segments(bound)
        .and_then(|segments| segments.last().map(|last| (*last).to_string()))
        .or_else(|| trait_name(bound))
}

/// `(sub, sup)` pairs of std traits where `sup` is a supertrait of `sub`: a
/// bound list naming both reaches the one associated type of `sup`, so
/// `T: Fn() + FnOnce()` has one `FnOnce::Output` (rustc accepts it).
const SUPERTRAITS: &[(&str, &str)] = &[
    ("Fn", "FnMut"),
    ("Fn", "FnOnce"),
    ("FnMut", "FnOnce"),
    ("DerefMut", "Deref"),
];

/// The last path segment's ident of a bound, unraw'd.
fn trait_name(bound: &syn::Path) -> Option<String> {
    bound
        .segments
        .last()
        .map(|segment| segment.ident.unraw().to_string())
}

/// Whether `first` and `second` reach their associated types through the same
/// std trait (see [`PROJECTION_ROOTS`]): `Iterator` and `DoubleEndedIterator`
/// do, `Deref` and `Iterator` do not.
fn same_projection_root(first: &syn::Path, second: &syn::Path) -> bool {
    projection_root_name(first) == projection_root_name(second)
}

/// Whether another bound of `bounds` has `bound`'s trait as a supertrait
/// (`FnOnce` next to `Fn`): the projection then comes from the subtrait.
fn has_subtrait_in(bounds: &[syn::Path], bound: &syn::Path) -> bool {
    trait_name(bound).is_some_and(|sup| {
        bounds.iter().filter_map(trait_name).any(|sub| {
            SUPERTRAITS
                .iter()
                .any(|(known_sub, known_sup)| *known_sub == sub && *known_sup == sup)
        })
    })
}

/// Whether `bound` is a std trait of [`KNOWN_PROJECTIONS`] declaring the
/// associated type `projection`.
fn declares_projection(bound: &syn::Path, projection: &syn::Ident) -> bool {
    bound.segments.last().is_some_and(|trait_segment| {
        KNOWN_PROJECTIONS.iter().any(|(name, projections)| {
            trait_segment.ident.unraw() == *name
                && projections.iter().any(|p| projection.unraw() == *p)
        })
    })
}

/// Whether `bound` is a trait whose associated types [`KNOWN_PROJECTIONS`]
/// lists, or one of the std traits that declare none (the markers and derives
/// a bound list usually carries next to the trait that declares a projection).
fn is_known_trait(bound: &syn::Path) -> bool {
    const STD_TRAITS: &[&str] = &[
        "Clone",
        "Copy",
        "Debug",
        "Default",
        "Send",
        "Sync",
        "Sized",
        "Unpin",
        "PartialEq",
        "Eq",
        "PartialOrd",
        "Ord",
        "Hash",
        "Display",
        "Error",
        "Serialize",
        "Deserialize",
    ];
    bound.segments.last().is_some_and(|trait_segment| {
        STD_TRAITS.contains(&trait_segment.ident.unraw().to_string().as_str())
            || KNOWN_PROJECTIONS
                .iter()
                .any(|(name, _)| trait_segment.ident.unraw() == *name)
    })
}

/// The bound a projection `param::projection` is qualified by, out of the
/// `bounds` of `param`: the only bound when there is one, else the only bound
/// declaring `projection` (see [`KNOWN_PROJECTIONS`]; declarers through one std
/// root count as one, see [`same_projection_root`]).
///
/// With no declarer in that table, the only bound that is not a well-known std
/// trait is the one (`T: Clone + Tr` with `Tr::Out`). This derive cannot see the
/// supertraits of a user trait, so a bound list with several non-std bounds
/// (`T: Base + Sub` with `Base::Out`) may still declare the projection: it is
/// `Ok(None)` (the projection is `_`), never a refusal. Only a list of std traits
/// alone is an error: none of them declares it, and rustc refuses it too.
///
/// An error only when known declarers of different roots are several
/// (`T: Iterator + IntoIterator`), asking for the qualified form.
fn bound_of_projection<'a>(
    bounds: &'a [syn::Path],
    param: &syn::Ident,
    projection: &syn::Ident,
) -> syn::Result<Pick<'a>> {
    match bounds {
        [] => return Ok(Pick::Undeclared),
        [only] => return Ok(qualifier_of(only)),
        _ => {}
    }
    let declarers: Vec<&'a syn::Path> = bounds
        .iter()
        .filter(|bound| declares_projection(bound, projection) && !has_subtrait_in(bounds, bound))
        .collect();
    match declarers.as_slice() {
        [only] => return Ok(qualifier_of(only)),
        [first, rest @ ..] if rest.iter().all(|bound| same_projection_root(first, bound)) => {
            // The root trait itself is among them when it is written (`Iterator`
            // next to `DoubleEndedIterator`); else the root is named by path.
            let own_root = declarers
                .iter()
                .find(|bound| root_segments(bound).is_none());
            return Ok(own_root.map_or_else(|| qualifier_of(first), |root| Pick::Bound(root)));
        }
        [_, _, ..] => return Err(projection_error(bounds, param, projection, true)),
        [] => {}
    }
    let unknown: Vec<&'a syn::Path> = bounds
        .iter()
        .filter(|bound| !is_known_trait(bound))
        .collect();
    match unknown.as_slice() {
        [only] => Ok(Pick::Bound(only)),
        [] => Err(projection_error(bounds, param, projection, false)),
        _ => Ok(Pick::Unknown),
    }
}

/// The qualifier of a projection the single `bound` declares: the bound itself,
/// or for a subtrait of [`PROJECTION_ROOTS`] its root (`DoubleEndedIterator`
/// gives `::core::iter::Iterator`, which declares `Item`).
fn qualifier_of(bound: &syn::Path) -> Pick<'_> {
    root_segments(bound).map_or_else(
        || Pick::Bound(bound),
        |segments| Pick::Root(root_path(segments)),
    )
}

/// What [`bound_of_projection`] decides for one projection.
enum Pick<'a> {
    /// The projection is qualified by this bound.
    Bound(&'a syn::Path),
    /// The projection is qualified by this trait path (a std root, not a bound
    /// written in the source).
    Root(syn::Path),
    /// No bound at all: there is no trait to name (the projection is `_`).
    Undeclared,
    /// Several non-std bounds, none known to declare it: one of them may, and
    /// which one is not known here (see `Subst::strict`).
    Unknown,
}

/// The error of an ambiguous (`declared`) or undeclared projection, naming the
/// bounds and the qualified form to write.
fn projection_error(
    bounds: &[syn::Path],
    param: &syn::Ident,
    projection: &syn::Ident,
    declared: bool,
) -> syn::Error {
    let traits = bounds
        .iter()
        .map(|bound| bound.to_token_stream().to_string())
        .collect::<Vec<_>>()
        .join(" + ");
    let problem = if declared {
        format!("`{param}::{projection}` is ambiguous")
    } else {
        format!("no bound of `{param}` declares `{projection}`")
    };
    syn::Error::new(
        projection.span(),
        format!(
            "{problem}: `{param}` is bounded by `{traits}`, so write the \
             qualified form `<{param} as Trait>::{projection}` naming the trait"
        ),
    )
}

/// One substitution: the parameters `params` replaced by `concrete` (same
/// order), with `bounds` (one entry per parameter, see [`parameter_bounds`])
/// resolving a projection of a parameter.
struct Subst<'a> {
    params: &'a [String],
    concrete: &'a [&'a Type],
    bounds: &'a [Vec<syn::Path>],
    /// The first projection no bound could be picked for (see
    /// [`bound_of_projection`]); the projection is left as `_` (any value).
    ambiguous: RefCell<Option<syn::Error>>,
    /// Whether a projection that only non-std bounds could declare (see
    /// [`Pick::Unknown`]) is an error too. `schema!` / `schema_type!` must name
    /// the trait in the generated code, so they refuse it; the derive does not
    /// refuse it (the trait may declare it through a supertrait it cannot see).
    strict: bool,
    /// The projections (parameter index, unraw name) whose bound is being
    /// expanded: a bound that leads back to one of them has no finite type.
    expanding: RefCell<Vec<(usize, String)>>,
}

impl Subst<'_> {
    /// The trait a projection `param::projection` is qualified by. `pinned`
    /// (a `projection = ..` binding names it) makes a projection only unknown
    /// bounds could declare fine: the binding is the answer, not a trait.
    fn projection_trait(
        &self,
        index: usize,
        param: &syn::Ident,
        projection: &syn::Ident,
        pinned: bool,
    ) -> Option<Cow<'_, syn::Path>> {
        let bounds = self.bounds.get(index)?;
        match bound_of_projection(bounds, param, projection) {
            Ok(Pick::Bound(bound)) => Some(Cow::Borrowed(bound)),
            Ok(Pick::Root(root)) => Some(Cow::Owned(root)),
            Ok(Pick::Undeclared) => None,
            Ok(Pick::Unknown) => {
                if self.strict && !pinned {
                    self.ambiguous
                        .borrow_mut()
                        .get_or_insert_with(|| projection_error(bounds, param, projection, false));
                }
                None
            }
            Err(error) => {
                self.ambiguous.borrow_mut().get_or_insert(error);
                None
            }
        }
    }

    /// The `projection = ..` binding of any bound of the parameter at `index`.
    /// It is read from the bounds as written, not from the trait the projection
    /// is qualified by: a subtrait's binding (`I: DoubleEndedIterator<Item = u8>`)
    /// pins the `Item` its root declares, and the qualifier is that root.
    fn binding_in(&self, index: usize, projection: &syn::Ident) -> Option<Type> {
        self.bounds
            .get(index)?
            .iter()
            .find_map(|bound| assoc_binding(bound, projection))
    }

    /// The type a bound pins the projection `projection` of the parameter at
    /// `index` to, walked. A binding that leads back to the projection being
    /// expanded (`T: Iterator<Item = T::Item>`) would recurse without end: it is
    /// recorded as an error and read as `_`, like an ambiguous projection.
    fn binding_of(&self, index: usize, projection: &syn::Ident, binding: &Type) -> Type {
        let key = (index, projection.unraw().to_string());
        if self.expanding.borrow().contains(&key) {
            self.ambiguous.borrow_mut().get_or_insert(syn::Error::new(
                projection.span(),
                format!("`{projection}` is bound to itself through its own bound"),
            ));
            return Type::Infer(syn::TypeInfer {
                attrs: Vec::new(),
                underscore_token: syn::token::Underscore::default(),
            });
        }
        self.expanding.borrow_mut().push(key);
        let ty = self.ty(binding);
        self.expanding.borrow_mut().pop();
        ty
    }

    /// Walks one `syn::Type` shape by shape.
    fn ty(&self, ty: &Type) -> Type {
        match ty {
            Type::Path(type_path) => self.type_path(type_path),
            Type::Reference(type_ref) => {
                let mut new_type_ref = type_ref.clone();
                new_type_ref.elem = Box::new(self.ty(&type_ref.elem));
                Type::Reference(new_type_ref)
            }
            Type::Slice(type_slice) => {
                let mut new_type_slice = type_slice.clone();
                new_type_slice.elem = Box::new(self.ty(&type_slice.elem));
                Type::Slice(new_type_slice)
            }
            Type::Array(type_array) => {
                let mut new_type_array = type_array.clone();
                new_type_array.elem = Box::new(self.ty(&type_array.elem));
                Type::Array(new_type_array)
            }
            Type::Ptr(type_ptr) => {
                let mut new_type_ptr = type_ptr.clone();
                new_type_ptr.elem = Box::new(self.ty(&type_ptr.elem));
                Type::Ptr(new_type_ptr)
            }
            Type::Tuple(type_tuple) => {
                let mut new_type_tuple = type_tuple.clone();
                new_type_tuple.elems = type_tuple.elems.iter().map(|elem| self.ty(elem)).collect();
                Type::Tuple(new_type_tuple)
            }
            // `(T)` and a macro-expanded `$ty` (an invisible group) wrap one type.
            Type::Paren(paren) => Type::Paren(syn::TypeParen {
                elem: Box::new(self.ty(&paren.elem)),
                ..paren.clone()
            }),
            Type::Group(group) => Type::Group(syn::TypeGroup {
                elem: Box::new(self.ty(&group.elem)),
                ..group.clone()
            }),
            // `fn(T) -> U`
            Type::FnPtr(fn_ptr) => {
                let mut new_fn_ptr = fn_ptr.clone();
                new_fn_ptr.inputs = self.named_args(&fn_ptr.inputs);
                new_fn_ptr.output = self.return_type(&fn_ptr.output);
                Type::FnPtr(new_fn_ptr)
            }
            // `dyn Iterator<Item = T>`
            Type::TraitObject(trait_object) => {
                let mut new_object = trait_object.clone();
                new_object.bounds = self.bounds(&trait_object.bounds);
                Type::TraitObject(new_object)
            }
            // `impl Iterator<Item = T>`
            Type::ImplTrait(impl_trait) => {
                let mut new_impl = impl_trait.clone();
                new_impl.bounds = self.bounds(&impl_trait.bounds);
                Type::ImplTrait(new_impl)
            }
            _ => ty.clone(),
        }
    }

    /// `T` (a parameter with no arguments) becomes its concrete type; a
    /// projection of one (`T::Out`) is qualified by the parameter's trait; any
    /// other path has its generic arguments, qualified self and bindings
    /// walked.
    fn type_path(&self, type_path: &syn::TypePath) -> Type {
        let path = &type_path.path;
        if path.segments.is_empty() {
            return Type::Path(type_path.clone());
        }
        if path.segments.len() == 1
            && let Some(concrete) = parameter_index(&path.segments[0], self.params)
                .and_then(|index| self.concrete.get(index))
        {
            return (*concrete).clone();
        }
        if path.segments.len() > 1
            && type_path.qself.is_none()
            && let Some(index) = parameter_index(&path.segments[0], self.params)
            && let Some(concrete) = self.concrete.get(index)
        {
            return self.projection(index, concrete, path);
        }
        // A qualified self type (`<T as Tr>::Out`) carries a type too.
        let mut new_type_path = type_path.clone();
        new_type_path.qself = type_path.qself.as_ref().map(|qself| syn::QSelf {
            ty: Box::new(self.ty(&qself.ty)),
            ..qself.clone()
        });
        new_type_path.path = self.path(path);
        Type::Path(new_type_path)
    }

    /// `T::Out` (or `T::Out::Inner`) of the parameter at `index`, whose
    /// concrete type is `concrete`. A bound that pins the projection
    /// (`T: IntoIterator<Item = Entry>`) makes it that type, whatever `T` is;
    /// otherwise it is qualified by the bound's trait (`<Concrete as Trait>::Out`).
    /// With no trait known it is `_`: no component is named by it, and a schema
    /// reads it as any value.
    fn projection(&self, index: usize, concrete: &Type, path: &syn::Path) -> Type {
        let projection = &path.segments[1].ident;
        let binding = (path.segments.len() == 2)
            .then(|| self.binding_in(index, projection))
            .flatten();
        let trait_path = self.projection_trait(
            index,
            &path.segments[0].ident,
            projection,
            binding.is_some(),
        );
        if let Some(binding) = binding {
            return self.binding_of(index, projection, &binding);
        }
        let Some(trait_path) = trait_path.map(|bound| self.path(&bound)) else {
            return Type::Infer(syn::TypeInfer {
                attrs: Vec::new(),
                underscore_token: syn::token::Underscore::default(),
            });
        };
        // The trait's segments (bindings dropped), then the projection's own
        // (`Out`, `Out::Inner`).
        let mut segments: Punctuated<syn::PathSegment, syn::token::PathSep> =
            trait_path.segments.iter().map(without_bindings).collect();
        for segment in path.segments.iter().skip(1) {
            segments.push(self.segment(segment));
        }
        Type::Path(syn::TypePath {
            qself: Some(syn::QSelf {
                lt_token: syn::token::Lt::default(),
                // The call-site argument is inserted unchanged: its own
                // names belong to the caller, not to this source's parameters.
                ty: Box::new(concrete.clone()),
                position: trait_path.segments.len(),
                as_token: Some(syn::token::As::default()),
                gt_token: syn::token::Gt::default(),
            }),
            path: syn::Path {
                leading_colon: trait_path.leading_colon,
                segments,
            },
            attrs: Vec::new(),
        })
    }

    fn path(&self, path: &syn::Path) -> syn::Path {
        syn::Path {
            leading_colon: path.leading_colon,
            segments: self.segments(&path.segments),
        }
    }

    fn segments<P: Default>(
        &self,
        segments: &Punctuated<syn::PathSegment, P>,
    ) -> Punctuated<syn::PathSegment, P> {
        segments
            .iter()
            .map(|segment| self.segment(segment))
            .collect()
    }

    fn segment(&self, segment: &syn::PathSegment) -> syn::PathSegment {
        syn::PathSegment {
            ident: segment.ident.clone(),
            arguments: self.arguments(&segment.arguments),
        }
    }

    /// The generic arguments of a path segment: `<..>` (types and
    /// associated-type bindings) or `Fn(..) -> ..`.
    fn arguments(&self, arguments: &syn::PathArguments) -> syn::PathArguments {
        match arguments {
            syn::PathArguments::None => syn::PathArguments::None,
            syn::PathArguments::AngleBracketed(args) => {
                let mut new_args = args.clone();
                new_args.args = args
                    .args
                    .iter()
                    .map(|arg| match arg {
                        syn::GenericArgument::Type(inner_ty) => {
                            syn::GenericArgument::Type(self.ty(inner_ty))
                        }
                        syn::GenericArgument::AssocType(binding) => {
                            let mut binding = binding.clone();
                            binding.ty = self.ty(&binding.ty);
                            syn::GenericArgument::AssocType(binding)
                        }
                        // `Item: Into<T>`: the bounds are walked like a trait object's.
                        syn::GenericArgument::Constraint(constraint) => {
                            let mut constraint = constraint.clone();
                            constraint.bounds = self.bounds(&constraint.bounds);
                            syn::GenericArgument::Constraint(constraint)
                        }
                        other => other.clone(),
                    })
                    .collect();
                syn::PathArguments::AngleBracketed(new_args)
            }
            syn::PathArguments::Parenthesized(args) => {
                let mut new_args = args.clone();
                new_args.inputs = self.named_args(&args.inputs);
                new_args.output = self.return_type(&args.output);
                syn::PathArguments::Parenthesized(new_args)
            }
        }
    }

    /// The parameters of a fn pointer / `Fn(..)` bound (`name: Type`).
    fn named_args<P: Default>(
        &self,
        args: &Punctuated<syn::NamedArg, P>,
    ) -> Punctuated<syn::NamedArg, P> {
        args.iter()
            .map(|arg| syn::NamedArg {
                ty: self.ty(&arg.ty),
                ..arg.clone()
            })
            .collect()
    }

    fn return_type(&self, output: &syn::ReturnType) -> syn::ReturnType {
        match output {
            syn::ReturnType::Default => syn::ReturnType::Default,
            syn::ReturnType::Type(arrow, ty) => {
                syn::ReturnType::Type(*arrow, Box::new(self.ty(ty)))
            }
        }
    }

    /// The trait bounds of a trait object / `impl Trait`: each trait's path
    /// arguments are walked (lifetime bounds have none).
    fn bounds<P: Default>(
        &self,
        bounds: &Punctuated<syn::TypeParamBound, P>,
    ) -> Punctuated<syn::TypeParamBound, P> {
        let mut new_bounds: Punctuated<syn::TypeParamBound, P> = bounds.iter().cloned().collect();
        for bound in &mut new_bounds {
            if let syn::TypeParamBound::Trait(trait_bound) = bound {
                trait_bound.path = self.path(&trait_bound.path);
            }
        }
        new_bounds
    }
}

/// Substitutes generic type parameters with concrete types in a given type.
///
/// This function recursively walks through the type tree and replaces any
/// type parameters (like `T`, `U`) with their corresponding concrete types.
///
/// A projection of a parameter (`T::Out`) becomes `_` (any value): its trait is
/// unknown here. Use [`substitute_checked`] with [`parameter_bounds`] to qualify
/// it by its trait, or to pin it to the type its bound binds (`Item = Entry`).
///
/// # Arguments
/// * `ty` - The type to transform
/// * `generic_params` - List of generic parameter names (e.g., `["T", "U"]`)
/// * `concrete_types` - List of concrete types to substitute (same order as params)
///
/// # Examples
/// Given `Vec<T>` with params `["T"]` and concrete types `[String]`,
/// returns `Vec<String>`.
pub fn substitute_type(ty: &Type, generic_params: &[String], concrete_types: &[&Type]) -> Type {
    substitute_checked(ty, generic_params, concrete_types, &[]).0
}

/// Substitution of `ty` with `bounds` (one list per parameter, from
/// [`parameter_bounds`]) qualifying each projection of a parameter by the
/// bound that declares it: `T::Target` with `T` = `Box<Foo>` and `Deref`
/// among its bounds becomes `<Box<Foo> as Deref>::Target`, and `T::Item` with
/// `IntoIterator<Item = Entry>` among them becomes `Entry`. A projection whose
/// parameter has no bound (or an ambiguous one, see [`bound_of_projection`])
/// becomes `_`. Also returns the first ambiguous projection's error.
pub fn substitute_checked(
    ty: &Type,
    generic_params: &[String],
    concrete_types: &[&Type],
    bounds: &[Vec<syn::Path>],
) -> (Type, Option<syn::Error>) {
    substitute_with(ty, generic_params, concrete_types, bounds, true)
}

/// The first projection of `ty` that a bound list refuses even for the derive:
/// several known bounds declare it, or none does while every bound is a std
/// trait (see [`bound_of_projection`]). A projection several non-std bounds
/// could declare is not one (a user supertrait may declare it), so it is no
/// error here, unlike in [`substitute_checked`].
pub fn declared_projection_error(
    ty: &Type,
    generic_params: &[String],
    concrete_types: &[&Type],
    bounds: &[Vec<syn::Path>],
) -> Option<syn::Error> {
    // Without parameters no path is a projection of one: nothing can be
    // refused, so the type is not rebuilt to find that out.
    if generic_params.is_empty() {
        return None;
    }
    substitute_with(ty, generic_params, concrete_types, bounds, false).1
}

/// [`substitute_checked`] with the [`Subst::strict`] choice made by the caller.
fn substitute_with(
    ty: &Type,
    generic_params: &[String],
    concrete_types: &[&Type],
    bounds: &[Vec<syn::Path>],
    strict: bool,
) -> (Type, Option<syn::Error>) {
    let subst = Subst {
        params: generic_params,
        concrete: concrete_types,
        bounds,
        ambiguous: RefCell::new(None),
        strict,
        expanding: RefCell::new(Vec::new()),
    };
    let ty = subst.ty(ty);
    (ty, subst.ambiguous.into_inner())
}

#[cfg(test)]
mod tests;
