use std::path::{Path, PathBuf};

use ferrimock::services::create::{CreateInput, MockKind, create};

/// A mock to write.
#[derive(Debug, Clone)]
pub struct CreateMock {
    pub url: String,
    /// The file to write. Its extension, `yaml` or `json`, is the format.
    /// Without one it is `<id>.yaml` in [`Self::directory`].
    pub output: Option<PathBuf>,
    /// Defaults to [`mocks_dir`](crate::mocks_dir).
    pub directory: Option<PathBuf>,
    pub method: String,
    pub status: u16,
    /// A JSON string, or `@path` to read one from a file.
    pub body: Option<String>,
    /// Generate a body template with fake data instead of a fixed body.
    pub template: bool,
    pub id: Option<String>,
    pub priority: u32,
    pub collection: Option<String>,
    /// `http`, `records`, `ws`, or `sse`.
    pub kind: String,
}

impl Default for CreateMock {
    fn default() -> Self {
        Self {
            url: String::new(),
            output: None,
            directory: None,
            method: "GET".to_string(),
            status: 200,
            body: None,
            template: false,
            id: None,
            priority: 100,
            collection: None,
            kind: "http".to_string(),
        }
    }
}

/// The mock that [`create_mock`] wrote.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Created {
    pub id: String,
    pub path: PathBuf,
}

/// Write a mock file.
///
/// # Errors
/// When the mock makes no sense, or its file is there already.
pub fn create_mock(mock: CreateMock) -> anyhow::Result<Created> {
    let kind: MockKind = mock.kind.parse().map_err(|e| anyhow::anyhow!("{e}"))?;
    let extension = mock.output.as_deref().and_then(Path::extension);
    let format = match extension.and_then(|e| e.to_str()) {
        None | Some("yaml" | "yml") => "yaml",
        Some("json") => "json",
        Some(other) => anyhow::bail!("Unsupported format: {other}"),
    };
    let body = match mock.body {
        Some(body) => match body.strip_prefix('@') {
            Some(file) => Some(
                std::fs::read_to_string(file)
                    .map_err(|e| anyhow::anyhow!("Failed to read body file: {e}"))?,
            ),
            None => Some(body),
        },
        None => None,
    };

    let made = create(CreateInput {
        url: mock.url,
        method: mock.method,
        status: mock.status,
        body,
        template: mock.template,
        id: mock.id,
        priority: mock.priority,
        collection: mock.collection,
        format: format.to_string(),
        kind,
    })?;
    let path = mock.output.unwrap_or_else(|| {
        mock.directory
            .unwrap_or_else(|| crate::mocks_dir().into())
            .join(format!("{}.{format}", made.mock_id))
    });
    anyhow::ensure!(
        !path.exists(),
        "{} exists already: name another file",
        path.display()
    );
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| anyhow::anyhow!("Failed to create directory: {e}"))?;
    }
    std::fs::write(&path, crate::format_text(&made.content, format)?)
        .map_err(|e| anyhow::anyhow!("Failed to write mock file: {e}"))?;
    Ok(Created {
        id: made.mock_id,
        path,
    })
}
