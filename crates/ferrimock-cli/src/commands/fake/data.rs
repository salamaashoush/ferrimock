//! Fake data generation functions

use crate::commands::ui;
use crate::ops::fake::{self, Data, GeneratorInfo};

/// Generate fake data values and print them in the requested format.
#[allow(clippy::too_many_arguments)]
pub fn generate_fake_data(
    generator: &str,
    count: usize,
    min: Option<f64>,
    max: Option<f64>,
    words: Option<usize>,
    length: Option<usize>,
    format: &str,
    copy: bool,
) -> anyhow::Result<()> {
    let results = fake::generate_data(&Data {
        generator: generator.to_string(),
        count,
        min,
        max,
        words,
        length,
        format: format.to_string(),
        copy,
    })?;

    // Format output
    let output = match format {
        "json" => {
            // Parse results that are already valid JSON (e.g. composite generators
            // like `user` and `address` return JSON objects/arrays, and `number`/
            // `boolean` return parseable literals). Fall back to string for plain text.
            let json_values: Vec<serde_json::Value> = results
                .iter()
                .map(|s| serde_json::from_str(s).unwrap_or(serde_json::Value::String(s.clone())))
                .collect();
            serde_json::to_string_pretty(&json_values)?
        }
        "csv" => results.join(","),
        _ => results.join("\n"),
    };

    // Copy to clipboard if requested (feature not currently enabled)
    if copy {
        eprintln!(
            "{}",
            ui::warning("Clipboard support not enabled. Output is printed below.")
        );
    }

    println!("{output}");
    Ok(())
}

/// Generate a single fake value — delegates to the canonical service so the CLI,
/// HTTP templates, and NAPI all share one generator + alias table.
pub fn generate_single_value(
    generator: &str,
    min: Option<f64>,
    max: Option<f64>,
    words: Option<usize>,
    length: Option<usize>,
) -> anyhow::Result<String> {
    ferrimock::services::fake_data::generate_single(generator, min, max, words, length).map_err(
        |_| {
            anyhow::anyhow!(
                "Unknown generator: '{generator}'. Use 'fake list' to see available generators."
            )
        },
    )
}

/// List generators for a specific category
pub fn list_generators_for_category(category: Option<&str>, format: &str) -> anyhow::Result<()> {
    list_generators(category, None, true, format)
}

/// List all available generators with optional filtering
pub fn list_generators(
    category: Option<&str>,
    search: Option<&str>,
    verbose: bool,
    format: &str,
) -> anyhow::Result<()> {
    let filtered = fake::list_generators(category, search);

    if format == "json" {
        println!("{}", serde_json::to_string_pretty(&filtered)?);
        return Ok(());
    }

    crate::say!("{}", ui::header("Available Fake Data Generators"));
    crate::say!();

    // Group by category
    let mut categories: Vec<&str> = filtered.iter().map(|g| g.category.as_str()).collect();
    categories.sort_unstable();
    categories.dedup();

    for cat in categories {
        crate::say!("{}", ui::emphasis(&cat.to_uppercase()));
        crate::say!();

        let cat_generators: Vec<&GeneratorInfo> =
            filtered.iter().filter(|g| g.category == cat).collect();

        for g in cat_generators {
            if verbose {
                println!(
                    "  {} {} {}",
                    ui::action(&g.name),
                    g.description,
                    ui::dim(&g.params)
                );
                println!("    {} {}", ui::dim("Example:"), g.example);
                crate::say!();
            } else {
                println!("  {} {}", ui::action(&g.name), g.description);
            }
        }

        if !verbose {
            crate::say!();
        }
    }

    Ok(())
}
