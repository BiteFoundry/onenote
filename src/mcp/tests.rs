use bitefoundry_mcp::{
    handle_json_line, read_line_bounded, run_io, BoundedLine, LazyMcpHandler, INVALID_REQUEST,
    MAX_RPC_LINE_BYTES, METHOD_NOT_FOUND,
};
use serde_json::{json, Value};

use super::{
    args::{parse_optional_string_array, project_page_fields},
    catalog::tool_defs,
    handle_request_value, server_config, tool_definitions, LazyRuntimeHandler,
};
use crate::{config::AppConfig, graph::GraphClient, storage::Storage};

#[tokio::test]
async fn protocol_methods_need_no_runtime_and_never_initialize_lazy_handler() {
    let cfg = AppConfig::default();
    let lazy = LazyMcpHandler::new(tool_defs(), move || {
        Ok(LazyRuntimeHandler::new(cfg.clone()))
    });
    let server_cfg = server_config();

    let call = |msg: Value| {
        let lazy = &lazy;
        let server_cfg = &server_cfg;
        async move {
            let line = serde_json::to_string(&msg).unwrap();
            handle_json_line(&line, server_cfg, lazy)
                .await
                .map(|raw| serde_json::from_str::<Value>(&raw).unwrap())
        }
    };

    let init = call(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {}
    }))
    .await
    .expect("initialize returns response");
    assert_eq!(init["result"]["serverInfo"]["name"], "onenote-cli");
    assert!(!lazy.is_initialized());

    let ping = call(json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "ping",
        "params": {}
    }))
    .await;
    assert!(ping.is_some());
    assert!(!lazy.is_initialized());

    let list = call(json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/list",
        "params": {}
    }))
    .await
    .expect("tools/list returns response");
    let tools = list["result"]["tools"].as_array().expect("tools array");
    assert!(!tools.is_empty());
    assert!(!lazy.is_initialized());

    let notif = call(json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    }))
    .await;
    assert_eq!(notif, None);
    assert!(!lazy.is_initialized());

    let bogus = call(json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "bogus/method",
        "params": {}
    }))
    .await
    .expect("bogus returns error");
    assert_eq!(bogus["error"]["code"], METHOD_NOT_FOUND);
    assert!(!lazy.is_initialized());
}

#[tokio::test]
async fn read_only_get_page_rejects_invalid_scopes_before_runtime_opens() {
    let handler = LazyRuntimeHandler::new(AppConfig::default());
    let cfg = server_config()
        .with_read_only(true)
        .with_read_only_policy(bitefoundry_mcp::ReadOnlyPolicy::HideFromListAndReject);
    for key in ["group:../me/messages#|x", "site:a/b?foo=1|p1"] {
        let req = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"get_page","arguments":{"page":key}}});
        let raw = handle_json_line(&req.to_string(), &cfg, &handler)
            .await
            .unwrap();
        let reply: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(reply["result"]["isError"], true);
        assert!(raw.contains("Invalid OneNote scope ID"));
        assert!(handler.runtime.lock().await.is_none());
    }
}

#[tokio::test]
async fn oversized_stdio_frame_is_rejected_with_bounded_limit() {
    // Direct bounded reader check against an oversized line.
    let mut oversized = vec![b'a'; 128];
    oversized.push(b'\n');
    let mut cursor = tokio::io::BufReader::new(std::io::Cursor::new(oversized));
    assert_eq!(
        read_line_bounded(&mut cursor, 64).await.unwrap(),
        BoundedLine::TooLong
    );

    // Full run_io check with custom tight frame cap followed by a valid ping frame.
    let cfg = AppConfig::default();
    let lazy = LazyMcpHandler::new(tool_defs(), move || {
        Ok(LazyRuntimeHandler::new(cfg.clone()))
    });
    let mut input = "x".repeat(256);
    input.push('\n');
    input.push_str(r#"{"jsonrpc":"2.0","id":7,"method":"ping","params":{}}"#);
    input.push('\n');

    let mut output = Vec::new();
    run_io(
        server_config().with_max_line_bytes(128),
        lazy,
        tokio::io::BufReader::new(std::io::Cursor::new(input.into_bytes())),
        &mut output,
    )
    .await
    .unwrap();

    let lines: Vec<Value> = String::from_utf8(output)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["error"]["code"], INVALID_REQUEST);
    assert_eq!(lines[1]["id"], 7);
    assert_eq!(lines[1]["result"], json!({}));
    assert_eq!(server_config().max_line_bytes, MAX_RPC_LINE_BYTES);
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
        (
            "rename_notebook".into(),
            s(&["drive_id", "item_id", "name"]),
        ),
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
        text.contains("one Graph request per joined Team") && text.contains("ONENOTE_MAX_TEAMS")
    );

    let sections = find("list_sections")["description"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(sections.contains("pass notebook"), "{sections}");
    assert!(
        find("copy_page")["inputSchema"]["properties"]["wait_seconds"]["description"]
            .as_str()
            .unwrap()
            .contains("blocks")
    );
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
    let tools = tool_definitions();
    assert!(!tools.is_empty());

    for tool in &tools {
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
        OnenoteBlock, OnenoteBlockKind, OnenotePageDetail, OnenotePageSummary, OnenoteResource,
        OnenoteScope, OnenoteTagKind, RichSpan,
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
