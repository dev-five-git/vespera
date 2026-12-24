use crate::IntoJson;
use crate::macros::{dto, page, schema_of};
use crate::models::Member as Lead;

#[derive(Clone, serde::Serialize, serde::Deserialize, vespera::Schema)]
#[schema(name = "SecondModel")]
pub struct Model {
    pub id: i64,
    pub secret: String,
    pub lead: Lead,
}

page!("SecondPage", lead: Lead);
dto!(Model, "SecondDto");

#[derive(Clone, serde::Serialize, serde::Deserialize, vespera::Schema)]
#[schema(name = "SecondPages")]
pub struct Pages {
    pub all: Vec<Page>,
}

/// A DTO made of a model, and a page of the models.
pub fn values() -> [serde_json::Value; 2] {
    let lead = Lead { level: 3 };
    let page = Page {
        no: 1,
        lead: lead.clone(),
    };
    let model = Model {
        id: 7,
        secret: "s".to_owned(),
        lead,
    };
    let pages = Pages { all: vec![page] };
    [Dto::from(model).into_json(), pages.into_json()]
}

pub fn schemas() -> [serde_json::Value; 3] {
    [schema_of!(Page), schema_of!(Dto), schema_of!(Pages)]
}
