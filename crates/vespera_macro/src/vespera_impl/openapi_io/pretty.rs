//! The document as `openapi.json` shows it, made from its compact text
//! ([`pretty`]).

/// A line break and the indentation of 32 levels.
const LINE: &str = "\n                                                                ";

/// `compact`, JSON as `serde_json::to_string` writes it, as
/// `serde_json::to_string_pretty` writes the same value.
///
/// Serializing a document costs far more than reading its text once: a macro is
/// built without optimisation, where every field goes through a dozen calls. So
/// the document is serialized once, and the lines are broken here.
pub(super) fn pretty(compact: &str) -> String {
    let bytes = compact.as_bytes();
    let mut out = String::with_capacity(compact.len() * 2);
    let mut depth = 0;
    // The text from `from` to `at` is still to be copied.
    let (mut from, mut at) = (0, 0);
    while at < bytes.len() {
        match bytes[at] {
            b'"' => {
                at += 1;
                while at < bytes.len() && bytes[at] != b'"' {
                    at += if bytes[at] == b'\\' { 2 } else { 1 };
                }
            }
            b'{' | b'[' if matches!(bytes.get(at + 1), Some(b'}' | b']')) => at += 1,
            b'{' | b'[' => {
                depth += 1;
                out.push_str(&compact[from..=at]);
                push_line(&mut out, depth);
                from = at + 1;
            }
            b'}' | b']' => {
                depth -= 1;
                out.push_str(&compact[from..at]);
                push_line(&mut out, depth);
                from = at;
            }
            b',' => {
                out.push_str(&compact[from..=at]);
                push_line(&mut out, depth);
                from = at + 1;
            }
            b':' => {
                out.push_str(&compact[from..=at]);
                out.push(' ');
                from = at + 1;
            }
            _ => {}
        }
        at += 1;
    }
    out.push_str(&compact[from..]);
    out
}

/// A new line at `depth`.
fn push_line(out: &mut String, depth: usize) {
    let mut width = 2 * depth;
    out.push('\n');
    while width >= LINE.len() {
        out.push_str(&LINE[1..]);
        width -= LINE.len() - 1;
    }
    out.push_str(&LINE[1..=width]);
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::{Value, json};

    use super::*;

    fn assert_pretty(value: &Value) {
        let compact = serde_json::to_string(value).unwrap();
        let expected = serde_json::to_string_pretty(value).unwrap();
        assert_eq!(pretty(&compact), expected, "{compact}");
    }

    #[rstest]
    #[case::scalar(json!(1.5))]
    #[case::text(json!("a, b: {c} [d]"))]
    #[case::empty(json!({"a": {}, "b": [], "c": [{}, []], "d": ""}))]
    #[case::empty_document(json!({}))]
    #[case::empty_list(json!([]))]
    #[case::nested(json!({"a": [1, -2.5e30, null, true, {"b": "c"}], "d": {"e": {"f": [[1], [2, 3]]}}}))]
    #[case::escapes(json!({"\"": "\\", "\\\"": "\\\\\"", "é\n": "\u{1}\u{2028}:,{}[]"}))]
    fn a_document_is_what_serde_json_prints(#[case] value: Value) {
        assert_pretty(&value);
    }

    /// Deeper than the prepared indentation, on both sides of its end.
    #[test]
    fn deep_values_are_indented() {
        let mut value = json!({"a": 1, "b": [2]});
        for depth in 0..100 {
            assert_pretty(&value);
            value = if depth % 2 == 0 {
                json!([value, depth])
            } else {
                json!({"next": value, "depth": depth})
            };
        }
    }

    /// Values generated from a fixed sequence, their strings made of what JSON
    /// has a meaning for.
    #[test]
    fn generated_values_are_what_serde_json_prints() {
        struct Sequence(u64);
        impl Sequence {
            fn below(&mut self, limit: u64) -> u64 {
                self.0 = crate::trust::hash_word(self.0, 1);
                self.0 % limit
            }
            fn text(&mut self) -> String {
                const PARTS: [&str; 12] = [
                    "\"", "\\", "{", "}", "[", "]", ",", ":", " ", "\n", "é", "x",
                ];
                (0..self.below(6))
                    .map(|_| PARTS[usize::try_from(self.below(12)).unwrap()])
                    .collect()
            }
            fn value(&mut self, depth: u32) -> Value {
                match self.below(if depth == 0 { 4 } else { 7 }) {
                    0 => Value::Null,
                    1 => json!(self.below(1000)),
                    2 | 3 => Value::String(self.text()),
                    4 => (0..self.below(4)).map(|_| self.value(depth - 1)).collect(),
                    _ => (0..self.below(4))
                        .map(|_| (self.text(), self.value(depth - 1)))
                        .collect::<serde_json::Map<_, _>>()
                        .into(),
                }
            }
        }
        let mut sequence = Sequence(7);
        for _ in 0..3000 {
            assert_pretty(&sequence.value(5));
        }
    }
}
