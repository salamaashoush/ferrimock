//! `ferrimock mcp`: what an MCP server or a collection offers.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use clap::{Args, Subcommand, ValueHint};
use ferrimock::mcp::MODERN_PROTOCOL_VERSION;
use ferrimock::mcp::introspect::IntrospectOptions;
use ferrimock::services::mcp::{self as mcp_service, McpListInput, McpStdioInput};

use super::mocks::TextOrJson;
use super::ui;
use crate::cli::{duration, split_path};

/// Read what an MCP server or a collection offers
///
/// To serve MCP mocks use `ferrimock serve`, with `--stdio` for clients that
/// start their servers. To test a server use `ferrimock check mcp`.
#[derive(Args, Debug, Clone)]
pub struct McpCommand {
    #[command(subcommand)]
    pub action: McpAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum McpAction {
    /// Write down what a running server offers, as a manifest
    ///
    /// A manifest can be served (`serve: mcp`) and checked against.
    ///
    /// Examples:
    ///   ferrimock mcp introspect http://localhost:3006/mcp -o ops.mcp.json
    ///   ferrimock mcp introspect http://localhost:8080/mcp -H "Authorization: Bearer $TOKEN" -o ops.mcp.yaml
    #[command(verbatim_doc_comment)]
    Introspect {
        /// Address of the MCP endpoint
        #[arg(value_name = "URL", value_hint = ValueHint::Url)]
        url: String,

        /// File to write, `.json` or `.yaml` [default: JSON on stdout]
        #[arg(short = 'o', long, value_name = "FILE", value_hint = ValueHint::FilePath)]
        output: Option<PathBuf>,

        /// Header to send, as `Name: Value` (repeatable)
        #[arg(short = 'H', long = "header", value_name = "HEADER")]
        headers: Vec<String>,

        /// Newest protocol version to ask for
        #[arg(long, value_name = "VERSION", default_value = MODERN_PROTOCOL_VERSION)]
        protocol_version: String,

        /// Time to wait for an answer
        #[arg(long, value_name = "TIME", default_value = "30s", value_parser = duration)]
        timeout: Duration,
    },

    /// List the tools, resources and prompts of your mocks
    List {
        /// Mock file or directory [default: ./mocks]
        #[arg(value_name = "PATH", value_hint = ValueHint::AnyPath)]
        path: Option<PathBuf>,

        /// Only the endpoint at this path
        #[arg(long, value_name = "PATH")]
        endpoint: Option<String>,

        /// How to print the result
        #[arg(short = 'f', long, value_enum, default_value_t)]
        format: TextOrJson,
    },
}

/// Serve MCP mocks over stdin and stdout.
pub(crate) async fn serve_stdio(
    mocks_dir: Option<String>,
    mock_file: Option<String>,
    endpoint: String,
    host: Option<String>,
) -> Result<()> {
    // Nothing but protocol messages may reach stdout; logs go to stderr.
    tracing::info!(%endpoint, ?mocks_dir, ?mock_file, "serving MCP over stdio");
    let input = McpStdioInput {
        mocks_dir,
        mock_file,
        endpoint_path: endpoint,
        host,
        session_id: String::new(),
    };
    let reader = tokio::io::BufReader::new(tokio::io::stdin());
    mcp_service::serve_stdio(input, reader, tokio::io::stdout())
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))
}

