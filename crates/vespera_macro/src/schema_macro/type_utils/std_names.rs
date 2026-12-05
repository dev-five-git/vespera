//! The std-library names every module resolves without an import (the std
//! prelude and the std crates). A type written in one module and copied to
//! another keeps them bare, and a storage-fallback check judges them as
//! resolved (R25-SM3-01, R58-SM4-M1, R58-SM4-L1).

/// A root or prelude name every module resolves the way the std library does,
/// with no import at the call site (R25-SM3-01): the std crates and the
/// `std` prelude's traits and functions a serde path names (`Default::default`).
pub fn is_std_resolved(name: &str) -> bool {
    matches!(
        name,
        "std"
            | "core"
            | "alloc"
            | "Default"
            | "Clone"
            | "Copy"
            | "Drop"
            | "From"
            | "Into"
            | "TryFrom"
            | "TryInto"
            | "AsRef"
            | "AsMut"
            | "Iterator"
            | "IntoIterator"
            | "Extend"
            | "FromIterator"
            | "ToOwned"
            | "ToString"
            | "PartialEq"
            | "PartialOrd"
            | "Eq"
            | "Ord"
            | "Send"
            | "Sync"
            | "Sized"
            | "Unpin"
            | "Fn"
            | "FnMut"
            | "FnOnce"
            | "drop"
            | "String"
            | "Some"
            | "None"
            | "Ok"
            | "Err"
            // The std prelude's const fns since Rust 1.80 (the MSRV is 1.88):
            // `[u8; size_of::<u64>()]` names nothing the call site must import
            // (SM4-L2, round 38).
            | "size_of"
            | "size_of_val"
            | "align_of"
            | "align_of_val"
    )
}

/// A std type-only constructor: the name of a generic type whose type
/// arguments are types, never a const (`Option<Foo>` takes a type even when a
/// glob supplies a const `Foo`; R98-SM4-L1).
pub fn is_std_type_constructor(name: &str) -> bool {
    matches!(
        name,
        "Option"
            | "Vec"
            | "VecDeque"
            | "Box"
            | "Rc"
            | "Arc"
            | "Cell"
            | "RefCell"
            | "Mutex"
            | "RwLock"
            | "HashMap"
            | "HashSet"
            | "BTreeMap"
            | "BTreeSet"
            | "Result"
            | "Cow"
            | "PhantomData"
    )
}

/// A crate every module reaches by its bare name (`std::collections::HashMap`,
/// `::core::option::Option`) without an import of its own (R99-SM4-1).
pub fn is_std_root(name: &str) -> bool {
    matches!(name, "std" | "core" | "alloc")
}
