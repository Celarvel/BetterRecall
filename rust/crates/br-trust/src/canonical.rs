// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Deterministic canonical JSON encoding (compact UTF-8, sorted object keys at every level, LF).

use serde::Serialize;
use serde_json::Value;

use crate::TrustError;

/// Serializes `value` as compact UTF-8 JSON with object keys sorted lexicographically at every
/// nesting level and a single trailing `\n`.
///
/// Sorting explicitly guarantees canonical output even when another workspace crate enables
/// `serde_json`'s `preserve_order` feature through Cargo feature unification.
pub(crate) fn to_canonical_json_bytes<T: Serialize>(value: &T) -> Result<Vec<u8>, TrustError> {
    let val = serde_json::to_value(value)
        .map_err(|e| TrustError::BadFormat(format!("JSON value conversion failed: {e}")))?;
    let mut out = Vec::new();
    write_canonical_value(&val, &mut out)?;
    out.push(b'\n');
    Ok(out)
}

fn write_canonical_value(val: &Value, out: &mut Vec<u8>) -> Result<(), TrustError> {
    match val {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(true) => out.extend_from_slice(b"true"),
        Value::Bool(false) => out.extend_from_slice(b"false"),
        Value::Number(n) => {
            serde_json::to_writer(&mut *out, n)
                .map_err(|e| TrustError::BadFormat(format!("JSON number write failed: {e}")))?;
        }
        Value::String(s) => {
            serde_json::to_writer(&mut *out, s)
                .map_err(|e| TrustError::BadFormat(format!("JSON string write failed: {e}")))?;
        }
        Value::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_canonical_value(item, out)?;
            }
            out.push(b']');
        }
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by_key(|(a, _)| *a);
            out.push(b'{');
            for (i, (k, v)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                serde_json::to_writer(&mut *out, k)
                    .map_err(|e| TrustError::BadFormat(format!("JSON key write failed: {e}")))?;
                out.push(b':');
                write_canonical_value(v, out)?;
            }
            out.push(b'}');
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sorts_keys_recursively_and_appends_lf() {
        let v = json!({
            "z": 1,
            "a": { "d": true, "b": "hi\n\"there\"" },
            "m": [{ "y": 2, "x": 3 }]
        });
        let bytes = to_canonical_json_bytes(&v).unwrap();
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "{\"a\":{\"b\":\"hi\\n\\\"there\\\"\",\"d\":true},\"m\":[{\"x\":3,\"y\":2}],\"z\":1}\n"
        );
    }
}
