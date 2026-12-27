//! Fake data generation functions

use crate::commands::ui;
use crate::ops::fake::{self, Data, GeneratorInfo};

/// Generate fake data values and print them in the requested format.
pub fn generate_fake_data(options: &Data) -> anyhow::Result<()> {
    let output = match options.format.as_str() {
        "json" => serde_json::to_string_pretty(&fake::generate_values(options)?)?,
        "csv" => fake::generate_data(options)?.join(","),
        _ => fake::generate_data(options)?.join("\n"),
    };
    let copy = options.copy;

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
