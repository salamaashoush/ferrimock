//! `ferrimock mcp` — live MCP introspection, stdio/HTTP serving, and capability listing.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use clap::{Args, Subcommand, ValueHint};
use ferrimock::mcp::DEFAULT_PROTOCOL_VERSION;
use ferrimock::mcp::introspect::IntrospectOptions;
use ferrimock::services::mcp::{self as mcp_service, McpListInput, McpStdioInput};

use super::ui;

/// Model Context Protocol (MCP) server tooling: introspect, serve over stdio/HTTP, and list capabilities
#[derive(Args, Debug, Clone)]
pub struct McpCommand {
    #[command(subcommand)]
    pub action: McpAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum McpAction {
    /// Introspect a live MCP Streamable HTTP server into an `*.mcp.json` or `*.mcp.yaml` manifest
    ///
    /// Connects to the target MCP endpoint, negotiates `initialize`, fetches all
    /// paginated `tools/list`, `resources/list`, `resources/templates/list`, and
    /// `prompts/list` entries, closes the session cleanly, and emits a manifest
    /// compatible with `serve: { protocol: mcp }`.
    ///
    /// Examples:
    ///   ferrimock mcp introspect http://localhost:3006/mcp -o ops.mcp.json
    ///   ferrimock mcp introspect https://mcp.example.test/mcp --bearer "$TOKEN" --format yaml
    ///   ferrimock mcp introspect http://localhost:8080/mcp -H "X-Tenant: acme"
    #[allow(rustdoc::bare_urls)]
    #[command(visible_alias = "inspect", verbatim_doc_comment)]
    Introspect {
        /// Target MCP Streamable HTTP endpoint URL
        #[arg(value_name = "URL", value_hint = ValueHint::Url)]
        url: String,

        /// Write manifest to this file (prints to stdout when omitted)
        #[arg(short = 'o', long, value_name = "FILE", value_hint = ValueHint::FilePath)]
        output: Option<PathBuf>,

        /// Output serialization format (`json` or `yaml`)
        #[arg(
            long,
            value_name = "FORMAT",
            value_parser = ["json", "yaml"],
            default_value = "json"
        )]
        format: String,

        /// OAuth 2.1 / API Bearer token (`Authorization: Bearer <TOKEN>`)
        #[arg(long, value_name = "TOKEN")]
        bearer: Option<String>,

        /// Extra HTTP request header in `Name: Value` format (repeatable)
        #[arg(
            short = 'H',
            long = "header",
            value_name = "K:V",
            action = clap::ArgAction::Append
        )]
        headers: Vec<String>,

        /// MCP protocol version to request during `initialize`
        #[arg(long, default_value = DEFAULT_PROTOCOL_VERSION)]
        protocol_version: String,

        /// HTTP request timeout in seconds
        #[arg(long, default_value = "30")]
        timeout: u64,
    },

    /// Serve MCP mocks over newline-delimited JSON stdio (`--stdio`) or Streamable HTTP
    ///
    /// In `--stdio` mode, stdin/stdout carries strictly newline-delimited JSON-RPC 2.0
    /// messages (zero logs to stdout; all diagnostics go to stderr) through the exact
    /// same MockMatcher and session store as Streamable HTTP, including bidirectional
    /// `elicitation/create` and `sampling/createMessage`.
    ///
    /// Examples:
    ///   ferrimock mcp serve --stdio -f mocks/ops-mcp.yaml
    ///   ferrimock mcp serve --stdio -m ./mocks --url /mcp
    ///   ferrimock mcp serve -f mocks/ops-mcp.yaml --port 3006
    #[command(visible_alias = "sv", verbatim_doc_comment)]
    Serve {
        /// Serve over stdin/stdout newline-delimited JSON-RPC 2.0 (zero stdout logs)
        #[arg(long)]
        stdio: bool,

        /// Mock collections directory
        #[arg(short = 'm', long, value_name = "DIR", value_hint = ValueHint::DirPath)]
        mocks: Option<String>,

        /// Load a specific mock file (can be combined with --mocks)
        #[arg(short = 'f', long = "mock-file", value_name = "FILE", value_hint = ValueHint::FilePath)]
        mock_file: Option<String>,

        /// Virtual MCP endpoint path matched in `--stdio` mode
        #[arg(long, default_value = "/mcp")]
        url: String,

        /// Virtual `Host` header matched in `--stdio` mode (or bind host in HTTP mode)
        #[arg(long)]
        host: Option<String>,

        /// Port to listen on when serving over Streamable HTTP (ignored with `--stdio`)
        #[arg(short = 'p', long, default_value = "3006")]
        port: u16,

        /// Watch mock files and hot-reload on change (HTTP mode)
        #[arg(short = 'w', long)]
        watch: bool,

        /// Enable CORS headers for browser access (HTTP mode)
        #[arg(long)]
        cors: bool,
    },

    /// List MCP endpoints, tools, resources, resource templates, and prompts in a mocks directory or file
    ///
    /// Examples:
    ///   ferrimock mcp list -m ./mocks
    ///   ferrimock mcp list -f mocks/ops-mcp.yaml --json
    #[command(visible_alias = "ls", verbatim_doc_comment)]
    List {
        /// Mock collections directory
        #[arg(short = 'm', long, value_name = "DIR", value_hint = ValueHint::DirPath)]
        mocks: Option<String>,

        /// Specific mock collection file to inspect
        #[arg(short = 'f', long = "mock-file", value_name = "FILE", value_hint = ValueHint::FilePath)]
        mock_file: Option<String>,

        /// Filter to a specific MCP endpoint path (e.g. `/mcp`)
        #[arg(long)]
        url: Option<String>,

        /// Print machine-readable JSON output
        #[arg(short = 'j', long)]
        json: bool,
    },
}

