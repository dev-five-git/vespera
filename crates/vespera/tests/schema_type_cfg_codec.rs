//! A `#[cfg_attr(pred, serde(with = ..))]` codec on a `partial` `schema_type!`
//! field keeps its predicate: the DTO writes the field through the codec exactly
//! where its source does (round 2 audit of the round-1 `cfg_codecs` change). The
//! predicate here is `test`, true in this integration-test crate.

use vespera::{Schema, schema_type};

/// The codec: a number written as `w<number>`.
mod wire {
    #[allow(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde's `with` codec signature takes a reference"
    )]
    pub fn serialize<S: serde::Serializer>(value: &i32, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&format!("w{value}"))
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<i32, D::Error> {
        let text = <String as serde::Deserialize>::deserialize(deserializer)?;
        Ok(text.trim_start_matches('w').parse().unwrap_or_default())
    }
}

#[derive(Schema, serde::Serialize, serde::Deserialize, Debug)]
pub struct Source {
    #[schema(value_type = String)]
    #[cfg_attr(test, serde(with = "wire"))]
    pub f: i32,
    pub id: i32,
}

schema_type!(Patch from Source, partial);

#[test]
fn partial_dto_writes_the_codec_field_like_its_source() {
    let source = serde_json::to_value(Source { f: 5, id: 1 }).unwrap();
    assert_eq!(
        source["f"], "w5",
        "the source uses the codec under the predicate"
    );

    let patch = serde_json::to_value(Patch {
        f: Some(5),
        id: Some(1),
    })
    .unwrap();
    assert_eq!(
        patch["f"], source["f"],
        "the DTO writes the field through the same codec"
    );
    assert_eq!(patch["id"], 1);
}

#[test]
fn partial_dto_reads_the_codec_field_back() {
    let patch: Patch = serde_json::from_str(r#"{"f":"w9","id":2}"#).unwrap();
    assert_eq!(patch.f, Some(9));
    assert_eq!(patch.id, Some(2));
}
