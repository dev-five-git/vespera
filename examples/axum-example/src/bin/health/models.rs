pub mod queue {
    #[derive(serde::Serialize, vespera::Schema)]
    #[schema(name = "Queue")]
    pub struct Model {
        pub waiting: u32,
    }
}

pub mod worker {
    #[derive(serde::Serialize, vespera::Schema)]
    #[schema(name = "Worker")]
    pub struct Model {
        pub busy: bool,
    }
}
