//! Same-file relation override: explicitly listed route-local DTOs replace
//! single-value relation schemas without changing handler construction code
//! (see README "Same-File Relation Adapters").

use crate::gather::Gather as _;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use proc_macro2::TokenStream;
use quote::quote;

use super::cfg_eval::compiled_out;
use super::crate_layout::{CrateLayout, crate_layout};
use super::default_checks::default_check;
use super::field_attrs::field_cfgs;
use super::file_cache::{self, Tracked, TrackedMemo};
use super::module_scope::{Resolved, module_struct, readable_from, resolve_name, segment_ident};
use super::seaorm::RelationFieldInfo;
use super::transformation::{rebuild_serde_attrs, serde_key};
use crate::metadata::StructMetadata;
use crate::parser::strip_raw_prefix_owned;

mod adapter_ref;
mod derives;
mod unresolved;

#[cfg(test)]
pub(super) struct __VesperaSameFileLookupFixture {
    value: i32,
}

/// Same-file adapter fixture: the storage holds a different struct of this
/// name, which the adapter lookup must not pick.
#[cfg(test)]
pub(super) struct __VesperaAdapterFixture {
    id: i32,
    name: String,
}

/// Why a `relation_adapters` entry names no usable struct.
#[derive(Debug)]
enum NoAdapter {
    /// Neither the call-site file nor the storage has the name.
    Missing,
    /// The call-site file's struct does not derive `Schema`.
    Underived,
    /// The stored definition does not parse.
    Unparsed(syn::Error),
}

/// The struct a `relation_adapters` entry names, with the storage entry it was
/// taken from (`None`: the call-site file's own). The definition is parsed
/// here, once for every question about it.
///
/// The call-site file's definition wins only when it derives `Schema` (the
/// route-local DTO the user listed); otherwise the crate-wide storage entry is
/// used (R21-SM3-01 corrects the earlier "file first" wording). The storage is
/// keyed by schema name, so a same-named `Schema` in another module must not
/// replace the listed DTO (its `#[schema(name = ..)]` / serde renames would be
/// lost).
///
/// A plain struct of that name in the file is no DTO (R20-SM3-01), and the
/// wrapper names it (`#dto_ident { .. }`): with the fields of the stored
/// `Schema` the expansion would not compile (E0560), so it is refused unless
/// both are one text (R21-SM3-02). It is refused with nothing stored too: it has
/// no component to `$ref`, the wrapper would dangle (R34-SM3-M1).
fn choose_same_file<'a>(
    file_definition: Option<&str>,
    stored: Option<&'a StructMetadata>,
) -> Result<(syn::ItemStruct, Option<&'a StructMetadata>), NoAdapter> {
    if let Some(definition) = file_definition {
        if let Ok(item) = file_cache::parse_struct_cached(definition)
            && derives::derives_schema(&item.attrs)
        {
            return Ok((item, None));
        }
        if stored.is_none_or(|stored| stored.definition != definition) {
            return Err(NoAdapter::Underived);
        }
    }
    let stored = stored.ok_or(NoAdapter::Missing)?;
    file_cache::parse_struct_cached(&stored.definition)
        .map(|item| (item, Some(stored)))
        .map_err(NoAdapter::Unparsed)
}

/// The definition of `struct_name` in the macro call-site file.
fn same_file_definition(struct_name: &str) -> Option<String> {
    let site = crate::schema_macro::crate_layout::expansion_site();
    let file_path = site.map(|site| site.file().to_path_buf());
    #[cfg(test)]
    let file_path = file_path.or_else(|| {
        Some(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("src")
                .join("schema_macro")
                .join("same_file_override.rs"),
        )
    });
    file_cache::get_struct_definition(&file_path?, struct_name)
}