pub async fn execute(command: McpCommand) -> Result<()> {
    match command.action {
        McpAction::Introspect {
            url,
            output,
            headers,
            protocol_version,
            timeout,
        } => {
            let parsed_headers = parse_headers(&headers)?;
            let opts = IntrospectOptions {
                url: url.clone(),
                bearer_token: None,
                headers: parsed_headers,
                protocol_version,
                timeout,
            };

            let manifest = mcp_service::introspect(&opts)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;

            let is_yaml = output
                .as_deref()
                .and_then(|p| p.extension())
                .is_some_and(|e| e == "yaml" || e == "yml");
            let rendered = if is_yaml {
                ferrimock::yaml::to_string(&manifest)?
            } else {
                serde_json::to_string_pretty(&manifest)?
            };

            if let Some(path) = output {
                tokio::fs::write(&path, rendered.as_bytes()).await?;
                crate::say!(
                    "{}",
                    ui::success(&format!(
                        "Wrote MCP manifest ({} tool(s), {} resource(s), {} template(s), {} prompt(s)) to {}",
                        manifest.tools.len(),
                        manifest.resources.len(),
                        manifest.resource_templates.len(),
                        manifest.prompts.len(),
                        ui::path(&path.display().to_string())
                    ))
                );
            } else {
                println!("{rendered}");
            }
            Ok(())
        }

        McpAction::List {
            path,
            endpoint,
            format,
        } => {
            let (mocks_dir, mock_file) = split_path(path.as_deref())?;
            let output = mcp_service::list(McpListInput {
                mocks_dir,
                mock_file,
                url: endpoint,
            })
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;

            if format == TextOrJson::Json {
                println!("{}", serde_json::to_string_pretty(&output)?);
                return Ok(());
            }

            if output.endpoints.is_empty() {
                crate::say!("{}", ui::warning("No MCP endpoints found"));
                return Ok(());
            }

            crate::say!("{}", ui::header("MCP Endpoints"));
            for ep in &output.endpoints {
                let host_prefix = ep.host.as_deref().unwrap_or("");
                crate::say!(
                    "{}",
                    ui::list_item(&format!(
                        "{}{}  {} v{}  ({} mock(s))",
                        host_prefix,
                        ui::code(&ep.endpoint_path),
                        ui::emphasis(&ep.server_name),
                        ep.server_version,
                        ep.mock_count
                    ))
                );
                if !ep.tools.is_empty() {
                    crate::say!("{}", ui::kv("  tools", &ep.tools.len().to_string()));
                    for tool in &ep.tools {
                        let desc = tool
                            .description
                            .as_deref()
                            .map_or_else(String::new, |d| format!(" — {}", ui::dim(d)));
                        crate::say!("{}", ui::sub_item(&format!("{}{desc}", tool.name)));
                    }
                }
                if !ep.resources.is_empty() {
                    crate::say!("{}", ui::kv("  resources", &ep.resources.len().to_string()));
                    for res in &ep.resources {
                        crate::say!(
                            "{}",
                            ui::sub_item(&format!("{} ({})", res.uri, ui::dim(&res.name)))
                        );
                    }
                }
                if !ep.resource_templates.is_empty() {
                    crate::say!(
                        "{}",
                        ui::kv(
                            "  resource templates",
                            &ep.resource_templates.len().to_string()
                        )
                    );
                    for tmpl in &ep.resource_templates {
                        crate::say!(
                            "{}",
                            ui::sub_item(&format!(
                                "{} ({})",
                                tmpl.uri_template,
                                ui::dim(&tmpl.name)
                            ))
                        );
                    }
                }
                if !ep.prompts.is_empty() {
                    crate::say!("{}", ui::kv("  prompts", &ep.prompts.len().to_string()));
                    for prompt in &ep.prompts {
                        let desc = prompt
                            .description
                            .as_deref()
                            .map_or_else(String::new, |d| format!(" — {}", ui::dim(d)));
                        crate::say!("{}", ui::sub_item(&format!("{}{desc}", prompt.name)));
                    }
                }
            }
            Ok(())
        }
    }
}

fn parse_headers(raw: &[String]) -> Result<Vec<(String, String)>> {
    let mut out = Vec::with_capacity(raw.len());
    for entry in raw {
        let Some((k, v)) = entry.split_once(':') else {
            anyhow::bail!("Invalid header '{entry}': expected 'Name: Value'");
        };
        let key = k.trim();
        if key.is_empty() {
            anyhow::bail!("Invalid header '{entry}': header name cannot be empty");
        }
        out.push((key.to_string(), v.trim().to_string()));
    }
    Ok(out)
}
