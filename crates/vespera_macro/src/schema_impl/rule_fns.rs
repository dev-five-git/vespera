//! The hidden functions `#[derive(Schema)]` writes for the field-level
//! `custom(..)` garde rules of a struct, so a `schema_type!` DTO of another
//! module can run a rule where it was written instead of copying it
//! (`schema_macro::garde_paths::rule_fns` decides which rules and their
//! names; `schema_type!` reads the same decision).

use crate::gather::Gather as _;
use proc_macro2::{Span, TokenStream};
use quote::quote;

use crate::schema_macro::{RuleFn, rule_fns};

/// The `impl` holding the hidden functions of `input`, and their names (what
/// the stored metadata records). Empty for anything but a struct with named
/// fields carrying such a rule, so every other derive expands as before.
///
/// Each function is the argument of a `macro_rules!` macro that pastes its
/// tokens as they are, declared beside the `impl` in an unnamed constant (so
/// it names nothing in the module). The derive does not parse the rule it
/// pastes (`garde_paths::rule_fns::plain_closure`), and a derive whose output
/// does not parse loses ALL of it: `custom(|v, _| let)` cost the struct its
/// `Schema` impl too ("proc-macro derive produced unparsable tokens", cycle
/// 2 round 9). A macro's argument is token trees, which a rule always is; a
/// rule that is no expression now fails where that one function is pasted,
/// with rustc's error for it, and nothing else is lost.
pub fn emit(input: &syn::DeriveInput) -> (TokenStream, Vec<String>) {
    let fns = match &input.data {
        syn::Data::Struct(data) if matches!(data.fields, syn::Fields::Named(_)) => {
            rule_fns(&input.attrs, &data.fields)
        }
        _ => Vec::new(),
    };
    if fns.is_empty() {
        return (TokenStream::new(), Vec::new());
    }
    let ident = &input.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    let frame = Frame::new();
    let items = fns.iter().map(|rule| frame.item(rule));
    let tokens = quote! {
        const _: () = {
            macro_rules! __vespera_rule_fn {
                ($($tokens:tt)*) => { $($tokens)* };
            }
            impl #impl_generics #ident #ty_generics #where_clause {
                #(#items)*
            }
        };
    };
    (tokens, fns.into_iter().map(|rule| rule.name).into_list())
}

/// One hidden function: the rule called the way garde's derive calls it
/// (`(rule)(value, context)`, any `Ok` type, a `garde::Error`), with the
/// two parameters named so that no item of the module is shadowed. It
/// carries no `allow` of its own: its name starts with an underscore (no
/// `dead_code`), its visibility and types are the field's, and what the
/// rule's own tokens raise they raise in garde's impl too. The one `allow`
/// is the one garde puts on the function it pastes the rule into
/// (`clippy::needless_borrow`): without it a rule that is clean there
/// (`|v: &String, c| check(&v, c)`) is a new clippy warning here, and a
/// crate that forbids the lint is refused by garde's own `allow` already.
///
/// The tokens that are the same in every function are made once per
/// expansion: each identifier and each group a macro makes is a round trip
/// to the compiler, and a struct has a function per rule.
struct Frame {
    /// `__vespera_rule_fn!`, the macro each function is pasted through.
    paste: TokenStream,
    /// `#[doc(hidden)] #[allow(clippy::needless_borrow)]`
    attrs: TokenStream,
    /// `__vespera_value:`
    value: TokenStream,
    /// `__vespera_context:`
    context: TokenStream,
    /// `-> ::garde::Result`
    returns: TokenStream,
    /// `if let Err(__vespera_error) =`
    guard: TokenStream,
    /// `(__vespera_value, __vespera_context)`
    call: TokenStream,
    /// `{ return Err(__vespera_error); } Ok(())`
    tail: TokenStream,
}

