//! List mock definitions

use std::path::Path;

use super::ui;

pub async fn list_mocks(collection_filter: Option<String>, verbose: bool) -> anyhow::Result<()> {
    let path = crate::config::mocks_dir();
    list_mocks_in(Path::new(&path), collection_filter, verbose).await
}

/// List the mocks of a file or directory.
pub async fn list_mocks_in(
    path: &Path,
    collection_filter: Option<String>,
    verbose: bool,
) -> anyhow::Result<()> {
    let mocks = ferrimock_ops::list_mocks(path, collection_filter.as_deref()).await?;
    if mocks.is_empty() {
        let named =
            collection_filter.map_or_else(String::new, |text| format!(" named like {text}"));
        println!("0 mocks{named} in {}", path.display());
        return Ok(());
    }

    let mut table = ui::table();
    let mut header = vec!["NAME", "METHOD", "URL", "STATUS"];
    if verbose {
        header.extend(["PRIORITY", "ALSO", "FILE"]);
    }
    table.set_header(header.into_iter().map(ui::table_dim_cell));
    for mock in &mocks {
        let or_any = |list: &[String], by: &str| {
            if list.is_empty() {
                "any".to_string()
            } else {
                list.join(by)
            }
        };
        let mut row = vec![
            ui::table_emphasis_cell(&mock.id),
            or_any(&mock.methods, ",").into(),
            or_any(&mock.url_patterns, "\n").into(),
            ui::table_number_cell(mock.status),
        ];
        if verbose {
            let also: Vec<&str> = [
                (mock.matches_headers, "headers"),
                (mock.matches_query, "query"),
                (mock.matches_body, "body"),
                (mock.has_delay, "delay"),
            ]
            .into_iter()
            .filter_map(|(has, name)| has.then_some(name))
            .collect();
            row.push(ui::table_number_cell(mock.priority));
            row.push(also.join(",").into());
            row.push(mock.source_file.as_deref().unwrap_or_default().into());
        }
        table.add_row(row);
    }
    ui::print_table(&table);
    Ok(())
}
