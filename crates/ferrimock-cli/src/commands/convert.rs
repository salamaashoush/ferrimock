//! Convert HAR files to mock collections

use std::io::Write;

use super::ui;
use anyhow::Context;

/// Options for HAR-to-mock conversion, mapped from CLI flags
pub struct ConvertHarOptions {
    pub input: String,
    pub output: String,
    pub format: String,
    pub interactive: bool,
    pub exclude_preflight: bool,
    pub exclude_redirects: bool,
    pub strip_browser_headers: bool,
    pub normalize_urls: bool,
    pub allowed_domains: Vec<String>,
    pub exclude_static_assets: bool,
    pub strip_sensitive_headers: bool,
    pub strip_infrastructure_headers: bool,
    pub extract_bodies: bool,
    pub body_threshold_kb: usize,
    pub sequence_repeated_requests: bool,
    pub preserve_latency: bool,
}

/// The serialisation format an output path asks for.
///
/// YAML unless the caller named a JSON file. Writing YAML into `mocks.json`
/// produced a file the loader refused to read back, which is a confusing way to
/// find out the format was never inferred.
pub fn format_for(output: &str) -> String {
    let extension = std::path::Path::new(output)
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or_default()
        .to_ascii_lowercase();

    if extension == "json" {
        "json".to_string()
    } else {
        "yaml".to_string()
    }
}

