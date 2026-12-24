//! What the functions of a module return, as plain data: a
//! `#[serde(default = "path")]` is documented from the body of its function. It
//! is read off the one fallback parse of the module's file with the rest of its
//! index (`declared::ModuleIndex`), so a field parses no file for the function
//! it names, wherever that is.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;

use super::ident_name;
use crate::openapi_generator::extract_default_value_from_function;
use crate::schema_macro::cfg_eval::compiled_out;

/// What a lookup of a name found. `Ambiguous` is a platform twin pair the
/// static cfg check cannot decide (R23-SM3): it resolves to nothing, and the
/// name is not searched for elsewhere.
#[derive(Debug, PartialEq, Eq)]
pub enum Found<T = Value> {
    Unique(T),
    Missing,
    Ambiguous,
}

impl<T> Found<T> {
    /// What was found when it is the only one of its name.
    pub fn unique(self) -> Option<T> {
        match self {
            Self::Unique(found) => Some(found),
            Self::Missing | Self::Ambiguous => None,
        }
    }
}

/// The functions of a module that return a literal (`fn limit() -> u32 { 20 }`),
/// by name, each with every other function of its name that `#[cfg]` keeps. Serde
/// calls the one it is given with no argument and without `.await`: any other fn is
/// not among them.
#[derive(Default)]
#[cfg_attr(test, derive(Debug))]
pub struct Functions(HashMap<String, Vec<Function>>);

#[cfg_attr(test, derive(Debug))]
struct Function {
    /// The type whose inherent `impl` has it, as its path is written there; empty for a
    /// free function.
    owner: Arc<[String]>,
    /// `None` for a body that is no literal.
    value: Option<Value>,
}

impl Functions {
    pub(super) fn of(items: &[syn::Item]) -> Self {
        let mut functions: HashMap<String, Vec<Function>> = HashMap::new();
        let mut add = |sig: &syn::Signature, owner: &Arc<[String]>, body: &syn::Block| {
            if sig.asyncness.is_some() || !sig.inputs.is_empty() {
                return;
            }
            let function = Function {
                owner: Arc::clone(owner),
                value: extract_default_value_from_function(body),
            };
            functions
                .entry(ident_name(&sig.ident))
                .or_default()
                .push(function);
        };
        let free: Arc<[String]> = Arc::default();
        for item in items {
            match item {
                syn::Item::Fn(function) if !compiled_out(&function.attrs) => {
                    add(&function.sig, &free, &function.block);
                }
                syn::Item::Impl(block) if !compiled_out(&block.attrs) => {
                    let Some(owner) = inherent_owner(block) else {
                        continue;
                    };
                    for item in &block.items {
                        if let syn::ImplItem::Fn(function) = item
                            && !compiled_out(&function.attrs)
                        {
                            add(&function.sig, &owner, &function.block);
                        }
                    }
                }
                _ => {}
            }
        }
        functions.retain(|_, named| named.iter().any(|function| function.value.is_some()));
        functions.shrink_to_fit();
        Self(functions)
    }

    /// The literal the free function `name` returns.
    pub fn free(&self, name: &str) -> Found {
        self.find(name, <[String]>::is_empty)
    }

    /// The literal the function `name` returns that the type `owner` of this module, whose
    /// path is `here`, has of an inherent `impl` in it. The type is written there `impl Owner`,
    /// `impl<T> Owner<T>` or `impl self::Owner`, or in a qualified spelling whose
    /// leading segments name `here` itself (`impl crate::m::Owner` inside `m`,
    /// `impl super::m::Owner` inside `m`, `impl crate::Owner` at the root). Another
    /// type that only shares the last segment (`impl other::Owner`, or `impl
    /// super::Owner` inside `m`, which is the crate root's type) is not the owner
    /// (R97-SM0-L1, R98-SM0-1).
    pub fn associated(&self, owner: &str, name: &str, here: impl Fn() -> Vec<String>) -> Found {
        self.find(name, |path| {
            path.split_last().is_some_and(|(last, qualifier)| {
                last == owner
                    && (qualifier.is_empty() || qualifier_names_module(qualifier, &here()))
            })
        })
    }

