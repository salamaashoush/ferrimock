//! List mock definitions

use super::ui;
use anyhow::Context;
use ferrimock::engine::MockRegistry;

pub async fn list_mocks(collection_filter: Option<String>, verbose: bool) -> anyhow::Result<()> {
    let path = crate::config::mocks_dir();
    list_mocks_in(std::path::Path::new(&path), collection_filter, verbose).await
}

/// List the mocks of a file or directory.
pub async fn list_mocks_in(
    path: &std::path::Path,
    collection_filter: Option<String>,
    verbose: bool,
) -> anyhow::Result<()> {
    let registry = MockRegistry::new();
    super::load_path(&registry, path)
        .await
        .context("Failed to load mocks")?;
    let mut mocks: Vec<_> = registry
        .get_all_mocks()
        .into_iter()
        .filter(|mock| {
            collection_filter
                .as_ref()
                .is_none_or(|text| mock.id.contains(text))
        })
        .collect();
    mocks.sort_by(|a, b| (&a.source_file, &a.id).cmp(&(&b.source_file, &b.id)));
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
        let request = &mock.request;
        let methods: Vec<String> = request.methods.iter().map(ToString::to_string).collect();
        let urls: Vec<String> = request
            .url_patterns
            .iter()
            .map(ToString::to_string)
            .collect();
        let or_any = |list: Vec<String>, by: &str| {
            if list.is_empty() {
                "any".to_string()
            } else {
                list.join(by)
            }
        };
        let mut row = vec![
            ui::table_emphasis_cell(&mock.id),
            or_any(methods, ",").into(),
            or_any(urls, "\n").into(),
            ui::table_number_cell(mock.response.status.as_u16()),
        ];
        if verbose {
            let mut also = Vec::new();
            if !request.header_matchers.is_empty() {
                also.push("headers");
            }
            if !request.query_matchers.is_empty() {
                also.push("query");
            }
            if request.body_matcher.is_some() {
                also.push("body");
            }
            if mock.response.delay.is_some() {
                also.push("delay");
            }
            row.push(ui::table_number_cell(mock.priority));
            row.push(also.join(",").into());
            row.push(mock.source_file.as_deref().unwrap_or_default().into());
        }
        table.add_row(row);
    }
    ui::print_table(&table);
    Ok(())
}
