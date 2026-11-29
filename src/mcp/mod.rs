//! Standalone Microsoft OneNote stdio MCP (Model Context Protocol, JSON-RPC 2.0) server (`onenote mcp`).
//!
//! Exposes these tools:
//! `whoami`, `list_notebooks`, `list_sections`, `list_pages`, `get_page`,
//! `create_notebook`, `create_section`, `rename_section`, `create_page`, `copy_page`, `append_page`, `update_block`, `update_page`,
//! `toggle_todo`, `delete_page`, `search_pages`, `download_resource`.

mod args;
mod catalog;
mod read;
mod write;

use std::io::{self, BufRead, Write};

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::{cli, config::AppConfig, graph::GraphClient, storage::Storage};

pub use catalog::tool_definitions;

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

pub async fn run(config: AppConfig) -> Result<()> {
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();
    let mut runtime: Option<(GraphClient, Storage)> = None;

    for line_res in stdin.lock().lines() {
        let line = match line_res {
            Ok(l) => l,
            Err(_) => break,
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {err}") }
                });
                writeln!(stdout, "{}", serde_json::to_string(&resp)?)?;
                stdout.flush()?;
                continue;
            }
        };
        if let Some(resp_opt) = handle_protocol_value(&req) {
            if let Some(resp) = resp_opt {
                writeln!(stdout, "{}", serde_json::to_string(&resp)?)?;
                stdout.flush()?;
            }
            continue;
        }
        let (graph, storage) = match runtime.as_ref() {
            Some(rt) => rt,
            None => {
                let params = req.get("params");
                let tool_name = params
                    .and_then(|p| p.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                let args = params.and_then(|p| p.get("arguments"));
                let is_search_local = matches!(tool_name, "search_pages" | "onenote_search_pages")
                    && args
                        .and_then(|a| a.get("refresh"))
                        .and_then(Value::as_bool)
                        != Some(true);
                let is_offline = args
                    .and_then(|a| a.get("offline"))
                    .and_then(Value::as_bool)
                    == Some(true);
                let mode = if is_search_local || is_offline {
                    cli::IdentityMode::LocalOnly
                } else {
                    cli::IdentityMode::AllowNetwork
                };
                match cli::open_mcp_runtime(&config, mode).await {
                    Ok(rt) => runtime.insert(rt),
                    Err(err) => {
                        let id = req.get("id").cloned().unwrap_or(Value::Null);
                        let resp = json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "content": [{ "type": "text", "text": format!("Error: {err:#}") }],
                                "isError": true,
                            }
                        });
                        writeln!(stdout, "{}", serde_json::to_string(&resp)?)?;
                        stdout.flush()?;
                        continue;
                    }
                }
            }
        };
        if let Some(resp) = handle_request_value(&config, graph, storage, req).await {
            writeln!(stdout, "{}", serde_json::to_string(&resp)?)?;
            stdout.flush()?;
        }
    }
    Ok(())
}

/// Answers every method that needs no runtime. Returns None for tools/call.
pub fn handle_protocol_value(req: &Value) -> Option<Option<Value>> {
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");

    if method == "notifications/initialized" || method.starts_with("notifications/") {
        return Some(None);
    }

    let id = id.unwrap_or(Value::Null);
    match method {
        "initialize" => Some(Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "onenote-cli",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }
        }))),
        "ping" => Some(Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {}
        }))),
        "tools/list" => Some(Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "tools": tool_definitions() }
        }))),
        "tools/call" => None,
        other => Some(Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32601,
                "message": format!("Method not found: {other}")
            }
        }))),
    }
}

/// Handles a single JSON-RPC 2.0 MCP message and returns an optional JSON response (`None` for notifications).
pub async fn handle_request_value(
    config: &AppConfig,
    graph: &GraphClient,
    storage: &Storage,
    req: Value,
) -> Option<Value> {
    if let Some(resp) = handle_protocol_value(&req) {
        return resp;
    }

    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
    let tool_name = params
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    match dispatch_tool(config, graph, storage, tool_name, &args).await {
        Ok(result_val) => {
            let is_error = tool_name == "copy_page" && result_val["ok"] == false;
            let text = serde_json::to_string_pretty(&result_val)
                .unwrap_or_else(|_| result_val.to_string());
            Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "content": [{ "type": "text", "text": text }],
                    "structuredContent": result_val,
                    "isError": is_error,
                }
            }))
        }
        Err(err) => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "content": [{ "type": "text", "text": format!("Error: {err}") }],
                "isError": true,
            }
        })),
    }
}

