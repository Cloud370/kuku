//! Cheap checks before dispatch. Adapters own full schema and business validation,
//! including references, composition, patterns and extension keywords.

use std::cmp::Ordering;
use std::fmt::{Display, Write};

use serde_json::{Number, Value};

use crate::{Error, Result, ToolSpec};

const MAX_DEPTH: usize = 32;
// Charge repeated schema lists as well as input nodes, so a large enum
// applied to each item cannot multiply the cost of a single call.
const MAX_CHECKS: usize = 65_536;

pub(crate) fn validate(spec: &ToolSpec, args: &Value) -> Result<()> {
    if !args.is_object() {
        return Err(Error::InvalidArgument("arguments must be an object".into()));
    }
    Check {
        path: "arguments".into(),
        remaining: MAX_CHECKS,
    }
    .visit(&spec.input_schema, args, 0)
}

struct Check {
    path: String,
    remaining: usize,
}

impl Check {
    fn invalid(&self, reason: impl Display) -> Error {
        let path = &self.path;
        if path.len() > 160 {
            let tail = &path[path.ceil_char_boundary(path.len() - 144)..];
            return Error::InvalidArgument(format!("arguments…{tail} {reason}"));
        }
        Error::InvalidArgument(format!("{path} {reason}"))
    }

    fn spend(&mut self, checks: usize) -> Result<()> {
        self.remaining = self
            .remaining
            .checked_sub(checks)
            .ok_or_else(|| self.invalid("exceeds the argument validation limit"))?;
        Ok(())
    }

    fn field(&mut self, name: &str) {
        self.path.push('.');
        let end = name.floor_char_boundary(48);
        self.path.extend(
            name[..end]
                .chars()
                .map(|c| if c.is_control() { '?' } else { c }),
        );
        if end < name.len() {
            self.path.push('…');
        }
    }

    fn visit(&mut self, schema: &Value, value: &Value, depth: usize) -> Result<()> {
        self.spend(1)?;
        if depth > MAX_DEPTH {
            return Err(self.invalid("exceeds the argument nesting limit"));
        }
        if schema == false {
            return Err(self.invalid("is not allowed"));
        }
        if !schema.is_object()
            || schema.get("$ref").is_some()
            || (value.is_null() && schema["nullable"] == true)
        {
            return Ok(());
        }
        match &schema["type"] {
            Value::String(kind) if !accepts(kind, value) => {
                return Err(self.invalid(format_args!("must be of type {kind}")));
            }
            Value::Array(types) => {
                self.spend(types.len())?;
                if !types
                    .iter()
                    .any(|t| t.as_str().is_none_or(|kind| accepts(kind, value)))
                {
                    return Err(self.invalid("does not match any allowed type"));
                }
            }
            _ => {}
        }
        if let Some(options) = schema["enum"].as_array() {
            self.spend(options.len())?;
            if !options.iter().any(|option| could_equal(option, value)) {
                return Err(self.invalid("must be one of the declared enum values"));
            }
        }
        if let Some(expected) = schema.get("const")
            && !could_equal(expected, value)
        {
            return Err(self.invalid("must match the declared constant"));
        }

        let parent = self.path.len();
        match value {
            Value::Object(fields) => {
                self.bounds(
                    schema,
                    &fields.len().into(),
                    "minProperties",
                    "maxProperties",
                )?;
                if let Some(required) = schema["required"].as_array() {
                    self.spend(required.len())?;
                    for key in required.iter().filter_map(Value::as_str) {
                        if !fields.contains_key(key) {
                            self.field(key);
                            return Err(self.invalid("is required"));
                        }
                    }
                }
                // A pattern can admit keys absent from properties, even on a closed object.
                let additional = schema
                    .get("additionalProperties")
                    .filter(|_| schema.get("patternProperties").is_none());
                let properties = &schema["properties"];
                if properties.is_object() || additional.is_some() {
                    self.spend(fields.len())?;
                    for (name, item) in fields {
                        if let Some(child) = properties.get(name).or(additional) {
                            self.field(name);
                            self.visit(child, item, depth + 1)?;
                            self.path.truncate(parent);
                        }
                    }
                }
            }
            Value::Array(items) => {
                self.bounds(schema, &items.len().into(), "minItems", "maxItems")?;
                let prefix = schema["prefixItems"].as_array();
                let rest = schema.get("items").filter(|s| !s.is_array());
                for (index, item) in items.iter().enumerate() {
                    let Some(child) = prefix.and_then(|p| p.get(index)).or(rest) else {
                        break;
                    };
                    write!(self.path, "[{index}]").expect("writing to a String cannot fail");
                    self.visit(child, item, depth + 1)?;
                    self.path.truncate(parent);
                }
            }
            Value::String(text)
                if schema.get("minLength").is_some() || schema.get("maxLength").is_some() =>
            {
                self.spend(text.len() / 256)?;
                self.bounds(
                    schema,
                    &text.chars().count().into(),
                    "minLength",
                    "maxLength",
                )?;
            }
            Value::Number(n) => {
                self.bounds(schema, n, "minimum", "maximum")?;
                self.bounds(schema, n, "exclusiveMinimum", "exclusiveMaximum")?;
            }
            _ => {}
        }
        Ok(())
    }

    fn bounds(&self, schema: &Value, n: &Number, min: &str, max: &str) -> Result<()> {
        for (key, outside) in [(min, Ordering::Less), (max, Ordering::Greater)] {
            if let Some(limit) = schema[key].as_number()
                && let Some(order) = compare(n, limit)
                && (order == outside || (order.is_eq() && key.starts_with("exclusive")))
            {
                return Err(self.invalid(format_args!("violates {key} {limit}")));
            }
        }
        Ok(())
    }
}

