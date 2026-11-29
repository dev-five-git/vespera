//! A `schema_type!` DTO has no declaration in its file, only its invocation,
//! so it is filed in the inline `mod` it is invoked in: a later DTO there
//! names it, also when a same-named struct is declared elsewhere in the file
//! (R56-SM2B-M1). Before the fix the partial DTO below could not resolve
//! `UserDto` (the storage module was the file's top level).

mod models {
    use serde::{Deserialize, Serialize};
    use vespera::Schema;

    #[derive(Schema, Serialize, Deserialize, Clone)]
    pub struct User {
        pub id: i32,
        pub name: String,
    }
}

/// A same-named declaration elsewhere in this file (its own OpenAPI name).
mod elsewhere {
    use serde::{Deserialize, Serialize};
    use vespera::Schema;

    #[derive(Schema, Serialize, Deserialize, Clone)]
    #[schema(name = "ElsewhereUserDto")]
    pub struct UserDto {
        pub id: i32,
    }
}

pub mod dto {
    use vespera::schema_type;

    schema_type!(UserDto from crate::models::User, name = "UserDto");

    schema_type!(UserPatch from UserDto, partial);
}

#[test]
fn partial_dto_resolves_a_dto_invoked_in_the_same_inline_module() {
    let patch = dto::UserPatch {
        id: Some(7),
        name: None,
    };
    assert_eq!(patch.id, Some(7));
    assert!(patch.name.is_none());
    let elsewhere = elsewhere::UserDto { id: 1 };
    assert_eq!(elsewhere.id, 1);
}