    fn find(&self, name: &str, owned: impl Fn(&[String]) -> bool) -> Found {
        let named = self.0.get(name).into_iter().flatten();
        let mut found = named.filter(|function| owned(&function.owner));
        match (found.next(), found.next()) {
            (Some(function), None) => function.value.clone().map_or(Found::Missing, Found::Unique),
            (Some(_), Some(_)) => Found::Ambiguous,
            (None, _) => Found::Missing,
        }
    }
}

/// The path of the type an inherent `impl` is written for.
fn inherent_owner(block: &syn::ItemImpl) -> Option<Arc<[String]>> {
    match &*block.self_ty {
        syn::Type::Path(ty) if block.trait_.is_none() && ty.qself.is_none() => {
            let segments = ty.path.segments.iter();
            Some(segments.map(|segment| ident_name(&segment.ident)).collect())
        }
        _ => None,
    }
}

/// Whether the leading segments `qualifier` of a type path, written in the
/// module `here` (absolute, `crate` first), name `here`: `crate` restarts
/// from the crate root, `self` stays, `super` steps out, a child name steps in.
fn qualifier_names_module(qualifier: &[String], here: &[String]) -> bool {
    let (mut module, rest) = match qualifier.split_first() {
        Some((first, rest)) if first == "crate" => (vec!["crate".to_string()], rest),
        _ => (here.to_vec(), qualifier),
    };
    for segment in rest {
        match segment.as_str() {
            "self" => {}
            "super" => {
                if module.pop().is_none() {
                    return false;
                }
            }
            child => module.push(child.to_string()),
        }
    }
    module == here
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::json;

    use super::super::ModuleIndex;
    use super::*;

    fn index(source: &str) -> ModuleIndex {
        ModuleIndex::of(&syn::parse_file(source).expect("valid source").items, 0)
    }

    fn path(segments: &[&str]) -> Vec<String> {
        segments.iter().map(ToString::to_string).collect()
    }

    /// Every way a name can stand in a module: one active function, literal or not, a raw
    /// name, a disabled twin, an undecided pair, no function.
    #[rstest]
    #[case::literal("literal", Found::Unique(json!(1)))]
    #[case::raw("type", Found::Unique(json!(2)))]
    #[case::raw_spelling("r#type", Found::Missing)]
    #[case::computed("computed", Found::Missing)]
    #[case::one_active_twin("kept", Found::Unique(json!(3)))]
    #[case::undecided_twins("twin", Found::Ambiguous)]
    #[case::three_twins("many", Found::Ambiguous)]
    #[case::one_twin_is_computed("half", Found::Ambiguous)]
    #[case::disabled("gone", Found::Missing)]
    #[case::of_an_inline_module("nested", Found::Missing)]
    #[case::of_a_type("own", Found::Missing)]
    #[case::also_of_a_type("shared", Found::Unique(json!(9)))]
    #[case::absent("absent", Found::Missing)]
    #[case::awaited("awaited", Found::Missing)]
    #[case::with_an_argument("doubled", Found::Missing)]
    fn a_free_function_is_found_by_its_name(#[case] name: &str, #[case] expected: Found) {
        let module = index(
            r#"fn literal() -> u32 { 1 }
            fn r#type() -> u32 { 2 }
            fn computed() -> u32 { compute() }
            #[cfg(any())] fn kept() -> u32 { 0 }
            #[cfg(all())] fn kept() -> u32 { 3 }
            #[cfg(unix)] fn twin() -> u32 { 4 }
            #[cfg(windows)] fn twin() -> u32 { 5 }
            #[cfg(unix)] fn many() -> u32 { 0 }
            #[cfg(windows)] fn many() -> u32 { 1 }
            #[cfg(target_os = "wasi")] fn many() -> u32 { 2 }
            #[cfg(unix)] fn half() -> u32 { 0 }
            #[cfg(windows)] fn half() -> u32 { compute() }
            #[cfg(any())] fn gone() -> u32 { 6 }
            mod inner { fn nested() -> u32 { 7 } }
            struct Own;
            impl Own { fn own() -> u32 { 8 } fn shared() -> u32 { 10 } }
            fn shared() -> u32 { 9 }
            async fn awaited() -> u32 { 11 }
            fn doubled(_of: u32) -> u32 { 12 }"#,
        );
        assert_eq!(module.functions.free(name), expected);
        // Only what returns a literal is kept, with what stands beside it.
        assert!(!module.functions.0.contains_key("computed"));
    }

    #[rstest]
    #[case::own("Own", "own", Found::Unique(json!(1)))]
    #[case::generic("Own", "generic", Found::Unique(json!(2)))]
    #[case::of_its_module("Own", "qualified", Found::Unique(json!(3)))]
    #[case::computed("Own", "computed", Found::Missing)]
    #[case::one_active_twin("Own", "kept", Found::Unique(json!(4)))]
    #[case::undecided_twins("Own", "twin", Found::Ambiguous)]
    #[case::of_a_trait("Own", "of_trait", Found::Missing)]
    #[case::of_another_type("Own", "other", Found::Missing)]
    #[case::of_a_module_that_is_not_here("Own", "elsewhere", Found::Missing)]
    #[case::of_a_disabled_block("Own", "gone", Found::Missing)]
    #[case::of_a_qualified_self("Own", "projected", Found::Missing)]
    #[case::of_a_trait_object("Lim", "dynamic", Found::Missing)]
    fn an_associated_function_is_found_by_its_type(
        #[case] owner: &str,
        #[case] name: &str,
        #[case] expected: Found,
    ) {
        let module = index(
            "impl Own { pub const fn own() -> u32 { 1 } const C: u32 = 0; fn computed() -> u32 { compute() } }
            impl<T> Own<T> { fn generic() -> u32 { 2 } }
            impl crate::m::Own { fn qualified() -> u32 { 3 } }
            impl Own { #[cfg(any())] fn kept() -> u32 { 0 } fn kept() -> u32 { 4 } }
            #[cfg(unix)] impl Own { fn twin() -> u32 { 5 } }
            #[cfg(windows)] impl Own { fn twin() -> u32 { 6 } }
            impl Limit for Own { fn of_trait() -> u32 { 7 } }
            impl Other { fn other() -> u32 { 8 } }
            impl other::Own { fn elsewhere() -> u32 { 9 } }
            #[cfg(any())] impl Own { fn gone() -> u32 { 10 } }
            impl <T as Tr>::Own { fn projected() -> u32 { 11 } }
            impl dyn Lim { fn dynamic() -> u32 { 12 } }",
        );
        let here = || path(&["crate", "m"]);
        assert_eq!(module.functions.associated(owner, name, here), expected);
    }

    /// R98-SM0-1: the qualifier of an `impl` path resolves to the module it is
    /// written in (`here`) only through `crate`, `self`, `super` steps and
    /// child names; a `super` past the crate root names nothing.
    #[rstest]
    #[case::bare(&[], &["crate", "m"], true)]
    #[case::crate_root(&["crate"], &["crate"], true)]
    #[case::crate_path(&["crate", "m"], &["crate", "m"], true)]
    #[case::self_path(&["self"], &["crate", "m"], true)]
    #[case::super_then_child(&["super", "m"], &["crate", "m"], true)]
    #[case::super_is_another_module(&["super"], &["crate", "m"], false)]
    #[case::super_past_the_root(&["super", "super"], &["crate"], false)]
    #[case::other_child(&["other"], &["crate", "m"], false)]
    #[case::crate_to_another_module(&["crate", "other"], &["crate", "m"], false)]
    fn qualifier_names_the_module_it_is_written_in(
        #[case] qualifier: &[&str],
        #[case] here: &[&str],
        #[case] expected: bool,
    ) {
        assert_eq!(
            qualifier_names_module(&path(qualifier), &path(here)),
            expected
        );
    }
}
