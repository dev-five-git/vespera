//! Macros that name the types they write.

macro_rules! page {
    ($name:literal, $($field:ident: $ty:ty),*) => {
        #[derive(Clone, serde::Serialize, serde::Deserialize, vespera::Schema)]
        #[schema(name = $name)]
        pub struct Page {
            pub no: u32,
            $(pub $field: $ty,)*
        }
    };
}
pub(crate) use page;

macro_rules! dto {
    ($model:ty, $name:literal) => {
        vespera::schema_type!(Dto from $model, omit = ["secret"], name = $name);
    };
}
pub(crate) use dto;

/// The schema of a type, as JSON.
macro_rules! schema_of {
    ($ty:ty) => {
        serde_json::to_value(vespera::schema!($ty)).unwrap()
    };
}
pub(crate) use schema_of;
