//! Minimal argument validation against a tool's approved `inputSchema`. This
//! covers the top-level object contract (size, required keys, declared types,
//! enums, `additionalProperties: false`); it is not a full JSON Schema validator.

use serde_json::Value;

pub fn validate(schema: &Value, arguments: &Value, max_bytes: usize) -> Result<(), String> {
    let Value::Object(provided) = arguments else {
        return Err("Tool arguments must be a JSON object".into());
    };
    if serde_json::to_vec(arguments).map_or(usize::MAX, |bytes| bytes.len()) > max_bytes {
        return Err(format!("Tool arguments exceed {max_bytes} bytes"));
    }
    if let Some(kind) = schema.get("type").and_then(Value::as_str) {
        if kind != "object" {
            return Err("Tool input schema is not an object schema".into());
        }
    }
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for key in required.iter().filter_map(Value::as_str) {
            if !provided.contains_key(key) {
                return Err(format!("Missing required argument `{key}`"));
            }
        }
    }
    let properties = schema.get("properties").and_then(Value::as_object);
    let closed = schema.get("additionalProperties") == Some(&Value::Bool(false));
    for (key, value) in provided {
        let Some(property) = properties.and_then(|properties| properties.get(key)) else {
            if closed {
                return Err(format!("Unexpected argument `{key}`"));
            }
            continue;
        };
        if let Some(expected) = property.get("type") {
            let allowed: Vec<&str> = match expected {
                Value::String(kind) => vec![kind.as_str()],
                Value::Array(kinds) => kinds.iter().filter_map(Value::as_str).collect(),
                _ => vec![],
            };
            if !allowed.is_empty() && !allowed.iter().any(|kind| matches_type(kind, value)) {
                return Err(format!("Argument `{key}` must be {}", allowed.join(" or ")));
            }
        }
        if let Some(options) = property.get("enum").and_then(Value::as_array) {
            if !options.contains(value) {
                return Err(format!("Argument `{key}` is not an allowed value"));
            }
        }
    }
    Ok(())
}

fn matches_type(kind: &str, value: &Value) -> bool {
    match kind {
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "null" => value.is_null(),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::validate;
    use serde_json::json;

    #[test]
    fn enforces_required_types_enums_and_closed_objects() {
        let schema = json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "count": { "type": "integer" },
                "mode": { "enum": ["a", "b"] }
            },
            "required": ["path"],
            "additionalProperties": false
        });
        assert!(validate(
            &schema,
            &json!({"path": "x", "count": 2, "mode": "a"}),
            1024
        )
        .is_ok());
        assert!(validate(&schema, &json!({"count": 2}), 1024).is_err());
        assert!(validate(&schema, &json!({"path": 1}), 1024).is_err());
        assert!(validate(&schema, &json!({"path": "x", "count": 1.5}), 1024).is_err());
        assert!(validate(&schema, &json!({"path": "x", "mode": "c"}), 1024).is_err());
        assert!(validate(&schema, &json!({"path": "x", "extra": true}), 1024).is_err());
        assert!(validate(&schema, &json!(["x"]), 1024).is_err());
        assert!(validate(&schema, &json!({"path": "x".repeat(2000)}), 1024).is_err());
    }
}
