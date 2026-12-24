//! What the functions of a module return, as plain data.
//!
//! A `#[serde(default = "path")]` is documented from the body of its function. The `syn`
//! items of a file cannot outlive the expansion that parsed them (they hold compiler-bridge
//! handles, see `file_cache`), so a lookup that read them parsed files for every such field:
//! the struct's own up to twice, then each one on the way to a function of another module.
//! One walk per file content and one per module keep what all of their functions return.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use super::{ident_name, qualifier_names_module};
use crate::openapi_generator::extract_default_value_from_function;
use crate::schema_macro::cfg_eval::compiled_out;
use crate::schema_macro::crate_layout::{CrateLayout, crate_layout};
use crate::schema_macro::file_cache::{
    FileFingerprint, Tracked, TrackedMemo, get_file_fingerprint, get_parsed_file, tracked,
};
use crate::schema_macro::module_scope;

/// What a lookup of a name in one item list found. `Ambiguous` is a platform
/// twin pair the static cfg check cannot decide (R23-SM3): it resolves to
/// nothing, and the name is not searched for elsewhere.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Found<T = Option<serde_json::Value>> {
    Unique(T),
    Missing,
    Ambiguous,
}

impl Found {
    /// The literal value of a unique function (`None` when there is none).
    pub(super) fn into_value(self) -> Option<serde_json::Value> {
        match self {
            Self::Unique(value) => value,
            Self::Missing | Self::Ambiguous => None,
        }
    }
}

/// The functions of one item list that `#[cfg]` keeps, each with the value it returns
/// where that is a literal (`None` for any other body).
#[derive(Default)]
pub(super) struct Functions {
    /// The free functions by name. A name with several is `Ambiguous`.
    free: HashMap<String, Found>,
    /// The functions of the inherent `impl`s: the path of the type as written there, the
    /// name, the value.
    associated: Vec<(Arc<[String]>, String, Option<serde_json::Value>)>,
    /// The `mod` items by name. One of another file (`mod x;`) has no items here.
    modules: HashMap<String, Found<Option<Self>>>,
}

/// Adds `item`, which makes a name that is there already `Ambiguous`.
fn add<T>(items: &mut HashMap<String, Found<T>>, name: &syn::Ident, item: T) {
    items
        .entry(ident_name(name))
        .and_modify(|found| *found = Found::Ambiguous)
        .or_insert(Found::Unique(item));
}

impl Functions {
    pub(super) fn of(items: Vec<syn::Item>) -> Self {
        let mut functions = Self::default();
        for item in items {
            match item {
                syn::Item::Fn(function) if !compiled_out(&function.attrs) => {
                    let value = extract_default_value_from_function(&function);
                    add(&mut functions.free, &function.sig.ident, value);
                }
                syn::Item::Mod(module) if !compiled_out(&module.attrs) => {
                    let inner = module.content.map(|(_, items)| Self::of(items));
                    add(&mut functions.modules, &module.ident, inner);
                }
                syn::Item::Impl(block) if block.trait_.is_none() && !compiled_out(&block.attrs) => {
                    functions.add_inherent(block);
                }
                _ => {}
            }
        }
        functions
    }

    fn add_inherent(&mut self, block: syn::ItemImpl) {
        let syn::Type::Path(syn::TypePath {
            qself: None, path, ..
        }) = *block.self_ty
        else {
            return;
        };
        let owner = path
            .segments
            .iter()
            .map(|segment| ident_name(&segment.ident));
        let owner: Arc<[String]> = owner.collect();
        for item in block.items {
            if let syn::ImplItem::Fn(function) = item
                && !compiled_out(&function.attrs)
            {
                let name = ident_name(&function.sig.ident);
                let value = extract_default_value_from_function(&syn::ItemFn {
                    attrs: Vec::new(),
                    vis: function.vis,
                    modifiers: function.modifiers,
                    sig: function.sig,
                    block: Box::new(function.block),
                });
                self.associated.push((Arc::clone(&owner), name, value));
            }
        }
    }

    /// The free function `name`.
    pub(super) fn free(&self, name: &str) -> Found {
        self.free.get(name).cloned().unwrap_or(Found::Missing)
    }

