//! The `type` aliases a module declares, kept with its [`super::ModuleScope`]
//! as plain data: following an alias (`type_utils::type_default`) used to
//! re-parse the module's file (and, for a module the crate does not have, walk
//! the crate root) on every lookup.

use crate::gather::Gather as _;
use std::collections::HashMap;

use quote::ToTokens;

use super::ident_name;
use crate::parser::schema::substitute_type;
use crate::schema_macro::cfg_eval::undecided_cfg;
use crate::tree_walk::{NodeMut, Rewriter, walk_mut};

/// How many aliases one after the other a name is followed through.
pub const MAX_ALIAS_DEPTH: usize = 8;

/// How many aliases one name is expanded into (`type A = (B, B);`, and so on).
pub const MAX_ALIAS_EXPANSIONS: usize = 256;

/// What a type default reads off the last segment of a path: whether it has
/// generic (or parenthesized) arguments, and the last segment's ident of its
/// first generic type argument (`Utc` of `DateTime<chrono::Utc>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentArgs {
    pub has_arguments: bool,
    pub zone: Option<String>,
}

impl SegmentArgs {
    /// The arguments of `segment`. The zone is the first `GenericArgument::Type`
    /// of angle-bracketed arguments, when it is a path: its last segment's
    /// ident as written (raw prefix kept).
    pub fn of(segment: &syn::PathSegment) -> Self {
        let zone = match &segment.arguments {
            syn::PathArguments::AngleBracketed(args) => args
                .args
                .iter()
                .find_map(|arg| match arg {
                    syn::GenericArgument::Type(inner) => Some(inner),
                    _ => None,
                })
                .and_then(|inner| match inner {
                    syn::Type::Path(path) => path.path.segments.last(),
                    _ => None,
                })
                .map(|zone| zone.ident.to_string()),
            _ => None,
        };
        Self {
            has_arguments: !segment.arguments.is_none(),
            zone,
        }
    }
}

/// The target of a module-local `type Alias = a::b::Target<..>;`: its path
/// segments (unraw), whether a `::` leads them, and the arguments of its last
/// segment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AliasTarget {
    pub rooted: bool,
    pub segments: Vec<String>,
    pub last: SegmentArgs,
}

/// The alias targets of `items` (the module's items the compiler keeps), by the
/// alias ident as written (a raw `r#Alias` keeps its prefix, as an ident
/// compared with a plain name does): the first alias of a name whose target is
/// a path with at least one segment. An alias of another type (`type F = fn();`)
/// names no target, so a later alias of the same name may.
pub(super) fn alias_targets(items: &[&syn::Item]) -> HashMap<String, AliasTarget> {
    let mut targets = HashMap::new();
    for item in items {
        let syn::Item::Type(alias) = item else {
            continue;
        };
        let syn::Type::Path(target) = alias.ty.as_ref() else {
            continue;
        };
        let Some(last) = target.path.segments.last() else {
            continue;
        };
        targets
            .entry(alias.ident.to_string())
            .or_insert_with(|| AliasTarget {
                rooted: target.path.leading_colon.is_some(),
                segments: target
                    .path
                    .segments
                    .iter()
                    .map(|segment| crate::parser::strip_raw_prefix_owned(segment.ident.to_string()))
                    .into_list(),
                last: SegmentArgs::of(last),
            });
    }
    targets
}

/// A `type` alias as the document reads it: a use of it is documented as what it
/// stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Alias {
    Of(TypeAlias),
    /// One nothing is written in the place of: a `#[cfg]` the macro cannot decide gates
    /// it, it takes a constant, or it is a type no document shows (a `dyn Trait`, a `fn`
    /// pointer).
    Open,
}

/// What a `type` alias stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeAlias {
    /// Its type parameters, each with the text of its default. A lifetime shows in no
    /// document.
    pub parameters: Vec<(String, Option<String>)>,
    /// The text of the type, its names those of the alias's module and its lifetimes those
    /// a use can give (see [`Lifetimes`]).
    pub target: String,
}

