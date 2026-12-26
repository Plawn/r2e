//! JSON path resolution, subset matching, and shape validation helpers.

use serde_json::Value;

#[derive(Debug)]
pub enum PathToken {
    Field(String),
    Index(usize),
    Len,
}

pub fn tokenize_path(path: &str) -> Vec<PathToken> {
    let mut tokens = Vec::new();
    for segment in path.split('.') {
        if segment.is_empty() {
            continue;
        }
        if segment == "len()" || segment == "size()" {
            tokens.push(PathToken::Len);
            continue;
        }
        if let Some(bracket_pos) = segment.find('[') {
            let field = &segment[..bracket_pos];
            if !field.is_empty() {
                tokens.push(PathToken::Field(field.to_string()));
            }
            let mut rest = &segment[bracket_pos..];
            while let Some(start) = rest.find('[') {
                let end = rest
                    .find(']')
                    .unwrap_or_else(|| panic!("unclosed bracket in JSON path: \"{path}\""));
                let index: usize = rest[start + 1..end]
                    .parse()
                    .unwrap_or_else(|_| panic!("non-numeric array index in JSON path: \"{path}\""));
                tokens.push(PathToken::Index(index));
                rest = &rest[end + 1..];
            }
        } else {
            tokens.push(PathToken::Field(segment.to_string()));
        }
    }
    tokens
}

/// Read `name` off `value`. An array is **projected**: every element is read
/// in turn and the results collected, so `users.name` over a list of users is
/// the list of their names (RestAssured / GPath semantics). A missing key reads
/// as `null`, which keeps a projection aligned with its source array.
fn read_field(value: &Value, name: &str) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(|i| read_field(i, name)).collect()),
        other => other.get(name).cloned().unwrap_or(Value::Null),
    }
}

/// Resolve a JSON path against `root`.
///
/// Grammar: dot-separated fields (`a.b`), array indices (`a[0]`, `[0].name`
/// for a root array), and a trailing `len()` / `size()`. A field read on an
/// array projects over its elements (`users.name` → `["Alice", "Bob"]`).
/// Anything missing resolves to `null`.
pub fn resolve_path(root: &Value, path: &str) -> Value {
    static NULL: Value = Value::Null;
    let tokens = tokenize_path(path);
    let mut current: std::borrow::Cow<'_, Value> = std::borrow::Cow::Borrowed(root);
    for (i, token) in tokens.iter().enumerate() {
        match token {
            PathToken::Field(name) => {
                current = match current {
                    // A projection builds a new array; plain descent borrows.
                    std::borrow::Cow::Borrowed(v) if !v.is_array() => {
                        std::borrow::Cow::Borrowed(v.get(name).unwrap_or(&NULL))
                    }
                    other => std::borrow::Cow::Owned(read_field(&other, name)),
                };
            }
            PathToken::Index(idx) => {
                current = match current {
                    std::borrow::Cow::Borrowed(v) => {
                        std::borrow::Cow::Borrowed(v.get(*idx).unwrap_or(&NULL))
                    }
                    std::borrow::Cow::Owned(v) => {
                        std::borrow::Cow::Owned(v.get(*idx).cloned().unwrap_or(Value::Null))
                    }
                };
            }
            PathToken::Len => {
                let len = match &*current {
                    Value::Array(a) => a.len(),
                    Value::Object(o) => o.len(),
                    Value::String(s) => s.len(),
                    other => {
                        let consumed: Vec<_> =
                            tokens[..i].iter().map(|t| format!("{t:?}")).collect();
                        panic!(
                            "len() applied to non-collection at path segment {}: got {}\nResolved tokens so far: {:?}",
                            i, other, consumed,
                        );
                    }
                };
                return Value::Number(serde_json::Number::from(len));
            }
        }
    }
    current.into_owned()
}

/// Check if `actual` JSON contains all keys/values from `expected`.
///
/// - Objects: every key in `expected` must exist in `actual` with a matching value.
/// - Arrays: every element in `expected` must match at least one element in `actual`.
/// - Scalars: exact equality.
pub fn json_contains(actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Object(a), Value::Object(e)) => e
            .iter()
            .all(|(k, v)| a.get(k).is_some_and(|av| json_contains(av, v))),
        (Value::Array(a), Value::Array(e)) => {
            e.iter().all(|ev| a.iter().any(|av| json_contains(av, ev)))
        }
        _ => actual == expected,
    }
}

fn json_type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

pub(crate) fn json_shape_errors(actual: &Value, schema: &Value, path: &str) -> Vec<String> {
    let mut errors = Vec::new();
    match (actual, schema) {
        (Value::Object(a), Value::Object(s)) => {
            for (k, sv) in s {
                let child_path = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                match a.get(k) {
                    Some(av) => errors.extend(json_shape_errors(av, sv, &child_path)),
                    None => errors.push(format!("missing key \"{child_path}\"")),
                }
            }
        }
        (Value::Array(a), Value::Array(s)) => {
            if let Some(item_schema) = s.first() {
                for (i, av) in a.iter().enumerate() {
                    let child_path = format!("{path}[{i}]");
                    errors.extend(json_shape_errors(av, item_schema, &child_path));
                }
            }
        }
        _ => {
            let expected_type = json_type_name(schema);
            let actual_type = json_type_name(actual);
            if expected_type != actual_type {
                let loc = if path.is_empty() { "<root>" } else { path };
                errors.push(format!(
                    "at \"{loc}\": expected {expected_type}, got {actual_type}"
                ));
            }
        }
    }
    errors
}
