// Copyright 2024-2025 Golem Cloud
//
// Licensed under the Golem Source License v1.0 (the "License");
// you may not use this file except in compliance with the License.

use async_trait::async_trait;
use rust_mcp_sdk::{
    macros,
    mcp_server::{
        hyper_server, server_runtime, HyperServerOptions, McpServerOptions, ServerHandler,
    },
    schema::{
        CallToolError, CallToolRequestParams, CallToolResult, Implementation, InitializeResult,
        ListToolsResult, PaginatedRequestParams, ProtocolVersion, RpcError, ServerCapabilities,
        ServerCapabilitiesTools,
    },
    McpServer, StdioTransport, ToMcpServerHandler, TransportOptions,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[macros::mcp_tool(
    name = "component_list",
    description = "List deployed Golem component versions and metadata"
)]
#[derive(Debug, Deserialize, Serialize, macros::JsonSchema)]
pub struct ComponentListTool {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub component_name: Option<String>,
}

#[macros::mcp_tool(
    name = "component_get",
    description = "Get metadata for a deployed component"
)]
#[derive(Debug, Deserialize, Serialize, macros::JsonSchema)]
pub struct ComponentGetTool {
    pub component_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
}

#[macros::mcp_tool(
    name = "component_deploy",
    description = "Build and deploy one or more components"
)]
#[derive(Debug, Deserialize, Serialize, macros::JsonSchema)]
pub struct ComponentDeployTool {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub component_name: Option<Vec<String>>,
}

#[macros::mcp_tool(
    name = "worker_invoke",
    description = "Invoke a function on a Golem worker"
)]
#[derive(Debug, Deserialize, Serialize, macros::JsonSchema)]
pub struct WorkerInvokeTool {
    pub component_name: String,
    pub worker_name: String,
    pub function_name: String,
    #[serde(default)]
    pub arguments: Vec<String>,
    #[serde(default)]
    pub enqueue: bool,
}

#[macros::mcp_tool(name = "worker_list", description = "List workers for a component")]
#[derive(Debug, Deserialize, Serialize, macros::JsonSchema)]
pub struct WorkerListTool {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub component_name: Option<String>,
    #[serde(default)]
    pub filter: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_count: Option<u64>,
}

#[macros::mcp_tool(name = "api_definition_list", description = "List API definitions")]
#[derive(Debug, Deserialize, Serialize, macros::JsonSchema)]
pub struct ApiDefinitionListTool {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

#[macros::mcp_tool(
    name = "profile_list",
    description = "List configured Golem CLI profiles"
)]
#[derive(Debug, Deserialize, Serialize, macros::JsonSchema)]
pub struct ProfileListTool {}

fn extract_string(
    args: &Option<serde_json::Map<String, serde_json::Value>>,
    key: &str,
) -> Option<String> {
    args.as_ref()
        .and_then(|v| v.get(key))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}
fn extract_u64(
    args: &Option<serde_json::Map<String, serde_json::Value>>,
    key: &str,
) -> Option<u64> {
    args.as_ref()
        .and_then(|v| v.get(key))
        .and_then(|v| v.as_u64())
}
fn extract_bool(args: &Option<serde_json::Map<String, serde_json::Value>>, key: &str) -> bool {
    args.as_ref()
        .and_then(|v| v.get(key))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}
