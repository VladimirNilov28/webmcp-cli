//! Compact, size-bounded rendering of tool lists and invocation results.
//! Shared by the CLI and the MCP server so both produce the same shapes.

use serde_json::{Map, Value, json};

use crate::webmcp::{Invocation, ToolInfo};

/// Descriptions longer than this are cut in listings (full text: `tools NAME`).
pub const LIST_DESC_CHARS: usize = 240;
/// Error text longer than this is cut.
pub const ERROR_CHARS: usize = 500;

/// Cut `s` to at most `max` bytes on a char boundary. Returns the slice and whether it was cut.
pub fn cut(s: &str, max: usize) -> (&str, bool) {
    if s.len() <= max {
        return (s, false);
    }
    let mut i = max;
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    (&s[..i], true)
}

/// One-line argument summary, e.g. `a:number, b:number?, layer:enum(sauce|cheese)`.
/// `?` marks optional arguments. Saves tokens versus sending full JSON Schema in listings.
pub fn args_summary(schema: &Value) -> String {
    let Some(props) = schema.get("properties").and_then(Value::as_object) else {
        return String::new();
    };
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    props
        .iter()
        .map(|(name, p)| {
            let opt = if required.contains(&name.as_str()) {
                ""
            } else {
                "?"
            };
            format!("{name}:{}{opt}", type_of(p))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn type_of(p: &Value) -> String {
    if let Some(e) = p.get("enum").and_then(Value::as_array) {
        let vals: Vec<String> = e
            .iter()
            .take(8)
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v.to_string())
            })
            .collect();
        return format!("enum({})", vals.join("|"));
    }
    match p.get("type") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("|"),
        _ => "any".into(),
    }
}

/// Listing payload: names, short descriptions, argument summaries, and the revision.
/// Set `if_revision` to the revision from the previous call to get `unchanged` instead.
pub fn tools_listing(
    tab: &str,
    tools: &[ToolInfo],
    revision: u64,
    if_revision: Option<u64>,
) -> Value {
    if if_revision == Some(revision) {
        return json!({ "tab": tab, "revision": revision, "unchanged": true });
    }
    let items: Vec<Value> = tools
        .iter()
        .map(|t| {
            let (desc, _) = cut(&t.description, LIST_DESC_CHARS);
            json!({ "name": t.name, "description": desc, "args": args_summary(&t.input_schema) })
        })
        .collect();
    json!({ "tab": tab, "revision": revision, "count": items.len(), "tools": items })
}

/// Full detail for one tool, including its complete JSON Schema.
pub fn tool_detail(t: &ToolInfo) -> Value {
    json!({ "name": t.name, "description": t.description, "inputSchema": t.input_schema })
}

/// Result envelope for one invocation. Text-only results become `text`; other
/// outputs pass through as `output`. Text is capped at `max_bytes`.
pub fn invocation_envelope(tool: &str, inv: &Invocation, ms: u64, max_bytes: usize) -> Value {
    let mut m = Map::new();
    m.insert("ok".into(), Value::Bool(inv.status == "Completed"));
    m.insert("tool".into(), Value::String(tool.to_owned()));
    m.insert("ms".into(), json!(ms));
    if inv.status != "Completed" {
        m.insert("status".into(), Value::String(inv.status.clone()));
        if let Some(e) = &inv.error {
            let (e, cut_) = cut(e, ERROR_CHARS);
            m.insert(
                "error".into(),
                Value::String(if cut_ {
                    format!("{e}…")
                } else {
                    e.to_owned()
                }),
            );
        }
        return Value::Object(m);
    }
    match inv.output.as_ref().and_then(text_of) {
        Some(text) => {
            let (text, truncated) = cut(&text, max_bytes);
            m.insert("text".into(), Value::String(text.to_owned()));
            if truncated {
                m.insert("truncated".into(), Value::Bool(true));
            }
        }
        None => {
            let out = inv.output.clone().unwrap_or(Value::Null);
            let s = out.to_string();
            if s.len() > max_bytes {
                let (cut_s, _) = cut(&s, max_bytes);
                m.insert("output".into(), Value::String(cut_s.to_owned()));
                m.insert("truncated".into(), Value::Bool(true));
            } else {
                m.insert("output".into(), out);
            }
        }
    }
    Value::Object(m)
}

/// Joined text when the output is plain text or a `content` list of text items only.
fn text_of(output: &Value) -> Option<String> {
    if let Some(s) = output.as_str() {
        return Some(s.to_owned());
    }
    let items = output.get("content")?.as_array()?;
    let mut parts = Vec::with_capacity(items.len());
    for it in items {
        if it.get("type")?.as_str()? != "text" {
            return None;
        }
        parts.push(it.get("text")?.as_str()?);
    }
    Some(parts.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_respects_char_boundaries() {
        assert_eq!(cut("héllo", 2), ("h", true));
        assert_eq!(cut("abc", 10), ("abc", false));
    }

    #[test]
    fn summary_marks_optional_and_enums() {
        let s = json!({"type":"object","required":["a"],"properties":{
            "a":{"type":"number"},"layer":{"enum":["sauce","cheese"]},"tags":{"type":["string","null"]}}});
        assert_eq!(
            args_summary(&s),
            "a:number, layer:enum(sauce|cheese)?, tags:string|null?"
        );
        assert_eq!(args_summary(&json!({})), "");
    }

    #[test]
    fn envelope_text_and_limits() {
        let inv = Invocation {
            status: "Completed".into(),
            output: Some(json!({"content":[{"type":"text","text":"0123456789"}]})),
            error: None,
        };
        let e = invocation_envelope("t", &inv, 5, 4);
        assert_eq!(e["text"], "0123");
        assert_eq!(e["truncated"], true);
        assert_eq!(e["ok"], true);
    }

    #[test]
    fn envelope_error_is_compact() {
        let inv = Invocation {
            status: "Error".into(),
            output: None,
            error: Some("boom".into()),
        };
        let e = invocation_envelope("t", &inv, 1, 100);
        assert_eq!(e["ok"], false);
        assert_eq!(e["error"], "boom");
        assert!(e.get("output").is_none());
    }

    #[test]
    fn listing_unchanged_short_circuits() {
        let v = tools_listing("tab", &[], 7, Some(7));
        assert_eq!(v["unchanged"], true);
        assert!(v.get("tools").is_none());
    }
}
