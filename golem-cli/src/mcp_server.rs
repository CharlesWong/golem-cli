// Copyright 2024-2025 Golem Cloud
//
// Licensed under the Golem Source License v1.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://license.golem.cloud/LICENSE
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! MCP (Model Context Protocol) server for Golem CLI.
//!
//! Exposes all Golem CLI commands as MCP tools so that AI agents (e.g. Claude Code,
//! Cursor, Zed, VS Code Copilot) can orchestrate Golem deployments autonomously.
//!
//! # Usage
//!
//! ```bash
//! # stdio transport (default)
//! golem-cli mcp
//! golem-cli mcp --stdio
//!
//! # Streamable HTTP transport
//! golem-cli mcp --port 1232
//! ```

use async_trait::async_trait;
use rust_mcp_sdk::{
    McpServer,
    mcp_server::{HyperServerOptions, ServerHandler, hyper_server, server_runtime},
    schema::{
        CallToolError, CallToolRequestParams, CallToolResult, Implementation, InitializeResult,
        ListResourcesResult, ListToolsResult, PaginatedRequestParams, ProtocolVersion,
        ReadResourceRequestParams, ReadResourceResult, ReadResourceContent, Resource,
        RpcError, ServerCapabilities, ServerCapabilitiesResources, ServerCapabilitiesTools,
        TextContent, TextResourceContents, Tool, ToolInputSchema,
    },
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;
use tokio::process::Command;

// ─────────────────────────────────────────────────────────────────────────────
// Public entry point
// ─────────────────────────────────────────────────────────────────────────────

/// Start the Golem CLI MCP server.
///
/// - `port == 0` **or** `stdio == true`  → stdio transport  
/// - `port > 0`                          → Streamable HTTP on `0.0.0.0:<port>`
pub async fn start(port: u16, stdio: bool) -> anyhow::Result<()> {
    let server_info = build_server_info();
    let handler = GolemMcpHandler.to_mcp_server_handler();

    if port == 0 || stdio {
        let transport =
            rust_mcp_sdk::StdioTransport::new(rust_mcp_sdk::TransportOptions::default())?;
        let server = server_runtime::create_server(server_info, transport, handler);
        eprintln!("Golem CLI MCP Server listening on stdio");
        server.start().await?;
    } else {
        let server = hyper_server::create_server(
            server_info,
            handler,
            HyperServerOptions {
                host: "0.0.0.0".to_string(),
                port,
                ..Default::default()
            },
        );
        eprintln!("Golem CLI MCP Server listening on http://0.0.0.0:{port}");
        server.start().await?;
    }
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────────
// Server metadata
// ─────────────────────────────────────────────────────────────────────────────

fn build_server_info() -> InitializeResult {
    InitializeResult {
        server_info: Implementation {
            name: "golem-cli-mcp".into(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            title: Some("Golem CLI MCP Server".into()),
            description: Some(
                "Exposes all Golem CLI commands as MCP tools for AI-agent orchestration."
                    .into(),
            ),
            icons: vec![],
            website_url: Some("https://golem.cloud".into()),
        },
        capabilities: ServerCapabilities {
            tools: Some(ServerCapabilitiesTools {
                list_changed: Some(false),
            }),
            resources: Some(ServerCapabilitiesResources {
                list_changed: Some(false),
                subscribe: Some(false),
            }),
            ..Default::default()
        },
        protocol_version: ProtocolVersion::V2025_11_25.into(),
        instructions: Some(
            "Each tool maps to a Golem CLI subcommand. \
             Pass 'args' as a JSON array of CLI flags and values, \
             exactly as you would on the command line after the implicit prefix."
                .into(),
        ),
        meta: None,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Tool catalogue
// ─────────────────────────────────────────────────────────────────────────────

/// Static description of every MCP tool this server exposes.
struct ToolSpec {
    /// MCP tool name (snake_case).
    name: &'static str,
    /// Human-readable description shown to the LLM.
    description: &'static str,
    /// Example value for the `args` parameter (shown in the schema).
    args_example: &'static str,
    /// CLI argv prefix prepended automatically before the caller-supplied args.
    /// Empty for the generic `golem_cli` passthrough.
    cli_prefix: &'static [&'static str],
}

/// Build a `ToolInputSchema` with a single `args: string[]` property.
fn args_input_schema(example: &str) -> ToolInputSchema {
    let mut prop = serde_json::Map::new();
    prop.insert("type".to_string(), json!("array"));
    prop.insert("items".to_string(), json!({"type": "string"}));
    prop.insert(
        "description".to_string(),
        json!(format!("CLI arguments. Example: {example}")),
    );

    let mut properties = HashMap::new();
    properties.insert("args".to_string(), prop);

    ToolInputSchema::new(
        vec!["args".to_string()],
        Some(properties),
        None,
    )
}

const TOOLS: &[ToolSpec] = &[
    // ── Worker ───────────────────────────────────────────────────────────
    ToolSpec {
        name: "worker_new",
        description: "Create a new worker. Required: --worker-name <component/worker>. Optional: positional arguments, -e KEY=VAL.",
        args_example: r#"["--worker-name", "my-component/my-worker"]"#,
        cli_prefix: &["worker", "new"],
    },
    ToolSpec {
        name: "worker_invoke",
        description: "Invoke a function on a worker. Required: --worker-name, function_name. Optional: WAVE-format arguments, --enqueue, --idempotency-key, --stream.",
        args_example: r#"["--worker-name", "my-component/my-worker", "my-function", "\"arg1\""]"#,
        cli_prefix: &["worker", "invoke"],
    },
    ToolSpec {
        name: "worker_get",
        description: "Get metadata for a specific worker.",
        args_example: r#"["--worker-name", "my-component/my-worker"]"#,
        cli_prefix: &["worker", "get"],
    },
    ToolSpec {
        name: "worker_delete",
        description: "Delete a worker.",
        args_example: r#"["--worker-name", "my-component/my-worker"]"#,
        cli_prefix: &["worker", "delete"],
    },
    ToolSpec {
        name: "worker_list",
        description: "List workers. Optional: --component-name, --filter, --scan-cursor, --max-count, --precise.",
        args_example: r#"["--component-name", "my-component"]"#,
        cli_prefix: &["worker", "list"],
    },
    ToolSpec {
        name: "worker_interrupt",
        description: "Interrupt a running worker.",
        args_example: r#"["--worker-name", "my-component/my-worker"]"#,
        cli_prefix: &["worker", "interrupt"],
    },
    ToolSpec {
        name: "worker_resume",
        description: "Resume an interrupted worker.",
        args_example: r#"["--worker-name", "my-component/my-worker"]"#,
        cli_prefix: &["worker", "resume"],
    },
    ToolSpec {
        name: "worker_update",
        description: "Update a worker. Optional: mode (auto|manual), target_version, --await.",
        args_example: r#"["--worker-name", "my-component/my-worker", "auto"]"#,
        cli_prefix: &["worker", "update"],
    },
    ToolSpec {
        name: "worker_oplog",
        description: "Dump a worker's oplog. Optional: --from <index>, --query <lucene>.",
        args_example: r#"["--worker-name", "my-component/my-worker"]"#,
        cli_prefix: &["worker", "oplog"],
    },
    ToolSpec {
        name: "worker_revert",
        description: "Revert a worker. Provide --last-oplog-index OR --number-of-invocations.",
        args_example: r#"["--worker-name", "my-component/my-worker", "--number-of-invocations", "1"]"#,
        cli_prefix: &["worker", "revert"],
    },
    ToolSpec {
        name: "worker_cancel_invocation",
        description: "Cancel an enqueued (not-yet-started) invocation. Positional: <idempotency-key>.",
        args_example: r#"["--worker-name", "my-component/my-worker", "<idempotency-key>"]"#,
        cli_prefix: &["worker", "cancel-invocation"],
    },
    ToolSpec {
        name: "worker_simulate_crash",
        description: "Simulate a crash on a worker for testing. The worker recovers automatically.",
        args_example: r#"["--worker-name", "my-component/my-worker"]"#,
        cli_prefix: &["worker", "simulate-crash"],
    },
    // ── Component ────────────────────────────────────────────────────────
    ToolSpec {
        name: "component_list",
        description: "List deployed component versions. Optional: --component-name filter.",
        args_example: r#"[]"#,
        cli_prefix: &["component", "list"],
    },
    ToolSpec {
        name: "component_get",
        description: "Get metadata for the latest or a specific version of a component. Optional: --component-name, positional version.",
        args_example: r#"["--component-name", "my-component"]"#,
        cli_prefix: &["component", "get"],
    },
    ToolSpec {
        name: "component_new",
        description: "Create a new component from a template in the current application. Optional: template, component_name.",
        args_example: r#"[]"#,
        cli_prefix: &["component", "new"],
    },
    ToolSpec {
        name: "component_build",
        description: "Build component(s). Optional: --component-name.",
        args_example: r#"[]"#,
        cli_prefix: &["component", "build"],
    },
    ToolSpec {
        name: "component_deploy",
        description: "Build and deploy component(s) and their HTTP APIs. Optional: --component-name.",
        args_example: r#"[]"#,
        cli_prefix: &["component", "deploy"],
    },
    ToolSpec {
        name: "component_clean",
        description: "Clean build artefacts for component(s). Optional: --component-name.",
        args_example: r#"[]"#,
        cli_prefix: &["component", "clean"],
    },
    ToolSpec {
        name: "component_update_workers",
        description: "Update all workers of a component to the latest version. Optional: --component-name, --update-mode, --await.",
        args_example: r#"["--component-name", "my-component"]"#,
        cli_prefix: &["component", "update-workers"],
    },
    ToolSpec {
        name: "component_redeploy_workers",
        description: "Redeploy all workers of a component using the latest version.",
        args_example: r#"["--component-name", "my-component"]"#,
        cli_prefix: &["component", "redeploy-workers"],
    },
    ToolSpec {
        name: "component_add_dependency",
        description: "Add or update a component dependency. Provide --component-name and one of --target-component-name, --target-component-path, or --target-component-url.",
        args_example: r#"["--component-name", "my-component", "--target-component-name", "dep"]"#,
        cli_prefix: &["component", "add-dependency"],
    },
    ToolSpec {
        name: "component_templates",
        description: "List or search available component templates. Optional: filter string.",
        args_example: r#"[]"#,
        cli_prefix: &["component", "templates"],
    },
    // ── App ──────────────────────────────────────────────────────────────
    ToolSpec {
        name: "app_build",
        description: "Build the full application (all components) in the current directory.",
        args_example: r#"[]"#,
        cli_prefix: &["app", "build"],
    },
    ToolSpec {
        name: "app_deploy",
        description: "Deploy the full application: build, upload components, and deploy APIs.",
        args_example: r#"[]"#,
        cli_prefix: &["app", "deploy"],
    },
    ToolSpec {
        name: "app_clean",
        description: "Clean build artefacts for the whole application.",
        args_example: r#"[]"#,
        cli_prefix: &["app", "clean"],
    },
    // ── API gateway ──────────────────────────────────────────────────────
    ToolSpec {
        name: "api_deploy",
        description: "Deploy API definitions and deployments from the application manifest.",
        args_example: r#"[]"#,
        cli_prefix: &["api", "deploy"],
    },
    ToolSpec {
        name: "api_definition_list",
        description: "List all API definitions.",
        args_example: r#"[]"#,
        cli_prefix: &["api", "definition", "list"],
    },
    ToolSpec {
        name: "api_definition_get",
        description: "Get an API definition. Positional: <id> [version].",
        args_example: r#"["my-api-id"]"#,
        cli_prefix: &["api", "definition", "get"],
    },
    ToolSpec {
        name: "api_definition_delete",
        description: "Delete an API definition version. Positional: <id> <version>.",
        args_example: r#"["my-api-id", "0.0.1"]"#,
        cli_prefix: &["api", "definition", "delete"],
    },
    ToolSpec {
        name: "api_deployment_list",
        description: "List API deployments. Optional: --definition-id filter.",
        args_example: r#"[]"#,
        cli_prefix: &["api", "deployment", "list"],
    },
    ToolSpec {
        name: "api_deployment_get",
        description: "Get details of an API deployment by site (subdomain or host).",
        args_example: r#"["api.example.com"]"#,
        cli_prefix: &["api", "deployment", "get"],
    },
    ToolSpec {
        name: "api_deployment_delete",
        description: "Delete an API deployment by site.",
        args_example: r#"["api.example.com"]"#,
        cli_prefix: &["api", "deployment", "delete"],
    },
    // ── Plugin ───────────────────────────────────────────────────────────
    ToolSpec {
        name: "plugin_list",
        description: "List available plugins.",
        args_example: r#"[]"#,
        cli_prefix: &["plugin", "list"],
    },
    ToolSpec {
        name: "plugin_get",
        description: "Get details of a specific plugin. Positional: <name> <version>.",
        args_example: r#"["my-plugin", "0.0.1"]"#,
        cli_prefix: &["plugin", "get"],
    },
    // ── Profile ──────────────────────────────────────────────────────────
    ToolSpec {
        name: "profile_list",
        description: "List all configured CLI profiles.",
        args_example: r#"[]"#,
        cli_prefix: &["profile", "list"],
    },
    ToolSpec {
        name: "profile_get",
        description: "Get the active CLI profile details.",
        args_example: r#"[]"#,
        cli_prefix: &["profile", "get"],
    },
    ToolSpec {
        name: "profile_switch",
        description: "Switch to a different CLI profile. Positional: <profile-name>.",
        args_example: r#"["my-profile"]"#,
        cli_prefix: &["profile", "switch"],
    },
    // ── Generic passthrough ───────────────────────────────────────────────
    ToolSpec {
        name: "golem_cli",
        description: "Generic passthrough: run any golem-cli command by providing the full argv in 'args'. Use this as an escape hatch for any command not covered by a dedicated tool.",
        args_example: r#"["worker", "list", "--component-name", "my-component"]"#,
        cli_prefix: &[],
    },
];

fn build_tool_list() -> Vec<Tool> {
    TOOLS
        .iter()
        .map(|spec| Tool {
            name: spec.name.to_string(),
            description: Some(spec.description.to_string()),
            input_schema: args_input_schema(spec.args_example),
            meta: None,
            annotations: None,
            execution: None,
            icons: vec![],
            output_schema: None,
            title: None,
        })
        .collect()
}

// ─────────────────────────────────────────────────────────────────────────────
// MCP handler implementation
// ─────────────────────────────────────────────────────────────────────────────

struct GolemMcpHandler;

/// Extract the `args` field from tool call params as `Vec<String>`.
fn extract_args(params: &CallToolRequestParams) -> Result<Vec<String>, CallToolError> {
    let args_val = params
        .arguments
        .as_ref()
        .and_then(|a| a.get("args"))
        .cloned()
        .unwrap_or(Value::Array(vec![]));

    match args_val {
        Value::Array(arr) => arr
            .into_iter()
            .map(|v| match v {
                Value::String(s) => Ok(s),
                other => Ok(other.to_string()),
            })
            .collect(),
        Value::String(s) => Ok(shlex::split(&s).unwrap_or_else(|| vec![s])),
        _ => Err(CallToolError::new(anyhow::anyhow!(
            "\"args\" must be a JSON array of strings"
        ))),
    }
}

/// Execute the current golem-cli binary with the given arguments.
async fn run_golem_cli(args: Vec<String>) -> std::io::Result<(String, String, i32)> {
    let exe = std::env::current_exe().unwrap_or_else(|_| "golem-cli".into());
    let output = Command::new(&exe)
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await?;
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let code = output.status.code().unwrap_or(-1);
    Ok((stdout, stderr, code))
}

/// Convert CLI output into a `CallToolResult`.
fn cli_to_mcp_result(stdout: String, stderr: String, exit_code: i32) -> CallToolResult {
    let text = if stderr.is_empty() {
        stdout
    } else if stdout.is_empty() {
        format!("[stderr]\n{stderr}")
    } else {
        format!("{stdout}\n[stderr]\n{stderr}")
    };

    if exit_code == 0 {
        CallToolResult::text_content(vec![TextContent::from(text)])
    } else {
        let mut r = CallToolResult::text_content(vec![TextContent::from(format!(
            "Exit code {exit_code}\n{text}"
        ))]);
        r.is_error = Some(true);
        r
    }
}

#[async_trait]
impl ServerHandler for GolemMcpHandler {
    async fn handle_list_tools_request(
        &self,
        _request: Option<PaginatedRequestParams>,
        _runtime: Arc<dyn McpServer>,
    ) -> Result<ListToolsResult, RpcError> {
        Ok(ListToolsResult {
            tools: build_tool_list(),
            meta: None,
            next_cursor: None,
        })
    }

    async fn handle_call_tool_request(
        &self,
        params: CallToolRequestParams,
        _runtime: Arc<dyn McpServer>,
    ) -> Result<CallToolResult, CallToolError> {
        // Find the matching tool spec.
        let spec = TOOLS
            .iter()
            .find(|s| s.name == params.name.as_str())
            .ok_or_else(|| CallToolError::unknown_tool(params.name.clone()))?;

        let mut caller_args = extract_args(&params)?;

        // Build the full argv: prefix + caller args.
        let mut full_args: Vec<String> = spec.cli_prefix.iter().map(|s| s.to_string()).collect();
        full_args.append(&mut caller_args);

        let (stdout, stderr, exit_code) = run_golem_cli(full_args)
            .await
            .map_err(|e| CallToolError::new(e))?;

        Ok(cli_to_mcp_result(stdout, stderr, exit_code))
    }

    async fn handle_list_resources_request(
        &self,
        _request: Option<PaginatedRequestParams>,
        _runtime: Arc<dyn McpServer>,
    ) -> Result<ListResourcesResult, RpcError> {
        let mut resources = Vec::new();
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));

        // Walk downwards (max 5 levels) for golem.yaml / golem.yml manifests.
        for entry in walkdir::WalkDir::new(&cwd)
            .max_depth(5)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            let fname = entry.file_name().to_string_lossy();
            if fname == "golem.yaml" || fname == "golem.yml" {
                let path = entry.path().to_string_lossy().to_string();
                resources.push(Resource {
                    uri: format!("file://{path}"),
                    name: path.clone(),
                    description: Some("Golem application manifest".into()),
                    mime_type: Some("application/yaml".into()),
                    annotations: None,
                    icons: vec![],
                    meta: None,
                    size: None,
                    title: None,
                });
            }
        }

        // Walk upwards for ancestor manifests.
        let mut parent = cwd.parent().map(|p| p.to_path_buf());
        while let Some(dir) = parent {
            for name in &["golem.yaml", "golem.yml"] {
                let candidate = dir.join(name);
                if candidate.exists() {
                    let path = candidate.to_string_lossy().to_string();
                    resources.push(Resource {
                        uri: format!("file://{path}"),
                        name: path.clone(),
                        description: Some("Golem application manifest (ancestor)".into()),
                        mime_type: Some("application/yaml".into()),
                        annotations: None,
                        icons: vec![],
                        meta: None,
                        size: None,
                        title: None,
                    });
                }
            }
            parent = dir.parent().map(|p| p.to_path_buf());
        }

        Ok(ListResourcesResult {
            resources,
            meta: None,
            next_cursor: None,
        })
    }

    async fn handle_read_resource_request(
        &self,
        params: ReadResourceRequestParams,
        _runtime: Arc<dyn McpServer>,
    ) -> Result<ReadResourceResult, RpcError> {
        let uri = &params.uri;
        let path = uri.strip_prefix("file://").unwrap_or(uri.as_str());

        let content = tokio::fs::read_to_string(path)
            .await
            .map_err(|e| RpcError::internal_error().with_message(e.to_string()))?;

        Ok(ReadResourceResult {
            contents: vec![ReadResourceContent::TextResourceContents(
                TextResourceContents {
                    uri: uri.clone(),
                    mime_type: Some("application/yaml".into()),
                    text: content,
                    meta: None,
                },
            )],
            meta: None,
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tool_list_non_empty() {
        assert!(!TOOLS.is_empty());
    }

    #[test]
    fn build_tool_list_matches_specs() {
        let list = build_tool_list();
        assert_eq!(list.len(), TOOLS.len());
        for (tool, spec) in list.iter().zip(TOOLS.iter()) {
            assert_eq!(tool.name, spec.name, "name mismatch");
            assert!(tool.description.is_some(), "description missing for {}", spec.name);
        }
    }

    #[test]
    fn extract_args_array() {
        let params = CallToolRequestParams {
            name: "worker_list".to_string(),
            arguments: Some({
                let mut m = serde_json::Map::new();
                m.insert("args".to_string(), json!(["--component-name", "comp"]));
                m
            }),
            meta: None,
            task: None,
        };
        let args = extract_args(&params).unwrap();
        assert_eq!(args, vec!["--component-name", "comp"]);
    }

    #[test]
    fn extract_args_empty_when_no_arguments() {
        let params = CallToolRequestParams {
            name: "worker_list".to_string(),
            arguments: None,
            meta: None,
            task: None,
        };
        assert!(extract_args(&params).unwrap().is_empty());
    }

    #[test]
    fn cli_result_success_no_error_flag() {
        let r = cli_to_mcp_result("ok".into(), "".into(), 0);
        assert_eq!(r.is_error, None);
    }

    #[test]
    fn cli_result_failure_sets_error_flag() {
        let r = cli_to_mcp_result("".into(), "something went wrong".into(), 1);
        assert_eq!(r.is_error, Some(true));
    }

    #[test]
    fn every_dedicated_tool_has_non_empty_prefix() {
        for spec in TOOLS {
            if spec.name != "golem_cli" {
                assert!(
                    !spec.cli_prefix.is_empty(),
                    "Tool '{}' has empty cli_prefix (should have a prefix, or be named golem_cli)",
                    spec.name
                );
            }
        }
    }
}