    /// The function `name` the type `owner` of this module, whose path is `here`, has of an
    /// inherent `impl` among these items. The type is written there `impl Owner`,
    /// `impl<T> Owner<T>` or `impl self::Owner`, or in a qualified spelling whose
    /// leading segments name `here` itself (`impl crate::m::Owner` inside `m`,
    /// `impl super::m::Owner` inside `m`, `impl crate::Owner` at the root). Another
    /// type that only shares the last segment (`impl other::Owner`, or `impl
    /// super::Owner` inside `m`, which is the crate root's type) is not the owner
    /// (R97-SM0-L1, R98-SM0-1).
    pub(super) fn associated(
        &self,
        owner: &str,
        name: &str,
        here: impl Fn() -> Vec<String>,
    ) -> Found {
        let mut found = self.associated.iter().filter(|(path, function, _)| {
            function == name
                && path.split_last().is_some_and(|(last, qualifier)| {
                    last == owner
                        && (qualifier.is_empty() || qualifier_names_module(qualifier, &here()))
                })
        });
        match (found.next(), found.next()) {
            (None, _) => Found::Missing,
            (Some((.., value)), None) => Found::Unique(value.clone()),
            (Some(_), Some(_)) => Found::Ambiguous,
        }
    }

    /// The items of the inline module `chain` below these. A `#[cfg]`-disabled
    /// twin module of the same name is skipped, as the module chain is (R25-SM0-M1):
    /// the struct is resolved in the active twin, so its function must be too. Two
    /// active twins resolve to nothing, not to whichever comes first (R27-SM0-L1).
    pub(super) fn inline(&self, chain: &[String]) -> Found<&Self> {
        let mut module = self;
        for name in chain {
            module = match module.modules.get(name) {
                Some(Found::Unique(Some(inner))) => inner,
                Some(Found::Ambiguous) => return Found::Ambiguous,
                _ => return Found::Missing,
            };
        }
        Found::Unique(module)
    }
}

/// The functions of the files a derive asked for one of, at the fingerprint they were read.
static FILES: LazyLock<Mutex<HashMap<PathBuf, (FileFingerprint, Arc<Functions>)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The functions of `file` when a derive has asked for them since it changed.
pub(super) fn known(file: &Path) -> Option<Arc<Functions>> {
    let fingerprint = get_file_fingerprint(file)?;
    let files = FILES.lock().unwrap_or_else(PoisonError::into_inner);
    let (_, functions) = files.get(file).filter(|(read, _)| *read == fingerprint)?;
    Some(Arc::clone(functions))
}

/// The functions of `file`, [`known`] from then on; `None` when it cannot be read or parsed.
pub(super) fn read(file: &Path) -> Option<Arc<Functions>> {
    let fingerprint = get_file_fingerprint(file)?;
    let functions = Arc::new(Functions::of(get_parsed_file(file)?.items));
    FILES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(file.to_path_buf(), (fingerprint, Arc::clone(&functions)));
    Some(functions)
}

/// [`of_module`]'s answers, each while the files it read are unchanged.
type Modules = TrackedMemo<(Option<CrateLayout>, Vec<String>), Option<Rc<Functions>>>;

thread_local! {
    static MODULES: RefCell<Modules> = RefCell::new(TrackedMemo::new());
}