pub async fn convert_har(opts: ConvertHarOptions) -> anyhow::Result<()> {
    use ferrimock::config::{HarLoadOptions, HarLoader, MockCollectionConfig};

    crate::say!("{}", ui::action("Converting HAR file to mock collection"));
    crate::say!();
    crate::say!("{}", ui::kv("Input", &ui::path(&opts.input)));
    crate::say!("{}", ui::kv("Output", &ui::path(&opts.output)));
    crate::say!("{}", ui::kv("Format", &opts.format));
    crate::say!();

    // Derive body_output_dir from output file's parent directory if extraction is enabled
    let body_output_dir = if opts.extract_bodies {
        std::path::Path::new(&opts.output)
            .parent()
            .map(std::path::Path::to_path_buf)
    } else {
        None
    };

    // Create HAR loader with all options
    // Build domain filter from --domains flag
    let domain_filter: Option<std::sync::Arc<dyn ferrimock::config::DomainFilter>> =
        if opts.allowed_domains.is_empty() {
            None
        } else {
            let domains = opts.allowed_domains.clone();
            Some(std::sync::Arc::new(move |host: &str| {
                let lower = host.to_lowercase();
                domains.iter().any(|d| {
                    let d = d.to_lowercase();
                    lower == d || lower.ends_with(&format!(".{d}"))
                })
            }))
        };

    let options = HarLoadOptions {
        exclude_preflight: opts.exclude_preflight,
        exclude_redirects: opts.exclude_redirects,
        strip_browser_headers: opts.strip_browser_headers,
        normalize_urls: opts.normalize_urls,
        url_matching: None,
        domain_filter,
        exclude_static_assets: opts.exclude_static_assets,
        strip_sensitive_headers: opts.strip_sensitive_headers,
        strip_infrastructure_headers: opts.strip_infrastructure_headers,
        extra_infrastructure_headers: None,
        strip_sensitive_query_params: opts.strip_sensitive_headers,
        sequence_repeated_requests: opts.sequence_repeated_requests,
        preserve_latency: opts.preserve_latency,
        body_output_dir,
        body_size_threshold: opts.body_threshold_kb * 1024,
    };

    let loader = HarLoader::with_options(options);

    // Load and convert HAR file
    let spinner = ui::spinner("Loading HAR file...");
    let har = {
        let content = tokio::fs::read_to_string(&opts.input).await?;
        // Not `serde_json::from_str::<har::Har>`: the strict spec type rejects
        // recordings real tools emit, and `parse_har` carries the fallback that
        // reads them (and reports what actually failed when it cannot).
        ferrimock::config::parse_har(&content)
            .with_context(|| format!("Failed to parse HAR file: {}", opts.input))?
    };
    let mocks = loader
        .convert_har_to_mocks(har)
        .await
        .context("Failed to convert HAR to mocks")?;
    spinner.finish_and_clear();

    println!(
        "{}",
        ui::success(&format!(
            "Loaded {} mock definition(s)",
            ui::number(mocks.len())
        ))
    );
    crate::say!();

    // Interactive mode: show each mock and allow editing
    let final_mocks = if opts.interactive {
        println!(
            "{}",
            ui::info("Interactive mode enabled - Review and edit each mock definition")
        );
        crate::say!();

        let mut edited_mocks = Vec::new();

        for (idx, mock) in mocks.iter().enumerate() {
            ui::divider();
            crate::say!("{}", ui::step(idx + 1, mocks.len(), "Reviewing mock"));
            ui::divider();
            crate::say!();
            crate::say!("{}", ui::kv("ID", &mock.id));
            if let Some(ref match_config) = mock.match_config {
                println!(
                    "{}",
                    ui::kv("Method", &format!("{:?}", match_config.methods))
                );
                crate::say!("{}", ui::kv("Pattern", &format!("{:?}", match_config.urls)));
            }
            if let Some(ref response_config) = mock.response_config
                && let Some(status) = response_config.status()
            {
                crate::say!("{}", ui::kv("Status", &ui::number(status)));
            }
            crate::say!();

            // Ask user what to do
            println!("{}:", ui::emphasis("Options"));
            crate::say!("{}", ui::list_item("[k]eep   - Include this mock"));
            crate::say!("{}", ui::list_item("[s]kip   - Exclude this mock"));
            crate::say!("{}", ui::list_item("[e]dit   - Edit URL pattern"));
            crate::say!("{}", ui::list_item("[q]uit   - Stop and save what we have"));
            crate::say!();

            let mut input = String::new();
            print!("{} ", ui::emphasis("Your choice [k/s/e/q]:"));
            std::io::stdout().flush()?;
            std::io::stdin().read_line(&mut input)?;
            let choice = input.trim().to_lowercase();

            match choice.as_str() {
                "k" | "keep" | "" => {
                    edited_mocks.push(mock.clone());
                    crate::say!("{}", ui::success("Kept"));
                    crate::say!();
                }
                "s" | "skip" => {
                    crate::say!("{}", ui::warning("Skipped"));
                    crate::say!();
                }
                "e" | "edit" => {
                    crate::say!();
                    if let Some(ref match_config) = mock.match_config
                        && let Some(first_url) = match_config.urls.first()
                    {
                        crate::say!("{}", ui::kv("Current pattern", &format!("{first_url:?}")));
                    }
                    crate::say!();
                    print!("{} ", ui::emphasis("New pattern:"));
                    std::io::stdout().flush()?;

                    let mut new_pattern = String::new();
                    std::io::stdin().read_line(&mut new_pattern)?;
                    let new_pattern = new_pattern.trim();

                    if new_pattern.is_empty() {
                        edited_mocks.push(mock.clone());
                        crate::say!("{}", ui::info("Kept original pattern"));
                        crate::say!();
                    } else {
                        let mut edited_mock = mock.clone();
                        if let Some(ref mut match_config) = edited_mock.match_config {
                            match_config.urls = vec![new_pattern.to_string()];
                        }
                        edited_mocks.push(edited_mock);
                        crate::say!("{}", ui::success("Updated pattern"));
                        crate::say!();
                    }
                }
                "q" | "quit" => {
                    crate::say!("{}", ui::info("Stopping..."));
                    crate::say!();
                    break;
                }
                _ => {
                    crate::say!("{}", ui::warning("Invalid choice, keeping mock"));
                    crate::say!();
                    edited_mocks.push(mock.clone());
                }
            }
        }

        edited_mocks
    } else {
        mocks
    };

    if final_mocks.is_empty() {
        crate::say!("{}", ui::warning("No mocks to save (all were skipped)"));
        return Ok(());
    }

    // Create mock collection
    let collection = MockCollectionConfig {
        name: Some(format!(
            "Converted from {}",
            std::path::Path::new(&opts.input)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("HAR file")
        )),
        description: Some(format!(
            "Auto-converted from HAR file on {}. Static mocks with exact URL matching.",
            jiff::Timestamp::now().strftime("%Y-%m-%d %H:%M:%S UTC")
        )),
        enabled: true,
        vars: None,
        mocks: final_mocks,
        world: None,
        machines: None,
        chaos: None,
        invariants: Vec::new(),
    };

    // Write to output file based on format
    let spinner = ui::spinner("Saving mock collection...");

    let content = match opts.format.to_lowercase().as_str() {
        "json" => serde_json::to_string_pretty(&collection)?,
        "yaml" | "yml" => {
            serde_yaml_ng::to_string(&collection).context("YAML serialization error")?
        }
        _ => {
            anyhow::bail!("Invalid format: {}. Use 'json' or 'yaml'", opts.format);
        }
    };

    tokio::fs::write(&opts.output, content).await?;
    spinner.finish_and_clear();

    println!(
        "{}",
        ui::success("Successfully converted HAR to mock collection")
    );
    crate::say!();
    crate::say!("{}", ui::kv("Output", &ui::path(&opts.output)));
    crate::say!("{}", ui::kv("Mocks", &ui::number(collection.mocks.len())));

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::format_for;

    #[test]
    fn the_output_extension_decides_the_format() {
        // Writing YAML into a file called `.json` produced something the mock
        // loader refused to read back, which is a confusing way to discover the
        // format was never inferred.
        assert_eq!(format_for("mocks.json"), "json");
        assert_eq!(format_for("mocks.JSON"), "json");
        assert_eq!(format_for("mocks.yaml"), "yaml");
        assert_eq!(format_for("mocks.yml"), "yaml");
        assert_eq!(format_for("mocks"), "yaml");
        assert_eq!(format_for("/tmp/a.b/mocks.json"), "json");
    }
}
