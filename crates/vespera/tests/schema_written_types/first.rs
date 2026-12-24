use crate::IntoJson;
use crate::macros::{dto, page, schema_of};
use crate::models::Owner as Boss;

#[derive(Clone, serde::Serialize, serde::Deserialize, vespera::Schema)]
#[schema(name = "FirstModel")]
pub struct Model {
    pub id: i64,
    pub secret: String,
    pub boss: Boss,
}

page!("FirstPage", boss: Boss);
dto!(Model, "FirstDto");

#[derive(Clone, serde::Serialize, serde::Deserialize, vespera::Schema)]
#[schema(name = "FirstPages")]
pub struct Pages {
    pub all: Vec<Page>,
}

/// A DTO made of a model, and a page of the models.
pub fn values() -> [serde_json::Value; 2] {
    let boss = Boss {
        name: "Ann".to_owned(),
    };
    let page = Page {
        no: 1,
        boss: boss.clone(),
    };
    let model = Model {
        id: 7,
        secret: "s".to_owned(),
        boss,
    };
    let pages = Pages { all: vec![page] };
    [Dto::from(model).into_json(), pages.into_json()]
}

pub fn schemas() -> [serde_json::Value; 3] {
    [schema_of!(Page), schema_of!(Dto), schema_of!(Pages)]
}
