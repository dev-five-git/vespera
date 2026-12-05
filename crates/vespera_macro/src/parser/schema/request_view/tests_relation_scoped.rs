//! A relation to a renamed module-scoped `Schema` documents that component
//! (see `relation_target`), so the parent's request view differs with the
//! component's input view. A sidecar of `request_view`.

use super::tests::scoped_names;

/// `models::user::Schema` is renamed `UserDto`; its input view differs (a
/// defaulted field). The `Post`'s `BelongsTo<super::user::Entity>` names that
/// component through its `user::Schema` key (the suffix `registry_keys` gives
/// it), so `Post` differs too. `OtherDto` is listed first, so it owns the bare
/// `Schema` ident: a relation that fell back to the bare ident would reach the
/// plain `OtherDto` and leave `Post` undiffering.
#[test]
fn renamed_relation_target_makes_the_parent_differ() {
    let result = scoped_names(
        &[
            (
                "OtherDto",
                Some("Schema"),
                Some("other::user::Schema"),
                "struct Schema { id: u8 }",
            ),
            (
                "UserDto",
                Some("Schema"),
                Some("user::Schema"),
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
    assert!(
        !result.iter().any(|(component, _)| component == "OtherDto"),
        "{result:?}"
    );
}
