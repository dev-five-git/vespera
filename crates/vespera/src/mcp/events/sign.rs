//! What a receiver tells a webhook of this server by: the signature of
//! [Standard Webhooks](https://www.standardwebhooks.com), and the ids of messages and
//! subscriptions.

use std::fmt;

use aws_lc_rs::{
    digest, hmac,
    rand::{SecureRandom as _, SystemRandom},
};
use base64::{Engine as _, prelude::BASE64_STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The signing secret of a subscription, which its client chose: `whsec_` and the base64
/// of 24 to 64 bytes. Its `Debug` shows nothing of it.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct Secret {
    text: String,
    key: Vec<u8>,
}

impl Secret {
    /// `None` when `text` is not such a secret.
    pub fn read(text: String) -> Option<Self> {
        let key = BASE64_STANDARD.decode(text.strip_prefix("whsec_")?).ok()?;
        (24..=64).contains(&key.len()).then_some(Self { text, key })
    }
}

impl TryFrom<String> for Secret {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::read(text).ok_or("a signing secret is `whsec_` and the base64 of 24 to 64 bytes")
    }
}

impl From<Secret> for String {
    fn from(secret: Secret) -> Self {
        secret.text
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// The `webhook-signature` of `body`: one signature per secret, so that a receiver which
/// knows any of them can tell.
pub fn signature<'a>(
    secrets: impl IntoIterator<Item = &'a Secret>,
    id: &str,
    timestamp: i64,
    body: &[u8],
) -> String {
    let signatures = secrets.into_iter().map(|secret| {
        let key = hmac::Key::new(hmac::HMAC_SHA256, &secret.key);
        let mut signed = hmac::Context::with_key(&key);
        signed.update(format!("{id}.{timestamp}.").as_bytes());
        signed.update(body);
        format!("v1,{}", BASE64_STANDARD.encode(signed.sign()))
    });
    signatures.collect::<Vec<_>>().join(" ")
}

/// A `webhook-id` no other message has: `msg_`, the `kind` of a control message, and 128
/// random bits.
pub fn message_id(kind: &str) -> String {
    let separator = if kind.is_empty() { "" } else { "_" };
    format!("msg_{kind}{separator}{}", hex(&random::<16>()))
}

/// What a receiver has to repeat to show that it wants the webhooks.
pub fn challenge() -> String {
    hex(&random::<32>())
}

/// Whether both are the same text, in a time that does not tell where they differ.
pub fn same(left: &str, right: &str) -> bool {
    let key = hmac::Key::new(hmac::HMAC_SHA256, &random::<32>());
    let tag = hmac::sign(&key, left.as_bytes());
    hmac::verify(&key, right.as_bytes(), tag.as_ref()).is_ok()
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .expect("the operating system has random bytes");
    bytes
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let digits = bytes.iter().flat_map(|byte| [byte >> 4, byte & 15]);
    digits
        .map(|digit| char::from(DIGITS[usize::from(digit)]))
        .collect()
}

/// The id of the subscription these four make. The same four always have the same one.
pub fn subscription_id(principal: &str, url: &str, event: &str, arguments: &Value) -> String {
    let mut key = String::new();
    let parts = [principal, url, event].map(|part| Value::String(part.to_owned()));
    for part in parts.iter().chain([arguments]) {
        canonical(part, &mut key);
        key.push('\n');
    }
    let digest = digest::digest(&digest::SHA256, key.as_bytes());
    format!("sub_{}", hex(&digest.as_ref()[..16]))
}

/// Appends `value` as the one text all its spellings have: the members of an object in the
/// order of their names, and `1.0` as `1`.
fn canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(members) => {
            let mut members: Vec<_> = members.iter().collect();
            members.sort_unstable_by_key(|(name, _)| *name);
            out.push('{');
            for (name, value) in members {
                canonical(&Value::String(name.clone()), out);
                out.push(':');
                canonical(value, out);
                out.push(',');
            }
            out.push('}');
        }
        Value::Array(values) => {
            out.push('[');
            for value in values {
                canonical(value, out);
                out.push(',');
            }
            out.push(']');
        }
        Value::Number(number) => out.push_str(&whole(number).unwrap_or_else(|| number.to_string())),
        other => out.push_str(&other.to_string()),
    }
}

