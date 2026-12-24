#[derive(Clone, serde::Serialize, serde::Deserialize, vespera::Schema)]
pub struct Owner {
    pub name: String,
}

#[derive(Clone, serde::Serialize, serde::Deserialize, vespera::Schema)]
pub struct Member {
    pub level: u8,
}