impl TypeAlias {
    /// The type the alias stands for where it is given the `types`; each text of its own, a
    /// default or the type, goes through `read` first. `None` for more types than it takes,
    /// or when one it has no default for is missing.
    pub fn given(
        &self,
        mut types: Vec<syn::Type>,
        mut read: impl FnMut(&mut syn::Type),
    ) -> Option<syn::Type> {
        let names: Vec<String> = self
            .parameters
            .iter()
            .map(|(name, _)| name.clone())
            .into_list();
        if types.len() > names.len() {
            return None;
        }
        // A default may name the parameters before its own, the type all of them.
        let defaults = self.parameters.iter().skip(types.len());
        let defaults = defaults.map(|(_, default)| default.as_deref());
        for text in defaults.chain([Some(self.target.as_str())]) {
            let mut ty = syn::parse_str::<syn::Type>(text?).ok()?;
            read(&mut ty);
            let given: Vec<&syn::Type> = types.iter().into_list();
            types.push(substitute_type(&ty, &names[..given.len()], &given));
        }
        types.pop()
    }
}

/// The types among the `arguments` of a path segment, which are what an alias is given.
pub fn type_arguments(arguments: &syn::PathArguments) -> Vec<syn::Type> {
    let syn::PathArguments::AngleBracketed(arguments) = arguments else {
        return Vec::new();
    };
    let types = arguments.args.iter().filter_map(|argument| match argument {
        syn::GenericArgument::Type(ty) => Some(ty.clone()),
        // A lifetime.
        _ => None,
    });
    types.into_list()
}

/// Writes `'static` for each lifetime an alias takes. Where the type it stands for is written
/// in its place (the assertions of a derive), no other one has a name: a use that is given a
/// lifetime of its item is left alone there.
struct Lifetimes<'a>(&'a syn::Generics);

impl Rewriter for Lifetimes<'_> {
    fn rewrite(&mut self, mut node: NodeMut<'_>) {
        if let NodeMut::Lifetime(lifetime) = &mut node {
            let mut taken = self.0.lifetimes().map(|taken| &taken.lifetime);
            if taken.any(|taken| taken.ident == lifetime.ident) {
                lifetime.ident = syn::Ident::new("static", lifetime.ident.span());
            }
        }
        walk_mut(self, node);
    }
}

impl Alias {
    pub fn read(alias: &syn::ItemType) -> Self {
        let generics = &alias.generics;
        let shown = matches!(
            &*alias.ty,
            syn::Type::Path(_)
                | syn::Type::Reference(_)
                | syn::Type::Slice(_)
                | syn::Type::Array(_)
                | syn::Type::Tuple(_)
                | syn::Type::Paren(_)
        );
        if !shown || undecided_cfg(&alias.attrs) || generics.const_params().next().is_some() {
            return Self::Open;
        }
        let text = |ty: &syn::Type| {
            let mut ty = ty.clone();
            Lifetimes(generics).rewrite(NodeMut::Type(&mut ty));
            ty.to_token_stream().to_string()
        };
        let parameters = generics.type_params().map(|parameter| {
            let default = parameter.default.as_ref().map(|(_, ty)| text(ty));
            (ident_name(&parameter.ident), default)
        });
        Self::Of(TypeAlias {
            parameters: parameters.into_list(),
            target: text(&alias.ty),
        })
    }
}