/// A number written with a fraction that it does not have, without it.
fn whole(number: &serde_json::Number) -> Option<String> {
    /// Up to here a float holds every whole number.
    const EXACT: f64 = 9_007_199_254_740_992.0;
    let value = number.as_f64().filter(|_| number.is_f64())?;
    (value.fract() == 0.0 && value.abs() <= EXACT).then(|| format!("{:.0}", value + 0.0))
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::json;

    use super::*;

    const SECRET: &str = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";

    fn secret(text: &str) -> Secret {
        Secret::read(text.to_owned()).unwrap()
    }

    /// The published test vector of Standard Webhooks.
    #[test]
    fn a_signature_is_the_one_of_standard_webhooks() {
        let signature = signature(
            [&secret(SECRET)],
            "msg_p5jXN8AQM9LWM0D4loKWxJek",
            1_614_265_330,
            br#"{"test": 2432232314}"#,
        );
        assert_eq!(signature, "v1,g0hM9SsE+OTPJTGt/tmIKtSyZlE3uFJELVlNIOLJ1OE=");
    }

    /// While a secret is replaced, a receiver that knows only one of the two can tell.
    #[test]
    fn two_secrets_make_two_signatures() {
        let other = secret(&format!("whsec_{}", BASE64_STANDARD.encode([7; 32])));
        let secret = secret(SECRET);
        let one = |secret| signature([secret], "msg_1", 1, b"{}");
        assert_eq!(
            signature([&secret, &other], "msg_1", 1, b"{}"),
            format!("{} {}", one(&secret), one(&other))
        );
    }

    #[rstest]
    #[case::too_short(23, false)]
    #[case::shortest(24, true)]
    #[case::longest(64, true)]
    #[case::too_long(65, false)]
    fn a_secret_has_24_to_64_bytes(#[case] length: usize, #[case] good: bool) {
        let text = BASE64_STANDARD.encode(vec![1; length]);
        assert_eq!(Secret::read(format!("whsec_{text}")).is_some(), good);
        assert!(Secret::read(text).is_none(), "the prefix is part of it");
    }

    #[rstest]
    #[case::no_base64("whsec_!!!!MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw")]
    #[case::nothing("")]
    #[case::prefix_alone("whsec_")]
    fn other_texts_are_no_secret(#[case] text: &str) {
        assert!(Secret::read(text.to_owned()).is_none());
    }

    #[test]
    fn a_secret_is_stored_and_never_shown() {
        let secret = secret(SECRET);
        let stored = serde_json::to_string(&secret).unwrap();
        assert_eq!(stored, format!("\"{SECRET}\""));
        assert_eq!(serde_json::from_str::<Secret>(&stored).unwrap(), secret);
        assert!(serde_json::from_str::<Secret>("\"whsec_x\"").is_err());
        assert_eq!(format!("{secret:?}"), "Secret(..)");
    }

    #[test]
    fn a_message_id_is_its_own() {
        assert_ne!(message_id(""), message_id(""));
        assert_eq!(message_id("").len(), "msg_".len() + 32);
        assert!(message_id("verification").starts_with("msg_verification_"));
        assert!(
            message_id("terminated")
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        );
    }

    #[rstest]
    #[case("abc", "abc", true)]
    #[case("abc", "abd", false)]
    #[case("abc", "abcd", false)]
    #[case("", "", true)]
    fn only_the_same_text_is_the_same(
        #[case] left: &str,
        #[case] right: &str,
        #[case] expected: bool,
    ) {
        assert_eq!(same(left, right), expected);
    }

    fn id(arguments: &str) -> String {
        let arguments = serde_json::from_str(arguments).unwrap();
        subscription_id("kim", "https://a.example/hook", "task.assigned", &arguments)
    }

    #[rstest]
    #[case::order(r#"{"a":1,"b":{"c":2,"d":3}}"#, r#"{"b":{"d":3,"c":2},"a":1}"#)]
    #[case::whole_numbers(r#"{"a":1}"#, r#"{"a":1.0}"#)]
    #[case::no_negative_zero(r#"{"a":0}"#, r#"{"a":-0.0}"#)]
    #[case::escapes(r#"{"a":"\u0041"}"#, r#"{"a":"A"}"#)]
    fn one_subscription_has_one_id(#[case] left: &str, #[case] right: &str) {
        assert_eq!(id(left), id(right));
    }

    #[rstest]
    #[case::value(r#"{"a":1}"#, r#"{"a":2}"#)]
    #[case::type_of_a_value(r#"{"a":1}"#, r#"{"a":"1"}"#)]
    #[case::fraction(r#"{"a":1}"#, r#"{"a":1.5}"#)]
    #[case::null(r#"{"a":null}"#, "{}")]
    #[case::order_of_a_list(r#"{"a":[1,2]}"#, r#"{"a":[2,1]}"#)]
    fn another_subscription_has_another_id(#[case] left: &str, #[case] right: &str) {
        assert_ne!(id(left), id(right));
    }

    /// No part runs into the next one.
    #[test]
    fn each_part_counts_for_itself() {
        let of = |principal, url| subscription_id(principal, url, "e", &json!({}));
        assert_ne!(of("a", "bc"), of("ab", "c"));
        assert_ne!(of("a\"\n\"b", "c"), of("a", "b\"\n\"c"));
        assert!(of("a", "b").starts_with("sub_"));
    }
}
