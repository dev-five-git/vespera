//! A relation to a renamed module-scoped `Schema` documents that component
//! (see `relation_target`), so the parent's request view differs with the
//! component's input view. A sidecar of `request_view`.

use super::tests::scoped_names;

/// `models::user::Schema` is renamed `UserDto`; its input view differs (a
/// defaulted field). The `Post`'s `BelongsTo<super::user::Entity>` names that
/// component through the module-scoped key, so `Post` differs too.
#[test]
fn renamed_relation_target_makes_the_parent_differ() {
    let result = scoped_names(
        &[
            (
                "UserDto",
                Some("Schema"),
                Some("models::user::Schema"),
                "struct Schema { #[serde(default)] name: String }",
            ),
            (
                "Post",
                None,
                None,
                "struct Post { id: u8, author: BelongsTo<super::user::Entity> }",
            ),
        ],
        &[],
    );
    assert!(
        result.contains(&("UserDto".into(), "UserDtoInput".into())),
        "{result:?}"
    );
    assert!(
        result.iter().any(|(component, _)| component == "Post"),
        "{result:?}"
    );
}