impl Frame {
    fn new() -> Self {
        Self {
            paste: quote!(__vespera_rule_fn!),
            attrs: quote!(#[doc(hidden)] #[allow(clippy::needless_borrow)]),
            value: quote!(__vespera_value:),
            context: quote!(__vespera_context:),
            returns: quote!(-> ::garde::Result),
            guard: quote!(if let ::core::result::Result::Err(__vespera_error) =),
            call: quote!((__vespera_value, __vespera_context)),
            tail: quote! {
                {
                    return ::core::result::Result::Err(__vespera_error);
                }
                ::core::result::Result::Ok(())
            },
        }
    }

    fn item(&self, rule: &RuleFn) -> TokenStream {
        let Self {
            paste,
            attrs,
            value: value_param,
            context: context_param,
            returns,
            guard,
            call,
            tail,
        } = self;
        let RuleFn {
            name,
            vis,
            value,
            context,
            rule,
            ..
        } = rule;
        let name = syn::Ident::new(name, Span::call_site());
        quote! {
            #paste {
                #attrs
                #vis fn #name(#value_param #value, #context_param #context,) #returns {
                    #guard (#rule) #call #tail
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// The functions are associated functions of the type itself, with its
    /// generics and bounds, so a rule reads `Self`, the parameters and the
    /// module's names as it does in garde's impl.
    #[test]
    fn the_functions_of_a_generic_struct() {
        let input: syn::DeriveInput = syn::parse_quote! {
            #[garde(context(Limits as limits))]
            pub struct Page<'a, T: Clone, const N: usize = 3>
            where
                T: Bounded,
            {
                #[garde(custom(|v: &Vec<T>, c: &Limits| Self::check(v, c.max, N)), custom(checks::non_empty))]
                pub items: Vec<T>,
                #[garde(inner(custom(|v: &char, _: &Limits| letter(*v))))]
                pub(super) r#type: &'a str,
                #[garde(length(max = 5))]
                title: String,
            }
        };
        let (tokens, names) = emit(&input);
        assert_eq!(
            names,
            [
                "__vespera_garde_items_0",
                "__vespera_garde_items_1",
                "__vespera_garde_type_0"
            ]
        );
        let file: syn::File = syn::parse2(tokens).unwrap();
        insta::assert_snapshot!("rule_fns_of_a_generic_struct", prettyplease::unparse(&file));
    }

    /// Nothing is written for a type without such a rule, so its derive
    /// expands to the tokens it always did.
    #[rstest]
    #[case::no_rule(syn::parse_quote!(struct S { #[garde(length(max = 3))] n: String, m: u8 }))]
    #[case::rule_reads_a_field(
        syn::parse_quote!(struct S { #[garde(custom(|v, _| check(v, m)))] n: u8, #[garde(skip)] m: u8 })
    )]
    #[case::tuple(syn::parse_quote!(struct S(#[garde(custom(check))] u8);))]
    #[case::unit(syn::parse_quote!(struct S;))]
    #[case::enumeration(syn::parse_quote!(enum E { A { #[garde(custom(check))] n: u8 } }))]
    fn nothing_for_other_types(#[case] input: syn::DeriveInput) {
        let (tokens, names) = emit(&input);
        assert!(tokens.is_empty() && names.is_empty());
    }

    /// The derive records what it wrote, and appends it to its expansion.
    #[test]
    fn the_derive_records_its_functions() {
        let input: syn::DeriveInput = syn::parse_quote! {
            pub struct RuleFnsRecorded {
                #[garde(custom(check))]
                pub n: usize,
            }
        };
        let (metadata, expanded) = crate::schema_impl::process_derive_schema(&input);
        assert_eq!(metadata.unwrap().rule_fns, ["__vespera_garde_n_0"]);
        assert!(expanded.to_string().ends_with(&emit(&input).0.to_string()));
    }

    /// A derive that is refused still writes the functions: a `schema_type!`
    /// DTO reads the struct from its file and names them, and would add an
    /// E0599 per rule to the one error.
    #[test]
    fn a_refused_derive_still_writes_the_functions() {
        let input: syn::DeriveInput = syn::parse_quote! {
            pub struct RuleFnsRefused {
                #[schema(min_length = "three")]
                #[garde(custom(check))]
                pub n: String,
            }
        };
        let (metadata, expanded) = crate::schema_impl::process_derive_schema(&input);
        assert!(metadata.is_none());
        let expanded = expanded.to_string();
        assert!(expanded.contains("compile_error"), "{expanded}");
        assert!(expanded.ends_with(&emit(&input).0.to_string()));
    }
}