pub(super) fn related_model_type_from_schema_path(schema_path: &TokenStream) -> Option<syn::Type> {
    // Map a schema path (`…::UserSchema`) to its model path (`…::UserModel`)
    // by renaming ONLY the final path segment's identifier.  The previous
    // `to_string().replace("Schema", "Model")` rewrote EVERY "Schema"
    // substring in the whole path string, so a *module* segment that itself
    // contained "Schema" (e.g. `crate::SchemaStore::UserSchema`) was silently
    // corrupted into `crate::ModelStore::UserModel`, producing a dangling /
    // wrong `From<Model>` target.  Parsing to a `TypePath` and editing only
    // the last segment keeps every module segment verbatim and preserves any
    // generic arguments on the segment.
    let mut type_path: syn::TypePath = syn::parse2(schema_path.clone()).ok()?;
    let last = type_path.path.segments.last_mut()?;
    // Only the `Schema` SUFFIX names the DTO: `FooSchemaBarSchema` is the
    // DTO of `FooSchemaBarModel`, not `FooModelBarModel`.
    // R83-SM3-L1: the `r#` prefix of a raw ident (`r#type`) is dropped before
    // renaming, and the result is rebuilt by `segment_ident` (raw for a
    // keyword): `Ident::new("r#type")` panicked the proc macro.
    let ident = strip_raw_prefix_owned(last.ident.to_string());
    let renamed = ident.strip_suffix("Schema").map_or_else(
        || ident.replace("Schema", "Model"),
        |stem| format!("{stem}Model"),
    );
    last.ident = segment_ident(&renamed);
    Some(syn::Type::Path(type_path))
}

/// The adapter DTO's named fields.
pub(super) fn named_fields(struct_item: &syn::ItemStruct) -> syn::Result<Vec<&syn::Field>> {
    let syn::Fields::Named(fields_named) = &struct_item.fields else {
        return Err(syn::Error::new_spanned(
            struct_item,
            "same-file relation override DTO must be a named-field struct",
        ));
    };
    Ok(fields_named.named.iter().into_list())
}