pub async fn execute(command: McpCommand) -> Result<()> {
    match command.action {
        McpAction::Introspect {
            url,
            output,
            format,
            bearer,
            headers,
            protocol_version,
            timeout,
        } => {
            let parsed_headers = parse_headers(&headers)?;
            let opts = IntrospectOptions {
                url: url.clone(),
                bearer_token: bearer,
                headers: parsed_headers,
                protocol_version,
                timeout: Duration::from_secs(timeout),
            };

            let manifest = mcp_service::introspect(&opts)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;

            let rendered = if format == "yaml" {
                serde_yaml_ng::to_string(&manifest)?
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

        McpAction::Serve {
            stdio,
            mocks,
            mock_file,
            url,
            host,
            port,
            watch,
            cors,
        } => {
            if stdio {
                // Strictly zero output to stdout: tracing already writes to stderr.
                tracing::info!(
                    endpoint = %url,
                    mocks = ?mocks,
                    mock_file = ?mock_file,
                    "starting ferrimock MCP stdio server"
                );
                let input = McpStdioInput {
                    mocks_dir: mocks,
                    mock_file,
                    endpoint_path: url,
                    host,
                    session_id: String::new(),
                };
                let reader = tokio::io::BufReader::new(tokio::io::stdin());
                let writer = tokio::io::stdout();
                mcp_service::serve_stdio(input, reader, writer)
                    .await
                    .map_err(|e| anyhow::anyhow!("{e}"))
            } else {
                let bind_host = host.unwrap_or_else(|| "127.0.0.1".to_string());
                let handle =
                    ferrimock::services::serve::start(ferrimock::services::serve::ServeInput {
                        port,
                        host: bind_host,
                        mocks_dir: mocks,
                        mock_file,
                        watch,
                        cors,
                        ..Default::default()
                    })
                    .await
                    .map_err(|e| anyhow::anyhow!("{e}"))?;

                let summary = mcp_service::summarize_registry(&handle.registry, None);
                crate::say!(
                    "{}",
                    ui::success(&format!(
                        "MCP Streamable HTTP server listening on {}",
                        ui::code(&handle.url)
                    ))
                );
                for ep in &summary.endpoints {
                    crate::say!(
                        "{}",
                        ui::list_item(&format!(
                            "{}{} ({} tool(s), {} resource(s), {} prompt(s))",
                            handle.url,
                            ep.endpoint_path,
                            ep.tools.len(),
                            ep.resources.len() + ep.resource_templates.len(),
                            ep.prompts.len(),
                        ))
                    );
                }

                tokio::signal::ctrl_c().await?;
                Ok(())
            }
        }

        McpAction::List {
            mocks,
            mock_file,
            url,
            json,
        } => {
            let output = mcp_service::list(McpListInput {
                mocks_dir: mocks,
                mock_file,
                url,
            })
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;

            if json {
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
