//! Convert HAR files to mock collections

use std::io::Write;

use super::ui;
use ferrimock::config::MockConfig;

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

impl From<ConvertHarOptions> for ferrimock_ops::ImportHar {
    fn from(options: ConvertHarOptions) -> Self {
        Self {
            input: options.input,
            output: options.output,
            format: options.format,
            exclude_preflight: options.exclude_preflight,
            exclude_redirects: options.exclude_redirects,
            strip_browser_headers: options.strip_browser_headers,
            normalize_urls: options.normalize_urls,
            allowed_domains: options.allowed_domains,
            exclude_static_assets: options.exclude_static_assets,
            strip_sensitive_headers: options.strip_sensitive_headers,
            strip_infrastructure_headers: options.strip_infrastructure_headers,
            extract_bodies: options.extract_bodies,
            body_threshold_kb: options.body_threshold_kb,
            sequence_repeated_requests: options.sequence_repeated_requests,
            preserve_latency: options.preserve_latency,
        }
    }
}

pub async fn convert_har(opts: ConvertHarOptions) -> anyhow::Result<()> {
    let interactive = opts.interactive;
    let import = ferrimock_ops::ImportHar::from(opts);
    let spinner = ui::spinner("Loading HAR file...");
    if !interactive {
        let collection = ferrimock_ops::import_har(&import).await?;
        spinner.finish_and_clear();
        saved(&import.output, collection.mocks.len());
        return Ok(());
    }
    let mocks = ferrimock_ops::read_har(&import).await?;
    spinner.finish_and_clear();

    let kept = review(&mocks)?;
    if kept.is_empty() {
        crate::say!("{}", ui::warning("No mocks to save (all were skipped)"));
        return Ok(());
    }
    let collection = ferrimock_ops::write_collection(&import, kept).await?;
    saved(&import.output, collection.mocks.len());
    Ok(())
}

fn saved(output: &str, mocks: usize) {
    crate::say!("{}  {}", ui::success(output), ui::count(mocks, "mock"));
}

/// Show each mock, and ask what to do with it.
fn review(mocks: &[MockConfig]) -> anyhow::Result<Vec<MockConfig>> {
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

    Ok(edited_mocks)
}