/// `field: <source>.field[.clone()]` per DTO field, each behind the
/// field's own conditions ([`field_cfgs`]: a `cfg_attr(p, cfg(q))` too; a
/// field compiled out has no assignment).
fn field_assignments(
    fields: &[&syn::Field],
    source: &TokenStream,
    clone: bool,
) -> Vec<TokenStream> {
    let clone = clone.then(|| quote! { .clone() });
    fields
        .iter()
        .filter_map(|field| {
            let ident = field.ident.as_ref()?;
            let cfgs = field_cfgs(&field.attrs);
            Some(quote! { #(#cfgs)* #ident: #source.#ident #clone })
        })
        .into_list()
}

/// The deserialize proxy's fields: the DTO's types with their `serde` and
/// `doc` attributes, their conditions ([`field_cfgs`]) and the `serde`
/// items of a `cfg_attr`.
fn proxy_fields(fields: &[&syn::Field]) -> Vec<TokenStream> {
    fields
        .iter()
        .filter_map(|field| {
            let ident = field.ident.as_ref()?;
            let ty = &field.ty;
            let attrs = field.attrs.iter().filter(|attr| {
                let path = attr.path();
                path.is_ident("serde") || path.is_ident("doc")
            });
            let cfgs = field_cfgs(&field.attrs);
            let cfg_serde = cfg_attr_serde(&field.attrs, |_, _| true);
            Some(quote! {
                #(#cfgs)*
                #(#attrs)*
                #(#cfg_serde)*
                #ident: #ty
            })
        })
        .into_list()
}

/// `#[cfg_attr(pred, serde(..), ..)]` of `attrs` reduced to the `serde`
/// items `keep` accepts (`rename_all` / `rename` must reach the proxy: it
/// otherwise reads other names than the DTO writes). A nested
/// `cfg_attr(q, serde(..))` is judged under `all(pred, q)` (R48-SM3-L1); the
/// kept items of one predicate share one `cfg_attr`.
fn cfg_attr_serde(
    attrs: &[syn::Attribute],
    mut keep: impl FnMut(&super::cfg_eval::Predicate, &syn::Meta) -> bool,
) -> Vec<TokenStream> {
    use super::cfg_eval::{Predicate, cfg_attr_metas};
    use syn::punctuated::Punctuated;
    // `(predicate text, predicate, items)` per distinct predicate, first seen first.
    let mut groups: Vec<(String, Predicate, Vec<syn::Meta>)> = Vec::new();
    for (predicate, meta) in cfg_attr_metas(attrs) {
        if !meta.path().is_ident("serde") {
            continue;
        }
        let Ok(items) = meta.require_list().and_then(|list| {
            list.parse_args_with(Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
        }) else {
            continue;
        };
        let kept: Vec<syn::Meta> = items
            .into_iter()
            .filter(|item| keep(&predicate, item))
            .into_list();
        let key = quote!(#predicate).to_string();
        if let Some(group) = groups.iter_mut().find(|group| group.0 == key) {
            group.2.extend(kept);
        } else {
            groups.push((key, predicate, kept));
        }
    }
    groups
        .into_iter()
        .filter(|(_, _, items)| !items.is_empty())
        .map(|(_, predicate, items)| quote! { #[cfg_attr(#predicate, serde(#(#items),*))] })
        .into_list()
}

/// The string value of a `key = "..."` serde item, parsed as `T`.
fn serde_value<T: syn::parse::Parse>(meta: &syn::Meta) -> Option<T> {
    let syn::Meta::NameValue(syn::MetaNameValue {
        value:
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(lit),
                ..
            }),
        ..
    }) = meta
    else {
        return None;
    };
    lit.parse().ok()
}

/// How the DTO's container serde attributes shape the wrapper's
/// `Deserialize`.
#[derive(Default)]
struct DtoSerde {
    /// The container attributes the proxy repeats (renames, tags,
    /// `deny_unknown_fields`, ...).
    proxy_attrs: Vec<TokenStream>,
    /// `from = "T"` / `try_from = "T"`: deserialize `T`, then convert.
    convert_from: Option<(bool, syn::Type)>,
    /// `default` / `default = "path"`: the expression building the DTO's
    /// default.
    default: Option<TokenStream>,
}

/// Splits the DTO's container serde attributes: the conversion keys
/// (`from` / `try_from` / `default`) are honoured by the generated code;
/// the keys whose impls the proxy cannot have (`into`, `bound`, `remote`)
/// are dropped.
fn dto_serde(dto_struct: &syn::ItemStruct) -> DtoSerde {
    let mut serde = DtoSerde::default();
    let dto_ident = &dto_struct.ident;
    let attrs = rebuild_serde_attrs(&dto_struct.attrs, |meta| {
        !take_conversion_key(&mut serde, dto_ident, meta)
            && !matches!(serde_key(meta).as_str(), "into" | "bound" | "remote")
    });
    serde.proxy_attrs = attrs;
    // A `cfg_attr` conversion key is honoured when its predicate is statically
    // active (R34-SM3-L2). An undecided one never gets here: the adapter is
    // refused first (`adapter_ref::reject_undecided_cfg_attr`, SM35-3-L2).
    let cfg_serde = cfg_attr_serde(&dto_struct.attrs, |predicate, meta| {
        if super::cfg_eval::statically_active(predicate)
            && take_conversion_key(&mut serde, dto_ident, meta)
        {
            return false;
        }
        !matches!(
            serde_key(meta).as_str(),
            "from" | "try_from" | "default" | "into" | "bound" | "remote"
        )
    });
    serde.proxy_attrs.extend(cfg_serde);
    serde
}

/// Honours the conversion key `meta` names (`from` / `try_from` / `default`)
/// into `serde`: `true` when `meta` is one of them, whose code then replaces
/// the proxy's own.
fn take_conversion_key(serde: &mut DtoSerde, dto_ident: &syn::Ident, meta: &syn::Meta) -> bool {
    match serde_key(meta).as_str() {
        key @ ("from" | "try_from") => {
            if let Some(ty) = serde_value::<syn::Type>(meta) {
                serde.convert_from = Some((key == "try_from", ty));
            }
            true
        }
        "default" => {
            serde.default = Some(serde_value::<syn::ExprPath>(meta).map_or_else(
                || quote! { <#dto_ident as ::core::default::Default>::default() },
                |path| quote! { #path() },
            ));
            true
        }
        _ => false,
    }
}

fn explicit_adapter_struct(
    field_name: &str,
    adapter_name: &syn::Ident,
    schema_storage: &HashMap<String, StructMetadata>,
) -> syn::Result<(String, String, syn::ItemStruct)> {
    let dto_name = adapter_name.to_string();
    let in_file = same_file_definition(&dto_name);
    let stored = super::storage_entry(schema_storage, &dto_name);
    let (dto_struct, stored) = choose_same_file(in_file.as_deref(), stored).map_err(|refused| {
        let message = match refused {
            NoAdapter::Missing => format!(
                "schema_type!: relation field `{field_name}` explicitly requested adapter `{dto_name}`, but no same-file struct named `{dto_name}` was found"
            ),
            NoAdapter::Underived => format!(
                "schema_type!: relation field `{field_name}` explicitly requested adapter `{dto_name}`, but the call-site struct `{dto_name}` does not derive `Schema`, so its fields would come from another `{dto_name}`; derive `Schema` on the call-site struct or rename the adapter"
            ),
            NoAdapter::Unparsed(e) => format!(
                "schema_type!: relation field `{field_name}` adapter `{dto_name}`: its stored definition does not parse: {e}"
            ),
        };
        syn::Error::new_spanned(adapter_name, message)
    })?;
    adapter_ref::reject_generic_adapter(field_name, adapter_name, &dto_struct)?;
    adapter_ref::reject_undecided_cfg_attr(field_name, adapter_name, &dto_struct)?;
    let schema_ref_name = adapter_ref::schema_ref_name(stored, &dto_struct, &dto_name);
    // A storage-fallback DTO (declared in another module) has its field types
    // and serde function paths copied verbatim into this call-site proxy: a
    // name only the DTO's own module resolves would not compile here
    // (R23-SM3-02).
    // Its fields must also be readable here: the wrapper builds the DTO with a
    // struct literal (R29-SM3-L2, checked with the names in `unresolved`).
    if in_file.is_none() {
        unresolved::check_storage_fallback(
            field_name,
            adapter_name,
            &dto_name,
            &dto_struct,
            stored
                .and_then(super::file_lookup::storage_module_path)
                .as_deref(),
        )?;
    }
    Ok((dto_name, schema_ref_name, dto_struct))
}

fn explicit_adapter_model_type(
    field_name: &str,
    adapter_name: &syn::Ident,
    dto_name: &str,
    rel_info: &RelationFieldInfo,
) -> syn::Result<syn::Type> {
    related_model_type_from_schema_path(&rel_info.schema_path).ok_or_else(|| syn::Error::new_spanned(adapter_name, format!("schema_type!: relation field `{field_name}` explicitly requested adapter `{dto_name}`, but the related model type could not be resolved from its schema path")))
}

/// The fields of a related model the build keeps, each with whether the call site
/// reads it.
type ModelFields = HashMap<String, bool>;

/// The fields of the related model `model_ty` names, read from the crate's module
/// tree; `None` when the tree does not hold it. Every adapter of a model asks, in
/// every DTO that has the relation: the answer is kept while the files it was read
/// from are unchanged.
fn related_model_fields(model_ty: &syn::Type) -> Option<Rc<ModelFields>> {
    type Key = (Option<CrateLayout>, Vec<String>, Option<Vec<String>>);
    thread_local! {
        static MODELS: RefCell<TrackedMemo<Key, Option<Rc<ModelFields>>>> =
            RefCell::new(TrackedMemo::new());
    }
    let syn::Type::Path(path) = model_ty else {
        return None;
    };
    let names = path
        .path
        .segments
        .iter()
        .map(|segment| strip_raw_prefix_owned(segment.ident.to_string()));
    let call_site = crate::schema_macro::call_site_module();
    let key = (crate_layout(), names.into_list(), call_site);
    let kept = MODELS.with(|memo| memo.borrow_mut().get(&key));
    kept.unwrap_or_else(|| {
        let entry = Tracked::compute(|| read_model_fields(&key.1, key.2.as_deref()));
        let fields = entry.peek().clone();
        MODELS.with(|memo| memo.borrow_mut().insert(key, entry));
        fields
    })
}

/// [`related_model_fields`] of the model written `names` in the module `call_site`.
fn read_model_fields(names: &[String], call_site: Option<&[String]>) -> Option<Rc<ModelFields>> {
    let Resolved::Path(mut module) = resolve_name(names, call_site.unwrap_or_default()) else {
        return None;
    };
    let name = module.pop()?;
    let model = file_cache::parse_struct_cached(&module_struct(&module, &name)?).ok()?;
    let mut fields = ModelFields::new();
    for field in model
        .fields
        .iter()
        .filter(|field| !compiled_out(&field.attrs))
    {
        let name = field.ident.as_ref().map(ToString::to_string);
        let readable = readable_from(&field.vis, &module, call_site);
        // Of `#[cfg]` twins the first is the model's.
        fields.entry(name.unwrap_or_default()).or_insert(readable);
    }
    Some(Rc::new(fields))
}

/// Refuses an adapter whose `From<Model>` reads a DTO field the related model
/// does not have, or one the call site cannot read (R65-SM3-B3-L1): the
/// generated `source.field` would be a raw E0609 / E0616 inside the macro
/// output. A related model the module tree does not hold is left to rustc.
fn check_model_fields(
    field_name: &str,
    adapter_name: &syn::Ident,
    dto_name: &str,
    model_ty: &syn::Type,
    fields: &[&syn::Field],
) -> syn::Result<()> {
    let Some(model) = related_model_fields(model_ty) else {
        return Ok(());
    };
    // `named_fields` admits named fields only, so every field has an ident. A
    // field a known-false `cfg` removes is not read by the generated `From`
    // either, so the model need not have it (R66-S3-M1).
    let live = fields
        .iter()
        .filter(|field| !compiled_out(&field.attrs))
        .filter_map(|field| field.ident.as_ref());
    for ident in live {
        let problem = match model.get(&ident.to_string()) {
            None => format!("has no field `{ident}`"),
            Some(false) => format!("has a field `{ident}` that is not readable from this module"),
            Some(true) => continue,
        };
        return Err(syn::Error::new_spanned(
            adapter_name,
            format!(
                "schema_type!: relation field `{field_name}` adapter `{dto_name}` reads `{ident}` from the related model, which {problem}; make the adapter's field a field of the model, or declare the adapter in the model's module"
            ),
        ));
    }
    Ok(())
}

/// One [`default_check`] per field the proxy's `Deserialize` fills with
/// `Default::default()`: a Serialize-only adapter never had to provide `Default`
/// for it (R58-SM3-L1). `container_default` is whether the DTO carries a
/// container `default` (R60-SM5-L1).
fn default_checks(
    fields: &[&syn::Field],
    proxy_ident: &syn::Ident,
    container_default: bool,
) -> Vec<TokenStream> {
    fields
        .iter()
        .filter_map(|field| {
            let ty = &field.ty;
            default_check(
                proxy_ident,
                field.ident.as_ref()?,
                &field.attrs,
                &quote!(#ty),
                container_default,
            )
        })
        .into_list()
}

/// The wrapper's `Deserialize` body (and the proxy items it needs).
fn deserialize_items(
    dto_ident: &syn::Ident,
    proxy_ident: &syn::Ident,
    fields: &[&syn::Field],
    serde: &DtoSerde,
) -> (TokenStream, TokenStream) {
    if let Some((fallible, from_ty)) = &serde.convert_from {
        let read = quote! {
            let value = <Option<#from_ty> as serde::Deserialize>::deserialize(deserializer)?;
        };
        let body = if *fallible {
            quote! {
                #read
                value
                    .map(<#dto_ident as ::core::convert::TryFrom<#from_ty>>::try_from)
                    .transpose()
                    .map(Self)
                    .map_err(serde::de::Error::custom)
            }
        } else {
            quote! {
                #read
                ::core::result::Result::Ok(Self(
                    value.map(<#dto_ident as ::core::convert::From<#from_ty>>::from)
                ))
            }
        };
        return (body, TokenStream::new());
    }
    let proxy_fields = proxy_fields(fields);
    let proxy_to_dto = field_assignments(fields, &quote! { proxy }, false);
    let proxy_attrs = &serde.proxy_attrs;
    // A container `default` fills the missing fields from the DTO's default.
    let default_items = serde.default.as_ref().map(|dto_default| {
        let from_default = field_assignments(fields, &quote! { dto }, false);
        quote! {
            impl ::core::default::Default for #proxy_ident {
                fn default() -> Self {
                    let dto: #dto_ident = #dto_default;
                    Self {
                        #(#from_default),*
                    }
                }
            }
        }
    });
    let default_attr = default_items
        .is_some()
        .then(|| quote! { #[serde(default)] });
    let checks = default_checks(fields, proxy_ident, serde.default.is_some());
    let proxy = quote! {
        #[derive(serde::Deserialize)]
        #(#proxy_attrs)*
        #default_attr
        struct #proxy_ident {
            #(#proxy_fields),*
        }

        #default_items
        #(#checks)*
    };
    let body = quote! {
        let proxy = <Option<#proxy_ident> as serde::Deserialize>::deserialize(deserializer)?;
        ::core::result::Result::Ok(Self(proxy.map(|proxy| #dto_ident {
            #(#proxy_to_dto),*
        })))
    };
    (body, proxy)
}

pub(super) fn maybe_generate_same_file_relation_override(
    new_type_name: &syn::Ident,
    field_name: &str,
    adapter_name: &syn::Ident,
    rel_info: &RelationFieldInfo,
    schema_storage: &HashMap<String, StructMetadata>,
    derive_clone: bool,
) -> syn::Result<(TokenStream, TokenStream)> {
    let (dto_name, schema_ref_name, mut dto_struct) =
        explicit_adapter_struct(field_name, adapter_name, schema_storage)?;
    let dto_ident = adapter_name;
    // The proxy repeats the DTO's serde paths and field types, where `Self`
    // is the proxy (`Self::default_name`: E0599): spelled with the DTO.
    super::instantiate::name_self_in_types(&mut dto_struct);
    super::transformation::name_self_in_paths(&mut dto_struct, &dto_ident.clone().into());
    // The DTO name's length leads, then the DTO and the raw field name: the
    // Pascal-cased field (`billing_address` and `a_b` / `AB`) and an
    // unlengthed DTO (`OrderBilling` + `address` / `Order` + `billing_address`)
    // gave one ident twice in a module (R52-SMC3-L1).
    let type_name = crate::parser::strip_raw_prefix_owned(new_type_name.to_string());
    let field = crate::parser::strip_raw_prefix_owned(field_name.to_string());
    let wrapper_ident = syn::Ident::new(
        &format!("__Vespera{}_{type_name}_{field}_Relation", type_name.len()),
        proc_macro2::Span::call_site(),
    );
    let proxy_ident = syn::Ident::new(
        &format!("__Vespera{}_{type_name}_{field}_Proxy", type_name.len()),
        proc_macro2::Span::call_site(),
    );
    // B6: $ref the adapter DTO's own schema component (`schema_ref_name`, see
    // `adapter_ref`), not the base relation schema.

    let dto_doc_attrs: Vec<_> = dto_struct
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("doc"))
        .into_list();

    let fields = named_fields(&dto_struct)?;
    let clone_assignments = field_assignments(&fields, &quote! { dto }, true);
    // The DTO derives `Clone` only with `clone = true` (the default): a
    // wrapper `Clone` would need every adapter field to be `Clone` (E0277).
    let clone_impl = derive_clone.then(|| {
        quote! {
            impl Clone for #wrapper_ident {
                fn clone(&self) -> Self {
                    Self(self.0.as_ref().map(|dto| #dto_ident {
                        #(#clone_assignments),*
                    }))
                }
            }
        }
    });
    let model_ty = explicit_adapter_model_type(field_name, adapter_name, &dto_name, rel_info)?;
    check_model_fields(field_name, adapter_name, &dto_name, &model_ty, &fields)?;
    let from_model_assignments = field_assignments(&fields, &quote! { source }, false);
    let (deserialize_body, proxy_items) =
        deserialize_items(dto_ident, &proxy_ident, &fields, &dto_serde(&dto_struct));

    // Every impl is on the WRAPPER, never on the user's DTO: whether the DTO
    // derives `Clone` / `Deserialize` cannot be told reliably (a
    // `#[derive(Schema)]` storage entry has its derives stripped,
    // `#[derive(std::clone::Clone)]` / `serde::Deserialize` are paths), an
    // impl on a DTO that derives them is E0119, and so is a `From<Model>`
    // for a DTO two fields / two `schema_type!` calls adapt.
    let helpers = quote! {
        #(#dto_doc_attrs)*
        #[derive(serde::Serialize, vespera::Schema)]
        #[serde(transparent)]
        #[schema(ref = #schema_ref_name, nullable)]
        pub(crate) struct #wrapper_ident(pub Option<#dto_ident>);

        #clone_impl

        impl Default for #wrapper_ident {
            fn default() -> Self {
                Self(None)
            }
        }

        #proxy_items

        impl<'de> serde::Deserialize<'de> for #wrapper_ident {
            fn deserialize<D>(deserializer: D) -> ::core::result::Result<Self, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                #deserialize_body
            }
        }

        impl From<Option<#model_ty>> for #wrapper_ident {
            fn from(source: Option<#model_ty>) -> Self {
                Self(source.map(|source| #dto_ident {
                    #(#from_model_assignments),*
                }))
            }
        }
    };

    Ok((quote! { #wrapper_ident }, helpers))
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_round48;
#[cfg(test)]
mod tests_round57;
#[cfg(test)]
mod tests_round58;

#[cfg(test)]
mod tests_round59;
#[cfg(test)]
mod tests_round60;
#[cfg(test)]
mod tests_round65;
#[cfg(test)]
mod tests_round71;
#[cfg(test)]
mod tests_round83;