/// The aliases of `items` (the module's items the compiler keeps), by their name without a
/// raw prefix.
pub(super) fn aliases(items: &[&syn::Item]) -> HashMap<String, Alias> {
    let mut aliases = HashMap::new();
    for item in items {
        if let syn::Item::Type(alias) = item {
            // Twins no `#[cfg]` tells apart are gated, both of them.
            aliases.insert(ident_name(&alias.ident), Alias::read(alias));
        }
    }
    aliases
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::bare("DateTime", false, None)]
    #[case::utc("DateTime<Utc>", true, Some("Utc"))]
    #[case::qualified("DateTime<chrono::FixedOffset>", true, Some("FixedOffset"))]
    #[case::lifetime_first("Cow<'a, Utc>", true, Some("Utc"))]
    #[case::non_path("Vec<[u8; 4]>", true, None)]
    #[case::raw("Wrap<r#Utc>", true, Some("r#Utc"))]
    fn segment_args_read_the_first_type_argument(
        #[case] segment: &str,
        #[case] has_arguments: bool,
        #[case] zone: Option<&str>,
    ) {
        let path: syn::TypePath = syn::parse_str(segment).unwrap();
        assert_eq!(
            SegmentArgs::of(path.path.segments.last().unwrap()),
            SegmentArgs {
                has_arguments,
                zone: zone.map(str::to_owned),
            }
        );
    }

    /// The first alias of a name with a path target is kept; non-path targets
    /// leave the name to a later alias; a raw alias keeps its prefix.
    #[test]
    fn alias_targets_keep_the_first_path_alias_of_each_name() {
        let file: syn::File = syn::parse_str(
            "type F = fn(); type F = r#chrono::DateTime<Utc>; type F = u8;\n\
             type r#Raw = u16; struct S; type T = (u8, u8);",
        )
        .unwrap();
        let items: Vec<&syn::Item> = file.items.iter().collect();
        let targets = alias_targets(&items);
        assert_eq!(
            targets["F"],
            AliasTarget {
                rooted: false,
                segments: vec!["chrono".into(), "DateTime".into()],
                last: SegmentArgs {
                    has_arguments: true,
                    zone: Some("Utc".into()),
                },
            }
        );
        assert_eq!(targets["r#Raw"].segments, ["u16"]);
        assert!(!targets.contains_key("Raw"));
        assert!(!targets.contains_key("T"));
        assert_eq!(targets.len(), 2);
    }

    /// What each alias stands for, whatever its shape; one that a `#[cfg]` leaves open, or
    /// that takes a constant, stands for nothing.
    #[rstest]
    #[case::scalar("type A = i64;", &[], Some("i64"))]
    #[case::shape("type A = (u8, [super::B; 2]);", &[], Some("(u8 , [super :: B ; 2])"))]
    #[case::raw("type r#A = r#type::B;", &[], Some("r#type :: B"))]
    #[case::generic("type A<T, E = Error<T>> = Result<T, E>;",
        &[("T", None), ("E", Some("Error < T >"))], Some("Result < T , E >"))]
    #[case::lifetime("type A<'a, T = &'a u8> = Cow<'a, T>;", &[("T", Some("& 'static u8"))], Some("Cow < 'static , T >"))]
    #[case::lifetime_of_a_pointer("type A<'a> = B<'a, for<'b> fn(&'b u8)>;", &[], Some("B < 'static , for < 'b > fn (& 'b u8) >"))]
    #[case::constant("type A<const N: usize> = [u8; N];", &[], None)]
    #[case::object("type A = dyn Fn() + Send;", &[], None)]
    #[case::pointer("type A = fn(u8) -> u8;", &[], None)]
    #[case::in_a_box("type A = Box<dyn Fn() + Send>;", &[], Some("Box < dyn Fn () + Send >"))]
    #[case::parenthesized("type A = (u8);", &[], Some("(u8)"))]
    #[case::gated("#[cfg(feature = \"x\")] type A = u8;", &[], None)]
    #[case::twins("#[cfg(unix)] type A = u8; #[cfg(not(unix))] type A = u16;", &[], None)]
    #[case::decided("#[cfg(all())] type A = u8;", &[], Some("u8"))]
    fn an_alias_is_what_it_stands_for(
        #[case] text: &str,
        #[case] parameters: &[(&str, Option<&str>)],
        #[case] target: Option<&str>,
    ) {
        let file = syn::parse_file(text).unwrap();
        let items: Vec<&syn::Item> = file.items.iter().collect();
        let expected = target.map_or(Alias::Open, |target| {
            let parameters = parameters.iter();
            let owned = |(name, default): &(&str, Option<&str>)| {
                ((*name).to_owned(), default.map(str::to_owned))
            };
            Alias::Of(TypeAlias {
                parameters: parameters.map(owned).collect(),
                target: target.to_owned(),
            })
        });
        assert_eq!(aliases(&items), HashMap::from([("A".to_owned(), expected)]));
    }

    /// A path target without segments (only built by hand) names no target.
    #[test]
    fn a_target_without_segments_is_skipped() {
        let mut alias: syn::ItemType = syn::parse_quote!(
            type E = u8;
        );
        if let syn::Type::Path(target) = alias.ty.as_mut() {
            target.path.segments.clear();
        }
        let item = syn::Item::Type(alias);
        assert!(alias_targets(&[&item]).is_empty());
    }
}
