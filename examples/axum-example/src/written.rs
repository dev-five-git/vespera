//! A macro that writes a route handler, for the route files that call it.
//! Compiled for the unit tests only, like the one that does.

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
