use std::collections::BTreeMap;

use content_mcp_core::{CoreError, CoreResult};
use serde_json::{Map, Value};

/// Rendering context for `{{input.xxx}}`, `{{session.header.xxx}}`,
/// `{{session.cookie.xxx}}`, and `{{steps.<step_id>.<field>}}` expressions.
#[derive(Debug, Clone, Default)]
pub struct TemplateContext {
    pub input: Map<String, Value>,
    pub session_headers: BTreeMap<String, String>,
    pub session_cookies: BTreeMap<String, String>,
    pub steps: BTreeMap<String, Map<String, Value>>,
}

impl TemplateContext {
    pub fn from_input_value(input: &Value) -> Self {
        let map = input.as_object().cloned().unwrap_or_default();
        Self {
            input: map,
            ..Default::default()
        }
    }

    pub fn with_session_headers(mut self, headers: BTreeMap<String, String>) -> Self {
        for (k, v) in headers {
            if k.eq_ignore_ascii_case("cookie") {
                for pair in v.split(';') {
                    if let Some((ck, cv)) = pair.trim().split_once('=') {
                        self.session_cookies
                            .insert(ck.trim().to_string(), cv.trim().to_string());
                    }
                }
            }
            self.session_headers.insert(k.to_ascii_lowercase(), v);
        }
        self
    }

    pub fn set_step_outputs(&mut self, step_id: &str, outputs: Map<String, Value>) {
        self.steps.insert(step_id.to_string(), outputs);
    }

    /// Resolve a dotted variable path such as `input.title`, `session.header.authorization`,
    /// `session.cookie.sid`, or `steps.create.post_id`.
    pub fn resolve(&self, expr: &str) -> Option<Value> {
        let expr = expr.trim();
        if let Some(rest) = expr.strip_prefix("input.") {
            return lookup_value_path(&Value::Object(self.input.clone()), rest);
        }
        if let Some(rest) = expr.strip_prefix("session.header.") {
            let key = rest.to_ascii_lowercase();
            return self
                .session_headers
                .get(&key)
                .map(|v| Value::String(v.clone()));
        }
        if let Some(rest) = expr.strip_prefix("session.cookie.") {
            return self
                .session_cookies
                .get(rest)
                .map(|v| Value::String(v.clone()));
        }
        if let Some(rest) = expr.strip_prefix("steps.") {
            let (step_id, field_path) = rest.split_once('.')?;
            let step_map = self.steps.get(step_id)?;
            return lookup_value_path(&Value::Object(step_map.clone()), field_path);
        }
        None
    }

    /// Render a template string containing zero or more `{{...}}` placeholders.
    pub fn render_str(&self, template: &str) -> CoreResult<String> {
        let mut out = String::with_capacity(template.len());
        let mut rest = template;
        while let Some(start) = rest.find("{{") {
            out.push_str(&rest[..start]);
            let after_open = &rest[start + 2..];
            let Some(end) = after_open.find("}}") else {
                return Err(CoreError::InvalidArgument(format!(
                    "unclosed template expression in '{template}'"
                )));
            };
            let expr = after_open[..end].trim();
            match self.resolve(expr) {
                Some(val) => out.push_str(&value_to_string(&val)),
                None => {
                    return Err(CoreError::InvalidArgument(format!(
                        "unresolved template variable '{{{{{expr}}}}}'"
                    )));
                }
            }
            rest = &after_open[end + 2..];
        }
        out.push_str(rest);
        Ok(out)
    }

