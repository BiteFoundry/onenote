//! MCP argument validation and response projection helpers.

use anyhow::{bail, Result};
use serde_json::{json, Value};

pub(super) fn parse_bounded_limit(args: &Value, default: usize) -> Result<usize> {
    match args.get("limit") {
        None | Some(Value::Null) => Ok(default),
        Some(v) => {
            let Some(n) = v.as_i64() else {
                bail!("limit must be between 1 and 1000");
            };
            if !(1..=1000).contains(&n) {
                bail!("limit must be between 1 and 1000");
            }
            Ok(n as usize)
        }
    }
}

pub(super) fn required_str<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    let val = args
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Missing required string argument: `{key}`"))?;
    Ok(val)
}

pub(super) fn string_array(args: &Value, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn parse_optional_string_array(args: &Value, key: &str) -> Result<Option<Vec<String>>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(s) = item.as_str() else {
                    bail!("{key} must be an array of strings");
                };
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    out.push(trimmed.to_string());
                }
            }
            Ok(Some(out))
        }
        Some(_) => bail!("{key} must be an array of strings"),
    }
}

pub(super) fn project_page_fields(
    detail: &crate::models::OnenotePageDetail,
    fields: &[String],
) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("id".to_string(), json!(detail.summary.id));
    map.insert("page_key".to_string(), json!(detail.summary.page_key));
    map.insert("title".to_string(), json!(detail.summary.title));

    let mut missing: Vec<String> = Vec::new();
    for raw_field in fields {
        let field = raw_field.trim();
        if field.is_empty() {
            continue;
        }
        let value = match field {
            "id" | "summary.id" => Some(json!(detail.summary.id)),
            "page_key" | "summary.page_key" => Some(json!(detail.summary.page_key)),
            "title" | "summary.title" => Some(json!(detail.summary.title)),
            "summary" => Some(json!(detail.summary)),
            "scope" | "summary.scope" => Some(json!(detail.summary.scope)),
            "section_id" | "summary.section_id" => Some(json!(detail.summary.section_id)),
            "section_name" | "summary.section_name" => Some(json!(detail.summary.section_name)),
            "notebook_id" | "summary.notebook_id" => Some(json!(detail.summary.notebook_id)),
            "notebook_name" | "summary.notebook_name" => Some(json!(detail.summary.notebook_name)),
            "level" | "summary.level" => Some(json!(detail.summary.level)),
            "order" | "summary.order" => Some(json!(detail.summary.order)),
            "created_at" | "summary.created_at" => Some(json!(detail.summary.created_at)),
            "last_modified_at" | "summary.last_modified_at" => {
                Some(json!(detail.summary.last_modified_at))
            }
            "content_url" | "summary.content_url" => Some(json!(detail.summary.content_url)),
            "web_url" | "summary.web_url" => Some(json!(detail.summary.web_url)),
            "preview_text" | "summary.preview_text" => Some(json!(detail.summary.preview_text)),
            "has_todo" | "summary.has_todo" => Some(json!(detail.summary.has_todo)),
            "raw_xhtml" => Some(json!(detail.raw_xhtml)),
            "body_markdown" => Some(json!(detail.body_markdown)),
            "body_plain" => Some(json!(detail.body_plain)),
            "blocks" => Some(json!(detail.blocks)),
            "resources" => Some(json!(detail.resources)),
            "primary_div_id" => Some(json!(detail.primary_div_id)),
            "synced_at" => Some(json!(detail.synced_at)),
            _ => None,
        };
        if let Some(val) = value {
            let out_key = field.strip_prefix("summary.").unwrap_or(field);
            map.insert(out_key.to_string(), val);
        } else if !missing.iter().any(|m| m == field) {
            missing.push(field.to_string());
        }
    }

    if !missing.is_empty() {
        map.insert("missing_fields".to_string(), json!(missing));
    }
    Value::Object(map)
}
