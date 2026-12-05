//! A bare `Map` imported from serde_json in one module does not exempt the user
//! `Map` that another module's derive names (R100-SCOPE-5): that field needs the
//! `Schema` impl of its own `Map`.
pub mod json {
    use vespera::Schema;
    use vespera::serde_json::Map;

    #[derive(Schema)]
    pub struct Settings {
        pub extra: Map<String, u8>,
    }
}

pub mod user {
    use vespera::Schema;

    pub struct Map {
        pub x: u8,
    }

    #[derive(Schema)]
    pub struct Page {
        pub m: Map,
    }
}

fn main() {}
