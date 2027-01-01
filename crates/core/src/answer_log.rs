//! What a server's answer looked like, for a log line or a report: enough to correct a reader
//! that does not take it, without the values, which can be a token, an address or mail.

use serde_json::Value;

/// More fields than this, or a longer name, are left out.
const FIELDS: usize = 24;
const NAME: usize = 40;
/// The longest sentence [`reason`] gives.
const REASON: usize = 160;
/// A longer run of letters is an id, not a word.
const WORD: usize = 20;

/// The fields of a JSON answer, sorted, with their types, never a value:
/// `access_token (text), expires_in (null)`.
pub fn shape(body: &[u8]) -> String {
    match serde_json::from_slice::<Value>(body) {
        Ok(value) => shape_of(&value),
        Err(_) if body.is_empty() => "an empty answer".into(),
        Err(_) => format!("not JSON, {} bytes", body.len()),
    }
}

/// [`shape`] of a value that is read already.
pub fn shape_of(value: &Value) -> String {
    let Some(fields) = value.as_object() else {
        return kind(value).into();
    };
    if fields.is_empty() {
        return "no fields".into();
    }
    let mut sorted: Vec<_> = fields.iter().collect();
    sorted.sort_unstable_by_key(|(name, _)| *name);
    let mut names: Vec<String> = sorted
        .into_iter()
        .take(FIELDS)
        .map(|(name, value)| {
            let name = if is_field(name) { name } else { "…" };
            format!("{name} ({})", kind(value))
        })
        .collect();
    if fields.len() > FIELDS {
        names.push("…".into());
    }
    names.join(", ")
}

fn is_field(name: &str) -> bool {
    (1..=NAME).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':'))
}

fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "true or false",
        Value::Number(n) if n.is_u64() => "whole number",
        Value::Number(_) => "number",
        Value::String(_) => "text",
        Value::Array(_) => "list",
        Value::Object(_) => "object",
    }
}

/// Why the server refused a request, in its own words: `detail`, `error_description`,
/// `description` or `title` of a JSON problem, or a plain text answer. Only words of letters
/// stay: an address, an id, a URL and a number become `…`. `None` when it says nothing.
pub fn reason(body: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(body).ok()?;
    let said = match serde_json::from_str::<Value>(text) {
        Ok(problem) => ["detail", "error_description", "description", "title"]
            .into_iter()
            .find_map(|field| problem.get(field)?.as_str().map(str::to_owned))?,
        // A web page says nothing useful.
        Err(_) if text.trim_start().starts_with('<') => return None,
        Err(_) => text.to_owned(),
    };
    let mut out = String::new();
    for word in said.split_whitespace() {
        let word = if is_word(word) { word } else { "…" };
        if out.len() + word.len() > REASON {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out.chars().any(char::is_alphabetic).then_some(out)
}

/// A word, also with punctuation around it or an OAuth name (`invalid_target`).
fn is_word(word: &str) -> bool {
    let word = word.trim_matches(|c: char| c.is_ascii_punctuation());
    word.split(['_', '-', '\''])
        .all(|part| part.len() <= WORD && part.bytes().all(|b| b.is_ascii_alphabetic()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shape_has_the_types_and_no_value() {
        let body =
            br#"{"access_token":"s3cret","expires_in":"3600","scope":null,"lina@example.com":1}"#;
        assert_eq!(
            shape(body),
            "access_token (text), expires_in (text), … (whole number), scope (null)"
        );
        assert_eq!(shape(b"<html>"), "not JSON, 6 bytes");
        assert_eq!(shape(b""), "an empty answer");
        assert_eq!(shape(b"[1]"), "list");
        assert_eq!(shape(b"{}"), "no fields");
    }

    #[test]
    fn a_reason_keeps_only_plain_words() {
        // Fastmail's answers to a bad token.
        let problem = br#"{"title":"Unauthorized","trace_id":"ti_1","detail":"Access token not valid. Unknown format","status":"401"}"#;
        assert_eq!(
            reason(problem).as_deref(),
            Some("Access token not valid. Unknown format")
        );
        assert_eq!(
            reason(b"Invalid Authorization bearer parameters, not valid format").as_deref(),
            Some("Invalid Authorization bearer parameters, not valid format")
        );
        let private = br#"{"error":"x","error_description":"No lina@example.com at https://a.example/u1 (id u123, abcdefghijklmnopqrstuvwxyz)"}"#;
        assert_eq!(reason(private).as_deref(), Some("No … at … (id … …"));
        for nothing in [&b"<html>lina</html>"[..], b"", b"{}", b"123", b"\xff"] {
            assert_eq!(reason(nothing), None);
        }
        assert!(reason("word ".repeat(500).as_bytes()).unwrap().len() <= REASON + 100);
    }
}