    /// Render a JSON value recursively. If a string is strictly a single `{{expr}}`,
    /// preserve the resolved JSON type (number/bool/array/object/string).
    pub fn render_value(&self, value: &Value) -> CoreResult<Value> {
        match value {
            Value::String(s) => {
                let trimmed = s.trim();
                if let Some(inner) = trimmed
                    .strip_prefix("{{")
                    .and_then(|x| x.strip_suffix("}}"))
                {
                    if !inner.contains("{{") && !inner.contains("}}") {
                        return self.resolve(inner).ok_or_else(|| {
                            CoreError::InvalidArgument(format!(
                                "unresolved template variable '{{{{{}}}}}'",
                                inner.trim()
                            ))
                        });
                    }
                }
                Ok(Value::String(self.render_str(s)?))
            }
            Value::Array(arr) => {
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    out.push(self.render_value(item)?);
                }
                Ok(Value::Array(out))
            }
            Value::Object(map) => {
                let mut out = Map::with_capacity(map.len());
                for (k, v) in map {
                    out.insert(k.clone(), self.render_value(v)?);
                }
                Ok(Value::Object(out))
            }
            other => Ok(other.clone()),
        }
    }
}

/// Extract all `{{var}}` variable names found in a template string.
pub fn extract_template_vars(template: &str) -> Vec<String> {
    let mut vars = Vec::new();
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            break;
        };
        let expr = after_open[..end].trim();
        if !expr.is_empty() {
            vars.push(expr.to_string());
        }
        rest = &after_open[end + 2..];
    }
    vars
}

/// Extract a value from JSON using either RFC 6901 JSON Pointer (`/data/id`)
/// or simple JSONPath (`$.data.id`, `$.items[0].name`).
pub fn extract_json_value(root: &Value, selector: &str) -> Option<Value> {
    let s = selector.trim();
    if s.starts_with('/') {
        return root.pointer(s).cloned();
    }
    if let Some(rest) = s.strip_prefix("$.") {
        return lookup_value_path(root, rest);
    }
    if s == "$" {
        return Some(root.clone());
    }
    lookup_value_path(root, s)
}

fn lookup_value_path(root: &Value, path: &str) -> Option<Value> {
    let mut current = root;
    for segment in path.split('.') {
        if segment.is_empty() {
            continue;
        }
        if let Some((name, idx_part)) = segment.split_once('[') {
            if !name.is_empty() {
                current = current.get(name)?;
            }
            let mut rem = idx_part;
            loop {
                let (idx_str, after) = rem.split_once(']')?;
                let idx: usize = idx_str.parse().ok()?;
                current = current.get(idx)?;
                if let Some(next_bracket) = after.strip_prefix('[') {
                    rem = next_bracket;
                } else {
                    break;
                }
            }
        } else {
            current = current.get(segment)?;
        }
    }
    Some(current.clone())
}

fn value_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn renders_input_session_and_steps() {
        let mut ctx = TemplateContext::from_input_value(&json!({
            "title": "Hello",
            "count": 3,
            "nested": { "tag": "rust" }
        }))
        .with_session_headers(BTreeMap::from([
            ("Authorization".into(), "Bearer tok-123".into()),
            ("Cookie".into(), "sid=abc; theme=dark".into()),
        ]));

        let mut step_out = Map::new();
        step_out.insert("post_id".into(), json!("p_42"));
        ctx.set_step_outputs("create", step_out);

        assert_eq!(
            ctx.render_str("https://cms.local/posts/{{steps.create.post_id}}?t={{input.title}}")
                .unwrap(),
            "https://cms.local/posts/p_42?t=Hello"
        );
        assert_eq!(
            ctx.render_str("{{session.header.authorization}}").unwrap(),
            "Bearer tok-123"
        );
        assert_eq!(ctx.render_str("{{session.cookie.sid}}").unwrap(), "abc");
        assert_eq!(
            ctx.render_value(&json!("{{input.count}}")).unwrap(),
            json!(3)
        );
    }

    #[test]
    fn extracts_json_pointer_and_jsonpath() {
        let body = json!({ "data": { "items": [{ "id": "item-9" }] } });
        assert_eq!(
            extract_json_value(&body, "/data/items/0/id"),
            Some(json!("item-9"))
        );
        assert_eq!(
            extract_json_value(&body, "$.data.items[0].id"),
            Some(json!("item-9"))
        );
    }
}