fn accepts(kind: &str, value: &Value) -> bool {
    match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => value.as_f64().is_some_and(|n| n.fract() == 0.0),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        _ => true,
    }
}

// Leave compound equality to the adapter. Avoid recursive comparisons and
// accept mathematically equal numbers written with different JSON syntax.
fn could_equal(expected: &Value, value: &Value) -> bool {
    match expected {
        Value::Object(_) => value.is_object(),
        Value::Array(_) => value.is_array(),
        Value::Number(n) => value
            .as_number()
            .is_some_and(|v| compare(n, v).is_none_or(Ordering::is_eq)),
        _ => expected == value,
    }
}

fn compare(a: &Number, b: &Number) -> Option<Ordering> {
    if let (Some(a), Some(b)) = (a.as_i128(), b.as_i128()) {
        return Some(a.cmp(&b));
    }
    let order = a.as_f64()?.partial_cmp(&b.as_f64()?)?;
    // Mixed integer/float ties beyond exact f64 precision need the adapter.
    if order.is_eq() && a.is_f64() != b.is_f64() && a.as_f64()?.abs() >= (1u64 << 53) as f64 {
        return None;
    }
    Some(order)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn tool(schema: Value) -> ToolSpec {
        ToolSpec::new("lookup", "Look up records", schema, crate::ToolAccess::Read)
    }

    #[test]
    fn reports_the_first_bad_field_without_argument_values() {
        let spec = tool(json!({
            "required": ["rows"], "additionalProperties": false,
            "properties": {"rows": {
                "type": "array", "minItems": 1, "maxItems": 2,
                "items": {
                    "type": "object", "required": ["kind"],
                    "properties": {"kind": {"enum": ["a", "b"]}},
                    "additionalProperties": {"type": "boolean"}
                }
            }}
        }))
        .mcp("records", "lookup", "test");
        for (args, expected) in [
            (json!([]), "arguments must be an object"),
            (json!({}), "arguments.rows is required"),
            (json!({"rows": []}), "arguments.rows violates minItems"),
            (
                json!({"rows": [{}, {}, {}]}),
                "arguments.rows violates maxItems",
            ),
            (json!({"rows": [{}]}), "arguments.rows[0].kind is required"),
            (
                json!({"rows": [{"kind":"a"}, {"kind":"secret"}]}),
                "arguments.rows[1].kind",
            ),
            (
                json!({"rows": [{"kind":"a", "flag":"secret"}]}),
                "arguments.rows[0].flag",
            ),
            (
                json!({"rows": [{"kind":"a"}], "extra":"secret"}),
                "arguments.extra is not allowed",
            ),
        ] {
            let error = validate(&spec, &args).unwrap_err().to_string();
            assert!(error.contains(expected), "{error}");
            assert!(!error.contains("secret"));
        }
        validate(&spec, &json!({"rows": [{"kind":"b", "flag":true}]})).unwrap();
    }

    #[test]
    fn checks_unicode_lengths_and_numeric_bounds_without_coercion() {
        let spec = tool(json!({"properties": {
            "text": {"type": ["null", "string"], "minLength": 1, "maxLength": 2},
            "n": {"type":"integer", "exclusiveMinimum":0, "maximum":9007199254740992_u64},
            "version": {"const": 1}
        }}));
        validate(&spec, &json!({"text":"中文", "n":1.0, "version":1.0})).unwrap();
        validate(&spec, &json!({"text":null})).unwrap();
        for args in [
            json!({"text":""}),
            json!({"text":"abc"}),
            json!({"text":42}),
            json!({"n":0}),
            json!({"n":0.1}),
            json!({"n":"1"}),
            json!({"n":9007199254740993_u64}),
            json!({"version":2}),
        ] {
            assert!(validate(&spec, &args).is_err());
        }
    }

    #[test]
    fn leaves_extensions_and_compound_schemas_to_the_adapter() {
        let spec = tool(json!({
            "properties": {
                "x": {"oneOf": [{"type":"string"}, {"type":"number"}]},
                "y": {"type":"string", "nullable":true},
                "z": {"type":["string","custom"]},
                "tuple": {"prefixItems":[{"type":"number"}], "items":false}
            },
            "patternProperties": {"^tag_":{"type":"string"}}, "additionalProperties":false
        }));
        validate(
            &spec,
            &json!({"x":2, "y":null, "z":{}, "tuple":[1], "tag_a":"a"}),
        )
        .unwrap();
    }

    #[test]
    fn bounds_diagnostics_and_repeated_schema_work() {
        let key = "a\n中".repeat(1024);
        let spec = tool(json!({"additionalProperties":false}));
        let error = validate(&spec, &json!({(key):"secret"}))
            .unwrap_err()
            .to_string();
        assert!(error.len() < 256 && !error.contains('\n') && !error.contains("secret"));

        let spec = tool(json!({"additionalProperties":{"items":{"enum":vec![0; 256]}}}));
        let error = validate(&spec, &json!({"rows":vec![0; 256]})).unwrap_err();
        assert!(error.to_string().contains("validation limit"));

        let mut schema = json!({});
        let mut args = json!({});
        for _ in 0..=MAX_DEPTH {
            schema = json!({"additionalProperties": schema});
            args = json!({"nested": args});
        }
        let error = validate(&tool(schema), &args).unwrap_err().to_string();
        assert!(error.len() < 256 && error.contains("nesting limit"));
    }
}
