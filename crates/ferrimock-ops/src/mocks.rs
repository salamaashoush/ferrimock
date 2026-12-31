use std::path::Path;
use std::sync::Arc;

use anyhow::Context as _;
use ferrimock::engine::MockRegistry;
use ferrimock::types::MockDefinition;

use crate::load_path;

/// One mock of a list.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ListedMock {
    pub id: String,
    pub priority: u32,
    pub enabled: bool,
    /// Empty for any.
    pub methods: Vec<String>,
    /// Empty for any.
    pub url_patterns: Vec<String>,
    pub status: u16,
    pub matches_headers: bool,
    pub matches_query: bool,
    pub matches_body: bool,
    pub has_delay: bool,
    pub source_file: Option<String>,
}

impl From<&MockDefinition> for ListedMock {
    fn from(mock: &MockDefinition) -> Self {
        let request = &mock.request;
        Self {
            id: mock.id.to_string(),
            priority: mock.priority,
            enabled: mock.enabled,
            methods: request.methods.iter().map(ToString::to_string).collect(),
            url_patterns: request
                .url_patterns
                .iter()
                .map(ToString::to_string)
                .collect(),
            status: mock.response.status.as_u16(),
            matches_headers: !request.header_matchers.is_empty(),
            matches_query: !request.query_matchers.is_empty(),
            matches_body: request.body_matcher.is_some(),
            has_delay: mock.response.delay.is_some(),
            source_file: mock.source_file.as_ref().map(ToString::to_string),
        }
    }
}

/// The mocks of a file or directory, those with `filter` in their id if there is
/// one, ordered by file and id.
///
/// # Errors
/// When the mocks do not load.
pub async fn list_mocks(path: &Path, filter: Option<&str>) -> anyhow::Result<Vec<ListedMock>> {
    let registry = MockRegistry::new();
    load_path(&registry, path)
        .await
        .context("Failed to load mocks")?;
    let mut mocks: Vec<ListedMock> = registry
        .get_all_mocks()
        .iter()
        .filter(|mock| filter.is_none_or(|text| mock.id.contains(text)))
        .map(|mock| ListedMock::from(mock.as_ref()))
        .collect();
    mocks.sort_by(|a, b| (&a.source_file, &a.id).cmp(&(&b.source_file, &b.id)));
    Ok(mocks)
}

/// One mock, and how it is written.
#[derive(Debug, Clone)]
pub struct ShownMock {
    pub definition: Arc<MockDefinition>,
    /// The lines of the YAML file that declare it. Scripts, recordings and the
    /// operations of a `serve:` mount have none.
    pub written: Option<String>,
}

/// One mock of a file or directory.
///
/// # Errors
/// When the mocks do not load, or none has this id.
pub async fn show_mock(path: &Path, id: &str) -> anyhow::Result<ShownMock> {
    let registry = MockRegistry::new();
    load_path(&registry, path)
        .await
        .context("Failed to load mocks")?;
    let definition = registry
        .get_mock(id)
        .ok_or_else(|| anyhow::anyhow!("Mock '{id}' not found"))?;
    let written = definition
        .source_file
        .as_deref()
        .and_then(|file| as_written(Path::new(file), id));
    Ok(ShownMock {
        definition,
        written,
    })
}

fn as_written(file: &Path, mock_id: &str) -> Option<String> {
    if !matches!(file.extension()?.to_str()?, "yaml" | "yml") {
        return None;
    }
    let text = std::fs::read_to_string(file).ok()?;
    let indent = |line: &str| line.len() - line.trim_start().len();
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.iter().position(|line| {
        line.trim_start()
            .strip_prefix("- id:")
            .is_some_and(|id| id.trim().trim_matches(['"', '\'']) == mock_id)
    })?;
    let depth = indent(lines.get(start)?);
    let rest = lines.get(start + 1..)?;
    let length = rest
        .iter()
        .position(|line| !line.trim().is_empty() && indent(line) <= depth)
        .unwrap_or(rest.len());
    let block = lines.get(start..=start + length)?;
    let dedented: Vec<&str> = block
        .iter()
        .map(|line| line.get(depth..).unwrap_or_default())
        .collect();
    let mut out = dedented.join("\n");
    out.truncate(out.trim_end().len());
    out.push('\n');
    Some(out)
}