/// The functions of the crate module `module` (`crate::..`), found through the module
/// tree; `None` when it has no such module.
pub(super) fn of_module(module: &[String]) -> Option<Rc<Functions>> {
    let key = (crate_layout(), module.to_vec());
    let known = MODULES.with(|memo| memo.borrow_mut().get(&key));
    known.unwrap_or_else(|| {
        let (functions, read) =
            tracked(|| Some(Rc::new(Functions::of(module_scope::module_items(module)?))));
        let entry = Tracked::of(functions.clone(), read);
        MODULES.with(|memo| memo.borrow_mut().insert(key, entry));
        functions
    })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::json;

    use super::*;

    fn functions(source: &str) -> Functions {
        Functions::of(syn::parse_file(source).expect("valid source").items)
    }

    fn chain(modules: &[&str]) -> Vec<String> {
        modules.iter().map(ToString::to_string).collect()
    }

    /// Every way a name can stand in an item list: one active function, literal or not, a
    /// raw name, a disabled twin, an undecided pair, no function.
    #[rstest]
    #[case::literal("literal", Found::Unique(Some(json!(1))))]
    #[case::raw("type", Found::Unique(Some(json!(2))))]
    #[case::raw_spelling("r#type", Found::Missing)]
    #[case::computed("computed", Found::Unique(None))]
    #[case::one_active_twin("kept", Found::Unique(Some(json!(3))))]
    #[case::undecided_twins("twin", Found::Ambiguous)]
    #[case::three_twins("many", Found::Ambiguous)]
    #[case::disabled("gone", Found::Missing)]
    #[case::of_an_inline_module("nested", Found::Missing)]
    #[case::of_a_type("own", Found::Missing)]
    #[case::absent("absent", Found::Missing)]
    fn a_free_function_is_found_by_its_name(#[case] name: &str, #[case] expected: Found) {
        let found = functions(
            r#"fn literal() -> u32 { 1 }
            fn r#type() -> u32 { 2 }
            fn computed() -> u32 { compute() }
            #[cfg(any())] fn kept() -> u32 { 0 }
            #[cfg(all())] fn kept() -> u32 { 3 }
            #[cfg(unix)] fn twin() -> u32 { 4 }
            #[cfg(windows)] fn twin() -> u32 { 5 }
            #[cfg(unix)] fn many() {}
            #[cfg(windows)] fn many() {}
            #[cfg(target_os = "wasi")] fn many() {}
            #[cfg(any())] fn gone() -> u32 { 6 }
            mod inner { fn nested() -> u32 { 7 } }
            struct Own;
            impl Own { fn own() -> u32 { 8 } }"#,
        );
        assert_eq!(found.free(name), expected);
    }

    #[rstest]
    #[case::the_file_itself(&[], Found::Unique(Some(json!(1))))]
    #[case::one_down(&["inner"], Found::Unique(Some(json!(2))))]
    #[case::two_down(&["inner", "deep"], Found::Unique(Some(json!(3))))]
    #[case::raw(&["type"], Found::Unique(Some(json!(4))))]
    #[case::one_active_twin(&["kept"], Found::Unique(Some(json!(5))))]
    #[case::undecided_twins(&["dup"], Found::Ambiguous)]
    #[case::below_undecided_twins(&["dup", "inner"], Found::Ambiguous)]
    #[case::twins_in_two_files(&["split"], Found::Ambiguous)]
    #[case::of_another_file(&["other"], Found::Missing)]
    #[case::absent(&["inner", "absent"], Found::Missing)]
    fn an_inline_module_is_found_by_its_chain(#[case] modules: &[&str], #[case] expected: Found) {
        let found = functions(
            "fn f() -> u32 { 1 }
            mod inner { fn f() -> u32 { 2 } mod deep { fn f() -> u32 { 3 } } }
            mod r#type { fn f() -> u32 { 4 } }
            #[cfg(any())] mod kept { fn f() -> u32 { 0 } }
            mod kept { fn f() -> u32 { 5 } }
            #[cfg(unix)] mod dup { fn f() -> u32 { 6 } }
            #[cfg(windows)] mod dup { fn f() -> u32 { 7 } }
            #[cfg(unix)] mod split;
            #[cfg(windows)] mod split { fn f() -> u32 { 8 } }
            mod other;",
        );
        let value = match found.inline(&chain(modules)) {
            Found::Unique(module) => module.free("f"),
            Found::Missing => Found::Missing,
            Found::Ambiguous => Found::Ambiguous,
        };
        assert_eq!(value, expected);
    }

    #[rstest]
    #[case::own("Own", "own", Found::Unique(Some(json!(1))))]
    #[case::generic("Own", "generic", Found::Unique(Some(json!(2))))]
    #[case::of_its_module("Own", "qualified", Found::Unique(Some(json!(3))))]
    #[case::computed("Own", "computed", Found::Unique(None))]
    #[case::one_active_twin("Own", "kept", Found::Unique(Some(json!(4))))]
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
        let found = functions(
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
        assert_eq!(
            found.associated(owner, name, || chain(&["crate", "m"])),
            expected
        );
    }

    /// What a file was read to hold is known until it changes; one that does not parse has
    /// no functions.
    #[test]
    fn a_file_is_known_while_it_is_unchanged() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("defaults.rs");
        std::fs::write(&file, "fn count() -> i32 { 42 }").unwrap();
        crate::schema_macro::file_cache::bump_epoch();
        assert!(known(&file).is_none(), "nothing asked yet");
        let first = read(&file).expect("the file parses");
        assert_eq!(first.free("count"), Found::Unique(Some(json!(42))));
        assert!(known(&file).is_some_and(|known| Arc::ptr_eq(&first, &known)));
        std::fs::write(&file, "fn count() -> i64 { 1_000 }").unwrap();
        crate::schema_macro::file_cache::bump_epoch();
        assert!(known(&file).is_none(), "the file changed");
        let second = read(&file).expect("the file parses");
        assert_eq!(second.free("count"), Found::Unique(Some(json!(1000))));
        std::fs::write(&file, "fn ((\n").unwrap();
        crate::schema_macro::file_cache::bump_epoch();
        assert!(read(&file).is_none() && known(&file).is_none());
    }
}