fn extract_string_array(
    args: &Option<serde_json::Map<String, serde_json::Value>>,
    key: &str,
) -> Vec<String> {
    args.as_ref()
        .and_then(|v| v.get(key))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|s| s.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

async fn run_golem_cli(args: &[&str]) -> Result<String, String> {
    let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("golem-cli"));
    let mut full_args = vec!["--format", "json"];
    full_args.extend_from_slice(args);
    let output = tokio::process::Command::new(&exe)
        .args(&full_args)
        .output()
        .await
        .map_err(|e| format!("Failed to spawn golem-cli: {e}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    } else {
        let err = String::from_utf8_lossy(&output.stderr).to_string();
        if err.is_empty() {
            Err(String::from_utf8_lossy(&output.stdout).to_string())
        } else {
            Err(err)
        }
    }
}

fn to_tool_result(result: Result<String, String>) -> CallToolResult {
    match result {
        Ok(output) => CallToolResult::text_content(vec![output.into()]),
        Err(err) => {
            let mut r = CallToolResult::text_content(vec![err.into()]);
            r.is_error = Some(true);
            r
        }
    }
}

#[derive(Default)]
pub struct GolemMcpHandler;

#[async_trait]
impl ServerHandler for GolemMcpHandler {
    async fn handle_list_tools_request(
        &self,
        _request: Option<PaginatedRequestParams>,
        _runtime: Arc<dyn McpServer>,
    ) -> std::result::Result<ListToolsResult, RpcError> {
        Ok(ListToolsResult {
            tools: vec![
                ComponentListTool::tool(),
                ComponentGetTool::tool(),
                ComponentDeployTool::tool(),
                WorkerInvokeTool::tool(),
                WorkerListTool::tool(),
                ApiDefinitionListTool::tool(),
                ProfileListTool::tool(),
            ],
            meta: None,
            next_cursor: None,
        })
    }

    async fn handle_call_tool_request(
        &self,
        params: CallToolRequestParams,
        _runtime: Arc<dyn McpServer>,
    ) -> std::result::Result<CallToolResult, CallToolError> {
        let args = &params.arguments;
        let result = match params.name.as_str() {
            "component_list" => {
                let mut cli = vec!["component".to_string(), "list".to_string()];
                if let Some(name) = extract_string(args, "component_name") {
                    cli.push(name);
                }
                let refs: Vec<&str> = cli.iter().map(|s| s.as_str()).collect();
                run_golem_cli(&refs).await
            }
            "component_get" => {
                let mut cli = vec![
                    "component".to_string(),
                    "get".to_string(),
                    extract_string(args, "component_name").unwrap_or_default(),
                ];
                if let Some(v) = extract_u64(args, "version") {
                    cli.push(v.to_string());
                }
                let refs: Vec<&str> = cli.iter().map(|s| s.as_str()).collect();
                run_golem_cli(&refs).await
            }
            "component_deploy" => {
                let mut cli = vec!["component".to_string(), "deploy".to_string()];
                cli.extend(extract_string_array(args, "component_name"));
                let refs: Vec<&str> = cli.iter().map(|s| s.as_str()).collect();
                run_golem_cli(&refs).await
            }
            "worker_invoke" => {
                let worker_ref = format!(
                    "{}/{}",
                    extract_string(args, "component_name").unwrap_or_default(),
                    extract_string(args, "worker_name").unwrap_or_default()
                );
                let mut cli = vec![
                    "worker".to_string(),
                    "invoke".to_string(),
                    worker_ref,
                    extract_string(args, "function_name").unwrap_or_default(),
                ];
                if extract_bool(args, "enqueue") {
                    cli.push("--enqueue".to_string());
                }
                cli.extend(extract_string_array(args, "arguments"));
                let refs: Vec<&str> = cli.iter().map(|s| s.as_str()).collect();
                run_golem_cli(&refs).await
            }
            "worker_list" => {
                let mut cli = vec!["worker".to_string(), "list".to_string()];
                if let Some(name) = extract_string(args, "component_name") {
                    cli.push("--component-name".to_string());
                    cli.push(name);
                }
                for f in extract_string_array(args, "filter") {
                    cli.push("--filter".to_string());
                    cli.push(f);
                }
                if let Some(m) = extract_u64(args, "max_count") {
                    cli.push("--max-count".to_string());
                    cli.push(m.to_string());
                }
                let refs: Vec<&str> = cli.iter().map(|s| s.as_str()).collect();
                run_golem_cli(&refs).await
            }
            "api_definition_list" => {
                let mut cli = vec![
                    "api".to_string(),
                    "definition".to_string(),
                    "list".to_string(),
                ];
                if let Some(id) = extract_string(args, "id") {
                    cli.push("--id".to_string());
                    cli.push(id);
                }
                let refs: Vec<&str> = cli.iter().map(|s| s.as_str()).collect();
                run_golem_cli(&refs).await
            }
            "profile_list" => run_golem_cli(&["profile", "list"]).await,
            other => Err(format!("Unknown tool: {other}")),
        };
        Ok(to_tool_result(result))
    }
}

pub fn server_info() -> InitializeResult {
    InitializeResult {
        server_info: Implementation {
            name: "golem-cli".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            title: Some("Golem CLI MCP Server".into()),
            description: Some("Expose Golem CLI commands as MCP tools".into()),
            icons: vec![],
            website_url: Some("https://golem.cloud".into()),
        },
        capabilities: ServerCapabilities {
            tools: Some(ServerCapabilitiesTools { list_changed: None }),
            ..Default::default()
        },
        protocol_version: ProtocolVersion::V2025_11_25.into(),
        instructions: Some(
            "Use tools to inspect and operate Golem resources through the CLI.".into(),
        ),
        meta: None,
    }
}

pub async fn start_stdio() -> anyhow::Result<()> {
    let transport = StdioTransport::new(TransportOptions::default())
        .map_err(|e: rust_mcp_sdk::TransportError| anyhow::anyhow!(e.to_string()))?;
    let handler = GolemMcpHandler.to_mcp_server_handler();
    let server = server_runtime::create_server(McpServerOptions {
        transport,
        handler,
        server_details: server_info(),
        task_store: None,
        client_task_store: None,
    });
    server
        .start()
        .await
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    Ok(())
}

pub async fn start_http(host: &str, port: u16) -> anyhow::Result<()> {
    let handler = GolemMcpHandler.to_mcp_server_handler();
    let server = hyper_server::create_server(
        server_info(),
        handler,
        HyperServerOptions {
            host: host.to_string(),
            port,
            ..Default::default()
        },
    );
    eprintln!(
        "Golem CLI MCP Server listening on http://{}:{}/mcp",
        host, port
    );
    server
        .start()
        .await
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_extracts_work() {
        let v = Some(
            serde_json::json!({"s":"x","n":7,"b":true,"a":["u","v"]})
                .as_object()
                .unwrap()
                .clone(),
        );
        assert_eq!(extract_string(&v, "s"), Some("x".into()));
        assert_eq!(extract_u64(&v, "n"), Some(7));
        assert!(extract_bool(&v, "b"));
        assert_eq!(extract_string_array(&v, "a"), vec!["u", "v"]);
    }

    #[test]
    fn tool_schemas_exist() {
        assert_eq!(ComponentListTool::tool().name, "component_list");
        assert_eq!(WorkerInvokeTool::tool().name, "worker_invoke");
        assert_eq!(ProfileListTool::tool().name, "profile_list");
    }
}
