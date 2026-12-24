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

/// Two handlers the call names. A `tt` that is handed on to another macro is said to stand
/// in this one: the path of the second handler tells where they are.
macro_rules! handed_on {
    ($alone:tt, $told:tt, $path:literal) => {
        crate::written::handed_on!(@write $alone, $told, $path);
    };
    (@write $alone:tt, $told:tt, $path:literal) => {
        #[vespera::route(get)]
        pub async fn $alone() -> Answer {
            stringify!($alone)
        }

        #[vespera::route(get, path = $path)]
        pub async fn $told() -> Answer {
            stringify!($told)
        }
    };
}
pub(crate) use handed_on;

/// The handler `$name` and one the call gives nothing of: the name tells where it is.
macro_rules! beside {
    ($name:ident) => {
        #[vespera::route(get, path = "/beside")]
        pub async fn beside() -> Answer {
            "beside"
        }

        #[vespera::route(get, path = "/named")]
        pub async fn $name() -> Answer {
            "named"
        }
    };
}
pub(crate) use beside;
