use serde_json::Value;

pub(crate) const ID_BOUND_BYTES: usize = 3_074;
pub(crate) const LONG_BOUND_BYTES: usize = 16 * 1024;
pub(crate) const TOOL_PART_TEXT_MAX_BYTES: usize = 40 * 1024;
pub(crate) const PROMPT_EXPANSION_TEXT_MAX_BYTES: usize = 24 * 1024;
pub(crate) const EMPTY_JSON_STRING_BYTES: usize = 2;

pub(crate) struct Captured<T> {
    pub(crate) value: T,
    pub(crate) truncated: bool,
    pub(crate) original_bytes: usize,
}

pub(crate) fn capture_value(value: Value, limit: usize) -> Captured<Value> {
    if let Value::String(text) = value {
        let captured = capture_text(&text, limit);
        return Captured {
            value: Value::String(captured.value),
            truncated: captured.truncated,
            original_bytes: captured.original_bytes,
        };
    }
    let serialized = value.to_string();
    let original_bytes = serialized.len();
    if original_bytes <= limit {
        return Captured {
            value,
            truncated: false,
            original_bytes,
        };
    }
    Captured {
        value: Value::String(json_string_prefix(&serialized, limit).to_owned()),
        truncated: true,
        original_bytes,
    }
}

pub(crate) fn capture_text(text: &str, limit: usize) -> Captured<String> {
    let prefix = json_string_prefix(text, limit);
    Captured {
        value: prefix.to_owned(),
        truncated: prefix.len() < text.len(),
        original_bytes: json_string_bytes(text),
    }
}

pub(crate) fn is_remote_id(value: &str) -> bool {
    !value.is_empty() && json_string_bytes(value) <= ID_BOUND_BYTES
}

pub(crate) fn json_string_bytes(text: &str) -> usize {
    2 + text.chars().map(json_escaped_len).sum::<usize>()
}

fn json_string_prefix(text: &str, limit: usize) -> &str {
    let mut encoded = 2;
    for (index, character) in text.char_indices() {
        encoded += json_escaped_len(character);
        if encoded > limit {
            return &text[..index];
        }
    }
    text
}

fn json_escaped_len(character: char) -> usize {
    match character {
        '"' | '\\' | '\u{08}' | '\u{0C}' | '\n' | '\r' | '\t' => 2,
        '\u{00}'..='\u{1F}' => 6,
        _ => character.len_utf8(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::{capture_text, capture_value, json_string_bytes, LONG_BOUND_BYTES};

    const BOUND: usize = LONG_BOUND_BYTES;

    #[test]
    fn capture_keeps_payloads_within_bound_and_cuts_larger_ones_at_char_boundaries() {
        let at_bound = Value::String("a".repeat(BOUND - 2));
        let captured = capture_value(at_bound.clone(), BOUND);
        assert_eq!(
            (captured.value, captured.truncated, captured.original_bytes),
            (at_bound, false, BOUND)
        );

        for text in [
            format!("{}é", "a".repeat(BOUND - 3)),
            "€".repeat(BOUND),
            "\"".repeat(BOUND),
            "\u{01}".repeat(BOUND),
        ] {
            let captured = capture_text(&text, BOUND);
            assert!(captured.truncated);
            assert_eq!(
                captured.original_bytes,
                Value::from(text.as_str()).to_string().len()
            );
            assert!(text.starts_with(&captured.value));
            assert!(Value::from(captured.value).to_string().len() <= BOUND);
        }

        let object = json!({"blob": "\"€\n".repeat(BOUND)});
        let captured = capture_value(object.clone(), BOUND);
        assert!(captured.truncated);
        assert_eq!(captured.original_bytes, object.to_string().len());
        assert!(object
            .to_string()
            .starts_with(captured.value.as_str().unwrap()));
        assert!(captured.value.to_string().len() <= BOUND);
    }

    #[test]
    fn json_string_bytes_measures_the_escaped_encoding() {
        for text in [
            "a".repeat(8),
            "é".repeat(4),
            "\"".repeat(4),
            "\u{01}".to_owned(),
        ] {
            let encoded = Value::from(text.as_str()).to_string().len();
            assert_eq!(json_string_bytes(&text), encoded);
        }
    }
}
