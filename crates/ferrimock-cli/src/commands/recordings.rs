//! List mock recordings

use super::ui;
use std::path::PathBuf;

pub fn list_recordings(dir: Option<String>) -> anyhow::Result<()> {
    let recordings_dir = dir.unwrap_or_else(ferrimock_ops::recordings_dir);

    println!(
        "{}",
        ui::info(&format!(
            "Recordings directory: {}",
            ui::path(&recordings_dir)
        ))
    );
    crate::say!();

    let path = PathBuf::from(&recordings_dir);
    if !path.exists() {
        crate::say!("{}", ui::warning("Recordings directory does not exist"));
        return Ok(());
    }

    let entries = ferrimock_ops::list_recordings(&path)?;
    if entries.is_empty() {
        crate::say!("{}", ui::info("No recordings found"));
        return Ok(());
    }

    println!(
        "{}",
        ui::header(&format!("Found {} recording(s)", ui::number(entries.len())))
    );

    for entry in &entries {
        let name = entry
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown");

        crate::say!();
        crate::say!("{}", ui::list_item(&ui::emphasis(name)));
        crate::say!("{}", ui::kv("  Size", &ui::format_bytes(entry.size)));

        if let Some(modified) = entry.modified {
            println!(
                "{}",
                ui::kv(
                    "  Modified",
                    &modified.strftime("%Y-%m-%d %H:%M:%S UTC").to_string()
                )
            );
        }
    }

    crate::say!();
    crate::say!("{}", ui::kv("Total", &ui::number(entries.len())));

    Ok(())
}