async fn dispatch_tool(
    config: &AppConfig,
    graph: &GraphClient,
    storage: &Storage,
    name: &str,
    args: &Value,
) -> Result<Value> {
    match name {
        "whoami" => read::whoami(graph).await,
        "list_notebooks" | "onenote_list_notebooks" => {
            read::list_notebooks(graph, storage, args).await
        }
        "list_sections" | "onenote_list_sections" => {
            read::list_sections(graph, storage, args).await
        }
        "list_pages" | "onenote_list_pages" => read::list_pages(graph, storage, args).await,
        "get_page" | "onenote_get_page" => read::get_page(graph, storage, args).await,
        "create_notebook" | "onenote_create_notebook" => {
            write::create_notebook(graph, storage, args).await
        }
        "rename_notebook" => write::rename_notebook(graph, args).await,
        "create_section" | "onenote_create_section" => {
            write::create_section(graph, storage, args).await
        }
        "rename_section" => write::rename_section(config, graph, storage, args).await,
        #[cfg(windows)]
        "desktop_set_page_level" => write::desktop_set_page_level(args).await,
        #[cfg(windows)]
        "desktop_rename_section" => write::desktop_rename_section(args).await,
        "create_page" | "onenote_create_page" => write::create_page(graph, storage, args).await,
        "copy_page" => write::copy_page(config, graph, args).await,
        "append_page" | "onenote_append_page" => write::append_page(graph, storage, args).await,
        "update_block" | "update_page" | "onenote_update_page" => {
            write::update_page(config, graph, storage, args).await
        }
        "toggle_todo" | "onenote_toggle_todo" => {
            write::toggle_todo(config, graph, storage, args).await
        }
        "delete_page" | "onenote_delete_page" => {
            write::delete_page(config, graph, storage, args).await
        }
        "search_pages" | "onenote_search_pages" => read::search_pages(graph, storage, args).await,
        "download_resource" | "onenote_download_resource" => {
            read::download_resource(config, graph, storage, args).await
        }
        unknown => bail!("Unknown MCP tool: {unknown}"),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        args::{parse_optional_string_array, project_page_fields},
        *,
    };

    #[test]
    fn protocol_methods_need_no_runtime() {
        let init = handle_protocol_value(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {}
        }));
        let init_val = init
            .expect("initialize handled")
            .expect("initialize returns response");
        assert!(init_val["result"]["serverInfo"].is_object());

        let ping = handle_protocol_value(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "ping",
            "params": {}
        }));
        assert!(ping.expect("ping handled").is_some());

        let list = handle_protocol_value(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/list",
            "params": {}
        }));
        let list_val = list
            .expect("tools/list handled")
            .expect("tools/list returns response");
        let tools = list_val["result"]["tools"].as_array().expect("tools array");
        assert!(!tools.is_empty());

        let notif = handle_protocol_value(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }));
        assert_eq!(notif, Some(None));

        let call = handle_protocol_value(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "whoami", "arguments": {} }
        }));
        assert_eq!(call, None);

        let bogus = handle_protocol_value(&json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "bogus/method",
            "params": {}
        }));
        let bogus_val = bogus
            .expect("bogus handled")
            .expect("bogus returns error");
        assert!(bogus_val["error"].is_object());
    }

    /// Name, required arguments and property keys of every tool, sorted by name.
    fn schema_snapshot() -> Vec<(String, Vec<String>, Vec<String>)> {
        let mut out: Vec<_> = tool_definitions()
            .iter()
            .map(|tool| {
                let schema = &tool["inputSchema"];
                let required = schema["required"]
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .map(|v| v.as_str().unwrap().to_string())
                            .collect()
                    })
                    .unwrap_or_default();
                let mut props: Vec<String> = schema["properties"]
                    .as_object()
                    .map(|p| p.keys().cloned().collect())
                    .unwrap_or_default();
                props.sort();
                (tool["name"].as_str().unwrap().to_string(), required, props)
            })
            .collect();
        out.sort();
        out
    }

    #[test]
    fn tool_names_and_required_arguments_are_unchanged() {
        let got: Vec<(String, Vec<String>)> = schema_snapshot()
            .into_iter()
            .map(|(name, required, _)| (name, required))
            .collect();
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        #[allow(unused_mut)]
        let mut want: Vec<(String, Vec<String>)> = vec![
            ("append_page".into(), s(&["page", "markdown"])),
            ("copy_page".into(), s(&["page", "section"])),
            ("create_notebook".into(), s(&["name"])),
            ("create_page".into(), s(&["section", "title"])),
            ("create_section".into(), s(&["notebook", "name"])),
            ("delete_page".into(), s(&["page", "confirm"])),
            ("download_resource".into(), s(&["page"])),
            ("get_page".into(), s(&["page"])),
            ("list_notebooks".into(), s(&[])),
            ("list_pages".into(), s(&["section"])),
            ("list_sections".into(), s(&[])),
            ("rename_notebook".into(), s(&["drive_id", "item_id", "name"])),
            ("rename_section".into(), s(&["section", "name"])),
            ("search_pages".into(), s(&["query"])),
            ("toggle_todo".into(), s(&["page"])),
            ("update_block".into(), s(&["page"])),
            ("update_page".into(), s(&["page"])),
            ("whoami".into(), s(&[])),
        ];
        #[cfg(windows)]
        {
            want.push(("desktop_rename_section".into(), s(&["section_id", "name"])));
            want.push(("desktop_set_page_level".into(), s(&["page_id", "level"])));
            want.sort();
        }
        assert_eq!(got, want);
    }

    #[test]
    fn tool_descriptions_state_their_cost_and_stay_short() {
        let tools = tool_definitions();
        let find = |name: &str| {
            tools
                .iter()
                .find(|t| t["name"] == name)
                .unwrap_or_else(|| panic!("tool {name} missing"))
                .clone()
        };
        for tool in &tools {
            let name = tool["name"].as_str().unwrap();
            let description = tool["description"].as_str().unwrap();
            assert!(
                description.len() <= 400,
                "{name} description is {} chars",
                description.len()
            );
            for key in ["refresh", "offline"] {
                if let Some(prop) = tool["inputSchema"]["properties"].get(key) {
                    let text = prop["description"].as_str().unwrap_or_default();
                    assert!(!text.trim().is_empty(), "{name}.{key} has no description");
                }
            }
        }

        let search = find("search_pages");
        let text = search["description"].as_str().unwrap();
        assert!(
            text.contains("no network") && text.contains("full account sync"),
            "{text}"
        );
        let refresh = search["inputSchema"]["properties"]["refresh"]["description"]
            .as_str()
            .unwrap();
        assert!(refresh.contains("Expensive"), "{refresh}");

        let notebooks = find("list_notebooks");
        let text = notebooks["description"].as_str().unwrap();
        assert!(
            text.contains("one Graph request per joined Team")
                && text.contains("ONENOTE_MAX_TEAMS")
        );

        let sections = find("list_sections")["description"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(sections.contains("pass notebook"), "{sections}");
        assert!(find("copy_page")["inputSchema"]["properties"]["wait_seconds"]["description"]
            .as_str()
            .unwrap()
            .contains("blocks"));
        assert!(find("download_resource")["description"]
            .as_str()
            .unwrap()
            .contains("full binary"));

        let get_page = find("get_page");
        let fields_prop = &get_page["inputSchema"]["properties"]["fields"];
        assert_eq!(fields_prop["type"], "array");
        assert_eq!(fields_prop["items"]["type"], "string");
        assert!(!fields_prop["description"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .is_empty());
    }

    #[test]
    fn every_tool_has_valid_annotations_and_strict_schema() {
        let tools = tool_definitions();
        assert!(!tools.is_empty());

        for tool in &tools {
            let name = tool["name"].as_str().expect("tool name");
            let ann = tool["annotations"]
                .as_object()
                .unwrap_or_else(|| panic!("{name} is missing annotations object"));
            assert!(
                ann.get("title")
                    .and_then(Value::as_str)
                    .is_some_and(|t| !t.trim().is_empty()),
                "{name} annotations.title must be a non-empty string"
            );
            for key in [
                "readOnlyHint",
                "destructiveHint",
                "idempotentHint",
                "openWorldHint",
            ] {
                assert!(
                    ann.get(key).is_some_and(Value::is_boolean),
                    "{name} annotations.{key} must be a boolean"
                );
            }
            assert_eq!(
                ann["openWorldHint"],
                json!(true),
                "{name} annotations.openWorldHint should be true"
            );
            if ann["readOnlyHint"] == json!(true) {
                assert_eq!(
                    ann["destructiveHint"],
                    json!(false),
                    "{name} cannot be both readOnly and destructive"
                );
            }

            let schema = &tool["inputSchema"];
            assert_eq!(
                schema["type"], "object",
                "{name} inputSchema.type must be object"
            );
            assert_eq!(
                schema["additionalProperties"],
                json!(false),
                "{name} inputSchema.additionalProperties must be false"
            );
        }

        let delete = tools
            .iter()
            .find(|t| t["name"] == "delete_page")
            .expect("delete_page present");
        assert_eq!(delete["annotations"]["readOnlyHint"], json!(false));
        assert_eq!(delete["annotations"]["destructiveHint"], json!(true));
    }

    #[test]
    fn every_tool_property_has_non_empty_description() {
        let list = handle_protocol_value(&json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/list",
            "params": {}
        }))
        .expect("tools/list handled")
        .expect("tools/list returns response");
        let tools = list["result"]["tools"].as_array().expect("tools array");
        assert!(!tools.is_empty());

        for tool in tools {
            let tool_name = tool["name"].as_str().expect("tool name");
            let props = tool["inputSchema"]["properties"]
                .as_object()
                .unwrap_or_else(|| panic!("{tool_name} inputSchema.properties missing"));
            for (prop_name, prop_schema) in props {
                let desc = prop_schema
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim();
                assert!(
                    !desc.is_empty(),
                    "{tool_name}.{prop_name} is missing a non-empty description"
                );
            }
        }
    }

    fn sample_page_detail() -> crate::models::OnenotePageDetail {
        use crate::models::{
            OnenoteBlock, OnenoteBlockKind, OnenotePageDetail, OnenotePageSummary,
            OnenoteResource, OnenoteScope, OnenoteTagKind, RichSpan,
        };
        OnenotePageDetail {
            summary: OnenotePageSummary {
                page_key: "me|page-42".to_string(),
                id: "page-42".to_string(),
                scope: OnenoteScope::Me,
                section_id: "sec-1".to_string(),
                section_name: Some("Notes".to_string()),
                notebook_id: Some("nb-1".to_string()),
                notebook_name: Some("Work".to_string()),
                title: "Architecture Spec".to_string(),
                level: 0,
                order: 3,
                created_at: Some("2026-01-01T00:00:00Z".to_string()),
                last_modified_at: Some("2026-01-02T12:00:00Z".to_string()),
                content_url: Some(
                    "https://graph.microsoft.com/v1.0/me/onenote/pages/page-42/content".to_string(),
                ),
                web_url: Some("https://onedrive.live.com/page-42".to_string()),
                preview_text: Some("Short preview".to_string()),
                has_todo: true,
            },
            raw_xhtml: "<html><body><p id=\"p:{1}\">Huge raw HTML</p></body></html>".to_string(),
            body_markdown: "# Architecture Spec\n- [ ] Ship fields projection".to_string(),
            body_plain: "Architecture Spec\nShip fields projection".to_string(),
            blocks: vec![OnenoteBlock {
                element_id: Some("p:{1}".to_string()),
                tag: Some(OnenoteTagKind::Todo { completed: false }),
                raw_html: Some(
                    "<p id=\"p:{1}\" data-tag=\"to-do\">Ship fields projection</p>".to_string(),
                ),
                kind: OnenoteBlockKind::Paragraph {
                    spans: vec![RichSpan::plain("Ship fields projection")],
                },
            }],
            resources: vec![OnenoteResource {
                element_id: Some("img:{2}".to_string()),
                resource_url: "https://graph.microsoft.com/v1.0/me/onenote/resources/res-1/$value"
                    .to_string(),
                fullres_url: None,
                mime_type: "image/png".to_string(),
                file_name: Some("diagram.png".to_string()),
                is_image: true,
                alt_text: Some("System diagram".to_string()),
            }],
            primary_div_id: Some("div:{root}".to_string()),
            synced_at: Some("2026-01-02T12:05:00Z".to_string()),
        }
    }

    #[test]
    fn get_page_fields_projection_returns_requested_fields_without_raw_xhtml() {
        let detail = sample_page_detail();
        let projected = project_page_fields(
            &detail,
            &[
                "blocks".to_string(),
                "resources".to_string(),
                "summary.created_at".to_string(),
                "web_url".to_string(),
                "primary_div_id".to_string(),
            ],
        );

        assert_eq!(projected["id"], "page-42");
        assert_eq!(projected["page_key"], "me|page-42");
        assert_eq!(projected["title"], "Architecture Spec");
        assert_eq!(projected["blocks"].as_array().unwrap().len(), 1);
        assert_eq!(projected["blocks"][0]["element_id"], "p:{1}");
        assert_eq!(projected["resources"].as_array().unwrap().len(), 1);
        assert_eq!(projected["resources"][0]["file_name"], "diagram.png");
        assert_eq!(projected["created_at"], "2026-01-01T00:00:00Z");
        assert_eq!(projected["web_url"], "https://onedrive.live.com/page-42");
        assert_eq!(projected["primary_div_id"], "div:{root}");

        assert!(projected.get("raw_xhtml").is_none());
        assert!(projected.get("body_markdown").is_none());
        assert!(projected.get("body_plain").is_none());
        assert!(projected.get("missing_fields").is_none());
    }

    #[test]
    fn get_page_fields_projection_reports_unknown_fields_in_missing_fields() {
        let detail = sample_page_detail();
        let projected = project_page_fields(
            &detail,
            &[
                "body_markdown".to_string(),
                "client_url".to_string(),
                "created_by".to_string(),
                "client_url".to_string(),
            ],
        );

        assert_eq!(projected["id"], "page-42");
        assert_eq!(projected["title"], "Architecture Spec");
        assert_eq!(
            projected["body_markdown"],
            "# Architecture Spec\n- [ ] Ship fields projection"
        );
        assert_eq!(
            projected["missing_fields"],
            json!(["client_url", "created_by"])
        );
        assert!(projected.get("raw_xhtml").is_none());
    }

    #[test]
    fn parse_optional_string_array_validates_types() {
        assert_eq!(
            parse_optional_string_array(&json!({}), "fields").unwrap(),
            None
        );
        assert_eq!(
            parse_optional_string_array(&json!({"fields": null}), "fields").unwrap(),
            None
        );
        assert_eq!(
            parse_optional_string_array(&json!({"fields": [" blocks ", "", "web_url"]}), "fields")
                .unwrap(),
            Some(vec!["blocks".to_string(), "web_url".to_string()])
        );
        assert!(parse_optional_string_array(&json!({"fields": "blocks"}), "fields").is_err());
        assert!(parse_optional_string_array(&json!({"fields": ["blocks", 42]}), "fields").is_err());
    }

    #[tokio::test]
    async fn mcp_get_page_handler_supports_offline_fields_projection() {
        let detail = sample_page_detail();
        let storage = Storage::open_in_memory().unwrap();
        storage.upsert_onenote_page_detail(&detail).unwrap();

        let cfg = AppConfig::default();
        let auth = crate::auth::AuthManager::from_tokens(
            cfg.clone(),
            crate::auth::StoredTokens {
                access_token: "test-token".to_string(),
                refresh_token: None,
                expires_at: chrono::Utc::now().timestamp() + 3600,
                client_id: "cid".to_string(),
                tenant_id: "tid".to_string(),
                user_id: Some("user-1".to_string()),
                user_display_name: None,
                user_email: None,
                auth_mode: "access_token".to_string(),
            },
        );
        let graph = GraphClient::new(cfg.clone(), auth).unwrap();

        let resp = handle_request_value(
            &cfg,
            &graph,
            &storage,
            json!({
                "jsonrpc": "2.0",
                "id": 99,
                "method": "tools/call",
                "params": {
                    "name": "get_page",
                    "arguments": {
                        "page": "me|page-42",
                        "offline": true,
                        "fields": ["blocks", "web_url", "nonexistent_meta"]
                    }
                }
            }),
        )
        .await
        .expect("tools/call returns response");

        assert_eq!(resp["result"]["isError"], false);
        let page = &resp["result"]["structuredContent"]["page"];
        assert_eq!(page["id"], "page-42");
        assert_eq!(page["title"], "Architecture Spec");
        assert_eq!(page["blocks"].as_array().unwrap().len(), 1);
        assert_eq!(page["web_url"], "https://onedrive.live.com/page-42");
        assert_eq!(page["missing_fields"], json!(["nonexistent_meta"]));
        assert!(page.get("raw_xhtml").is_none());
        assert!(page.get("body_markdown").is_none());
    }
}
