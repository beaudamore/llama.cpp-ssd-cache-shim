//! Text forms that must match what ssd_cache_shim.py produces, so both variants compute the same keys and stamps
//! and can share one SLOT_SAVE_DIR.
use serde_json::Value;

/// Python `str(value)` for the JSON values that reach a key or a stamp: a string is itself, null/missing is "None",
/// a number is its digits, a bool is True/False. A list or object is its compact JSON, which is NOT what Python prints.
pub fn py_str(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "None".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => if *b { "True" } else { "False" }.to_string(),
        Some(other) => other.to_string(),
    }
}

/// Python `str(value or "")`: empty for null, "", 0 and other empty values.
pub fn truthy_str(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) if n.as_f64() != Some(0.0) => n.to_string(),
        Some(Value::Bool(true)) => "True".to_string(),
        _ => String::new(),
    }
}

/// Python `text[:n]` (characters, not bytes).
pub fn first_chars(text: &str, n: usize) -> &str {
    match text.char_indices().nth(n) {
        Some((end, _)) => &text[..end],
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn py_str_forms() {
        assert_eq!(py_str(None), "None");
        assert_eq!(py_str(Some(&json!(null))), "None");
        assert_eq!(py_str(Some(&json!("abc"))), "abc");
        assert_eq!(py_str(Some(&json!(262144))), "262144");
        assert_eq!(py_str(Some(&json!(true))), "True");
    }

    #[test]
    fn truthy_str_forms() {
        assert_eq!(truthy_str(Some(&json!("x"))), "x");
        assert_eq!(truthy_str(Some(&json!(""))), "");
        assert_eq!(truthy_str(Some(&json!(null))), "");
        assert_eq!(truthy_str(Some(&json!(0))), "");
        assert_eq!(truthy_str(Some(&json!(7))), "7");
        assert_eq!(truthy_str(None), "");
    }

    #[test]
    fn first_chars_counts_characters() {
        assert_eq!(first_chars("héllo", 2), "hé");
        assert_eq!(first_chars("ab", 5), "ab");
    }
}
