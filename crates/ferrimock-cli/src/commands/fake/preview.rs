//! Template preview CLI wrapper.

use crate::commands::ui;
use crate::ops::fake::{self, Preview};

/// Preview template rendering with fake data and print the output.
pub async fn preview_template(
    template: Option<&str>,
    file: Option<&str>,
    context: Option<&str>,
    count: usize,
    format: &str,
) -> anyhow::Result<()> {
    let results = fake::preview_template(&Preview {
        template: template.map(str::to_string),
        file: file.map(str::to_string),
        context: context.map(str::to_string),
        count,
        format: format.to_string(),
    })
    .await?;

    if format == "json" {
        println!("{}", serde_json::to_string_pretty(&results)?);
    } else {
        for (i, result) in results.iter().enumerate() {
            if results.len() > 1 {
                crate::say!("{}", ui::dim(&format!("--- Render {} ---", i + 1)));
            }
            // Try to pretty-print JSON
            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(result) {
                println!("{}", serde_json::to_string_pretty(&parsed)?);
            } else {
                println!("{result}");
            }
            if results.len() > 1 {
                crate::say!();
            }
        }
    }

    Ok(())
}
