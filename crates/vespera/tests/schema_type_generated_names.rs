//! The types a `schema_type!` writes are in no source file, so everything that
//! looks a name up in the files of its module has to know them:
//!
//! - every model has its own `schema_type!(Schema from Model, name = "..")`
//!   (the documented pattern). With a second such model in the crate, a DTO of
//!   either `Schema` was refused: "struct `Schema` not found";
//! - a field typed with such a DTO, in a module with one external glob import,
//!   named that crate's item (`serde_json::value::UserInfo`: E0425);
//! - a DTO a glob import brings in was "not imported".

use serde_json::json;

/// Two models, each with a `Schema` of its own.
mod models {
    pub mod memo {
        use vespera::schema_type;

        #[derive(Clone)]
        pub struct Model {
            pub id: i32,
            pub title: String,
        }

        schema_type!(Schema from Model, name = "GeneratedNamesMemo");
        // Beside the first DTO, by its bare name.
        schema_type!(MemoId from Schema, pick = ["id"]);
    }

    pub mod user {
        use vespera::schema_type;

        #[derive(Clone)]
        pub struct Model {
            pub id: i32,
            pub email: String,
        }

        schema_type!(Schema from Model, name = "GeneratedNamesUser");
    }

    pub use memo::Schema as MemoSchema;
}

mod routes {
    pub mod qualified {
        use vespera::schema_type;

        schema_type!(MemoTitle from crate::models::memo::Schema, pick = ["title"]);
        schema_type!(UserEmail from crate::models::user::Schema, pick = ["email"]);
        schema_type!(ReexportedTitle from crate::models::MemoSchema, pick = ["title"]);
    }

    pub mod imported {
        use vespera::schema_type;

        use crate::models::user::Schema as UserSchema;

        schema_type!(UserMail from UserSchema, pick = ["email"]);
    }

    pub mod glob {
        use vespera::schema_type;

        use crate::models::memo::*;

        schema_type!(GlobTitle from Schema, pick = ["title"]);
        schema_type!(GlobId from MemoId);
    }
}

/// A module with one external glob import, as a file with `use sea_orm::*;`.
mod posts {
    #[allow(unused_imports)]
    use serde_json::value::*;
    use vespera::{Schema, schema_type};

    schema_type!(UserInfo from crate::models::user::Model, pick = ["email"]);

    #[derive(serde::Serialize, serde::Deserialize, Schema, Clone)]
    pub struct Post {
        pub title: String,
        pub author: UserInfo,
        pub readers: Vec<UserInfo>,
    }

    schema_type!(PostPeople from Post, omit = ["title"]);
}

mod feed {
    use vespera::schema_type;

    schema_type!(FeedItem from crate::posts::Post, pick = ["author"]);
}

fn memo() -> models::memo::Schema {
    models::memo::Model {
        id: 1,
        title: "first".to_string(),
    }
    .into()
}

fn user() -> models::user::Schema {
    models::user::Model {
        id: 2,
        email: "a@b".to_string(),
    }
    .into()
}

fn post() -> posts::Post {
    let info = || {
        posts::UserInfo::from(models::user::Model {
            id: 2,
            email: "a@b".to_string(),
        })
    };
    posts::Post {
        title: "first".to_string(),
        author: info(),
        readers: vec![info()],
    }
}

fn written(value: impl serde::Serialize) -> serde_json::Value {
    serde_json::to_value(value).unwrap()
}

#[test]
fn a_dto_of_one_of_several_schemas_is_the_named_modules() {
    use routes::{glob, imported, qualified};

    assert_eq!(
        written(models::memo::MemoId::from(memo())),
        json!({ "id": 1 })
    );
    let title = json!({ "title": "first" });
    assert_eq!(written(qualified::MemoTitle::from(memo())), title);
    assert_eq!(written(qualified::ReexportedTitle::from(memo())), title);
    assert_eq!(written(glob::GlobTitle::from(memo())), title);
    let id = models::memo::MemoId::from(memo());
    assert_eq!(written(glob::GlobId::from(id)), json!({ "id": 1 }));
    let email = json!({ "email": "a@b" });
    assert_eq!(written(qualified::UserEmail::from(user())), email);
    assert_eq!(written(imported::UserMail::from(user())), email);
}

/// `schema!` finds them by the same rule.
#[test]
fn schema_of_one_of_several_schemas_is_the_named_modules() {
    use crate::models::{memo::Schema as Memo, user};

    let _: (Option<Memo>, Option<user::Schema>) = (None, None);
    let keys = |schema: vespera::schema::Schema| -> Vec<String> {
        schema.properties.expect("properties").into_keys().collect()
    };
    assert_eq!(
        keys(vespera::schema!(crate::models::memo::Schema)),
        ["id", "title"]
    );
    assert_eq!(
        keys(vespera::schema!(crate::models::user::Schema)),
        ["email", "id"]
    );
    assert_eq!(
        keys(vespera::schema!(crate::models::MemoSchema)),
        ["id", "title"]
    );
}

#[test]
fn a_field_typed_with_a_dto_keeps_its_type() {
    let author = json!({ "email": "a@b" });
    assert_eq!(
        written(posts::PostPeople::from(post())),
        json!({ "author": author, "readers": [author] })
    );
    assert_eq!(
        written(feed::FeedItem::from(post())),
        json!({ "author": author })
    );
}
