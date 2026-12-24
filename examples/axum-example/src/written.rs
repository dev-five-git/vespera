//! Macros that write route handlers, for the route files that call them.
//! Compiled for the unit tests only, like the ones that do.

/// The handler `$name` for `GET $path`, which answers `$text`.
macro_rules! answer {
    ($name:ident, $path:literal, $text:literal) => {
        #[vespera::route(get, path = $path)]
        pub async fn $name() -> Answer {
            $text
        }
    };
}
pub(crate) use answer;

/// The handlers of a model, under names of the macro's own. `list` is given nothing: the
/// other one of the call tells where it is.
macro_rules! crud {
    ($model:ident) => {
        use crate::routes::written::Answer;

        #[vespera::route(get)]
        pub async fn list() -> Answer {
            NAME
        }

        #[vespera::route(get, path = "/{id}")]
        pub async fn one(
            vespera::axum::extract::Path(id): vespera::axum::extract::Path<u32>,
        ) -> String {
            format!("{NAME} {}", $model { id }.id)
        }

        const NAME: &str = stringify!($model);
    };
}
pub(crate) use crud;
