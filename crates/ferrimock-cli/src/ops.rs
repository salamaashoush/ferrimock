//! The operations behind the `mock` and `fake` subcommands, for a host that
//! defines its own command line.
//!
//! These print what comes out, as the `ferrimock` command does. A host that wants
//! the results, or that has no use for clap, depends on [`ferrimock_ops`], which
//! does the work.
//!
//! The types here are plain data with public fields, so a host builds them from
//! whatever argument parser it uses and keeps its own flag names, help text,
//! and aliases.

#[cfg(feature = "verify")]
pub use ferrimock_ops::check;

pub use crate::commands::consolidate::{ConsolidateArgs, consolidate_mocks};
pub use crate::commands::convert::{ConvertHarOptions, convert_har};
pub use crate::commands::export::{export_to_har, export_to_har_from};
pub use crate::commands::format::format_mocks;
pub use crate::commands::list::{list_mocks, list_mocks_in};
pub use crate::commands::recordings::list_recordings;
pub use crate::commands::reload::reload_mocks;
pub use crate::commands::serve::{MockServerConfig, serve_mock_server};
pub use crate::commands::show::{show_mock, show_mock_in};
pub use crate::commands::test::{TestMockParams, test_mock_match};
use crate::commands::ui;
pub use crate::commands::validate::validate_mocks;
pub use ferrimock::profile::{DeclarativeProfile, PlaceholderRule};
pub use ferrimock_ops::format_for;

/// What `new` needs to write one mock.
///
/// Without a `url`, or with `interactive`, the wizard runs and the other
/// fields become its starting answers.
#[derive(Debug, Clone)]
pub struct CreateMock {
    pub url: Option<String>,
    /// Defaults to `mocks/collections/<id>.yaml`.
    pub output: Option<String>,
    pub method: String,
    pub status: u16,
    /// A JSON string, or `@path` to read one from a file.
    pub body: Option<String>,
    /// Generate a body template with fake data instead of a fixed body.
    pub template: bool,
    pub id: Option<String>,
    pub priority: u32,
    pub collection: Option<String>,
    /// `http`, `ws`, or `sse`.
    pub kind: String,
    pub interactive: bool,
}

impl Default for CreateMock {
    fn default() -> Self {
        Self {
            url: None,
            output: None,
            method: "GET".to_string(),
            status: 200,
            body: None,
            template: false,
            id: None,
            priority: 100,
            collection: None,
            kind: "http".to_string(),
            interactive: false,
        }
    }
}

/// Write a mock file from `opts`, through the wizard when it asks for one.
pub fn create_mock(opts: CreateMock) -> anyhow::Result<()> {
    let CreateMock {
        url,
        output,
        method,
        status,
        body,
        template,
        id,
        priority,
        collection,
        kind,
        interactive,
    } = opts;
    match (interactive, url) {
        (true, url) | (false, url @ None) => crate::commands::wizard::run_wizard(
            url, output, &method, status, body, template, id, priority, collection, &kind,
        ),
        (false, Some(url)) => {
            let made = ferrimock_ops::create_mock(ferrimock_ops::CreateMock {
                url: url.clone(),
                output: output.map(Into::into),
                directory: Some(crate::config::mocks_dir().into()),
                method: method.clone(),
                status,
                body,
                template,
                id,
                priority,
                collection,
                kind,
            })?;
            crate::say!(
                "{}  {} {url}",
                ui::success(&made.path.display().to_string()),
                method.to_uppercase()
            );
            Ok(())
        }
    }
}

/// The operations behind the `fake` subcommand.
pub mod fake {
    #[cfg(feature = "fake-media")]
    pub use crate::commands::fake::file::Target;
    use crate::commands::fake::{data, preview, server};
    #[cfg(feature = "fake-media")]
    use crate::commands::fake::{file, image, pdf};
    pub use ferrimock::services::fake_data::GeneratorInfo;
    #[cfg(feature = "fake-media")]
    pub use ferrimock::services::fake_file::{FakeFile, FakeFileRequest};
    #[cfg(feature = "fake-media")]
    pub use ferrimock::services::fake_image::{FakeImageResult, IMAGE_TYPES};
    #[cfg(feature = "fake-media")]
    pub use ferrimock::services::fake_pdf::FakePdfOutput;

    /// What `fake data` needs to print values of one generator.
    #[derive(Debug, Clone)]
    pub struct Data {
        pub generator: String,
        pub count: usize,
        pub min: Option<f64>,
        pub max: Option<f64>,
        /// Word count, for the sentence and paragraph generators.
        pub words: Option<usize>,
        /// Length, for the alphanumeric and token generators.
        pub length: Option<usize>,
        /// Any other argument of the generator.
        pub with: std::collections::HashMap<String, serde_json::Value>,
        /// `text`, `json`, or `csv`.
        pub format: String,
        /// Also put the result on the clipboard.
        pub copy: bool,
    }

    impl Default for Data {
        fn default() -> Self {
            Self {
                generator: String::new(),
                count: 1,
                min: None,
                max: None,
                words: None,
                length: None,
                with: std::collections::HashMap::new(),
                format: "text".to_string(),
                copy: false,
            }
        }
    }

    /// Generate `count` values of `generator` and return them as strings.
    pub fn generate_data(opts: &Data) -> anyhow::Result<Vec<String>> {
        let values = generate_values(opts)?;
        Ok(values
            .iter()
            .map(ferrimock::services::fake_data::shown)
            .collect())
    }

    /// Generate `count` values of `generator`, each as the JSON it is.
    pub fn generate_values(opts: &Data) -> anyhow::Result<Vec<serde_json::Value>> {
        use ferrimock::services::fake_data;
        if fake_data::find(&opts.generator).is_none() {
            anyhow::bail!(
                "Unknown generator: '{}'. Use 'fake list' to see available generators.",
                opts.generator
            );
        }
        Ok(fake_data::generate_values(&fake_data::FakeDataInput {
            generator: opts.generator.clone(),
            count: opts.count.max(1),
            min: opts.min,
            max: opts.max,
            words: opts.words,
            length: opts.length,
            args: opts.with.clone(),
        })?)
    }

    /// Return the canonical generator catalogue, optionally filtered by category and search term.
    pub fn list_generators(category: Option<&str>, search: Option<&str>) -> Vec<GeneratorInfo> {
        ferrimock::services::fake_data::list_generators(category, search)
    }

    /// Print `count` values of `generator` in `format`.
    pub fn data(opts: &Data) -> anyhow::Result<()> {
        data::generate_fake_data(opts)
    }

    /// Print the generators in `category` (all of them when `None`) in `format`.
    pub fn list_category(category: Option<&str>, format: &str) -> anyhow::Result<()> {
        data::list_generators_for_category(category, format)
    }

    /// What `fake list` needs.
    #[derive(Debug, Clone, Default)]
    pub struct ListGenerators {
        pub category: Option<String>,
        /// Substring of a generator's name or description.
        pub search: Option<String>,
        /// Include descriptions and examples.
        pub verbose: bool,
        /// `text` or `json`; empty means text.
        pub format: String,
    }

    /// Print the generators, filtered by `opts`.
    pub fn list(opts: &ListGenerators) -> anyhow::Result<()> {
        let format = if opts.format.is_empty() {
            "text"
        } else {
            opts.format.as_str()
        };
        data::list_generators(
            opts.category.as_deref(),
            opts.search.as_deref(),
            opts.verbose,
            format,
        )
    }

    #[cfg(feature = "fake-media")]
    /// What `fake image` needs to write one image.
    #[derive(Debug, Clone)]
    pub struct Image {
        /// Any of [`IMAGE_TYPES`].
        pub kind: String,
        pub width: u32,
        pub height: u32,
        /// Hex colour, such as `#FF0000`.
        pub bg_color: Option<String>,
        pub text_color: Option<String>,
        pub text: Option<String>,
        /// For avatars.
        pub initials: Option<String>,
        /// Gradient start colour.
        pub start: Option<String>,
        /// Gradient end colour.
        pub end: Option<String>,
        /// `horizontal`, `vertical`, or `diagonal`.
        pub direction: String,
        /// `png`, `jpeg`, `webp`, `gif`, `bmp`, `ico` or `svg`.
        pub format: String,
        /// JPEG quality, 1 to 100.
        pub quality: u8,
        pub output: Option<String>,
        pub base64: bool,
        pub data_uri: bool,
        /// Coloured rather than grey noise.
        pub colored: bool,
        /// Octaves of detail, for `plasma`.
        pub octaves: Option<u32>,
        /// Grid or module counts, for `qr`, `heatmap`, `identicon` and `scan`.
        pub cells: Option<u32>,
        /// Rows, for `heatmap`.
        pub rows: Option<u32>,
        /// Data points, for `chart`, and digits, for `barcode`.
        pub points: Option<u32>,
        /// Seed string an `identicon` is derived from.
        pub seed: Option<String>,
        /// Dark rather than light chrome, for `screenshot`.
        pub dark: bool,
        /// Which one of its kind, such as `sea` of a photo.
        pub style: Option<String>,
        /// Heading of a chart, a screen or a card.
        pub title: Option<String>,
        /// The numbers of a chart, or what a document is about.
        pub data: Option<serde_json::Value>,
        /// How many images to write. Above one, `output` needs a `%n`.
        pub count: usize,
        /// Open the result in the default viewer.
        pub open: bool,
    }

    #[cfg(feature = "fake-media")]
    impl Default for Image {
        fn default() -> Self {
            Self {
                kind: "placeholder".to_string(),
                width: 200,
                height: 200,
                bg_color: None,
                text_color: None,
                text: None,
                initials: None,
                start: None,
                end: None,
                direction: "horizontal".to_string(),
                format: "png".to_string(),
                quality: 85,
                output: None,
                base64: false,
                data_uri: false,
                colored: false,
                octaves: None,
                cells: None,
                rows: None,
                points: None,
                seed: None,
                dark: false,
                style: None,
                title: None,
                data: None,
                count: 1,
                open: false,
            }
        }
    }

    #[cfg(feature = "fake-media")]
    /// Generate `count` images described by `opts` and return their raw bytes & base64.
    pub fn generate_images(opts: &Image) -> anyhow::Result<Vec<FakeImageResult>> {
        let request = image::to_service_request(opts);
        ferrimock::services::fake_image::generate_images(&request).map_err(anyhow::Error::from)
    }

    #[cfg(feature = "fake-media")]
    /// Write, print, or open the image `opts` describes.
    pub fn image(opts: &Image) -> anyhow::Result<()> {
        image::generate_fake_image(opts)
    }

    #[cfg(feature = "fake-media")]
    /// What `fake pdf` needs to write one document.
    #[derive(Debug, Clone)]
    pub struct Pdf {
        /// Lower bound on pages; longer content flows past it.
        pub pages: u32,
        pub text: Option<String>,
        pub title: Option<String>,
        /// One of the names `PdfPreset::ALL` carries.
        pub preset: String,
        /// Repeat the preset body to fill `pages` rather than padding blanks.
        pub repeat: bool,
        pub paragraphs: usize,
        /// Tables to add, each `ROWSxCOLS`.
        pub tables: Vec<String>,
        /// Images to embed, each `WIDTHxHEIGHT` in pixels.
        pub images: Vec<String>,
        /// Charts to draw, each `KIND:POINTS`, as `bar:8`.
        pub charts: Vec<String>,
        /// Bulleted lists, by item count.
        pub lists: Vec<usize>,
        /// Label and value blocks, by pair count.
        pub key_values: Vec<usize>,
        pub callouts: usize,
        /// Newspaper columns, as `COLUMNSxPARAGRAPHS`.
        pub columns: Option<String>,
        /// `a4`, `letter`, `legal`, `a3`, `a5` or `tabloid`.
        pub page_size: String,
        /// `portrait` or `landscape`; unset takes the preset's choice.
        pub orientation: Option<String>,
        /// `helvetica`, `times` or `courier`; unset takes the preset's choice.
        pub font: Option<String>,
        /// Accent colour as hex; unset draws one from the seed.
        pub accent: Option<String>,
        pub margin: Option<f64>,
        pub watermark: Option<String>,
        /// Running head; empty suppresses the preset's.
        pub header: Option<String>,
        /// Running foot; empty suppresses the preset's.
        pub footer: Option<String>,
        pub no_page_numbers: bool,
        pub author: Option<String>,
        pub subject: Option<String>,
        pub keywords: Option<String>,
        /// What it is about, such as the order an API answered with.
        pub data: Option<serde_json::Value>,
        /// Whose names, money and dates it has.
        pub locale: Option<String>,
        /// Pictures of the pages instead of text.
        pub scanned: bool,
        /// What a reader has to know to open it.
        pub password: Option<String>,
        /// How many documents to write. Above one, `output` needs a `%n`.
        pub count: usize,
        pub output: Option<String>,
        pub base64: bool,
        pub data_uri: bool,
        pub open: bool,
    }

    #[cfg(feature = "fake-media")]
    impl Default for Pdf {
        fn default() -> Self {
            Self {
                pages: 1,
                text: None,
                title: None,
                preset: "plain".to_string(),
                repeat: false,
                paragraphs: 0,
                tables: Vec::new(),
                images: Vec::new(),
                charts: Vec::new(),
                lists: Vec::new(),
                key_values: Vec::new(),
                callouts: 0,
                columns: None,
                page_size: "a4".to_string(),
                orientation: None,
                font: None,
                accent: None,
                margin: None,
                watermark: None,
                header: None,
                footer: None,
                no_page_numbers: false,
                author: None,
                subject: None,
                keywords: None,
                data: None,
                locale: None,
                scanned: false,
                password: None,
                count: 1,
                output: None,
                base64: false,
                data_uri: false,
                open: false,
            }
        }
    }

    #[cfg(feature = "fake-media")]
    /// Generate a single PDF document described by `opts` and return its structured output.
    pub fn generate_pdf(opts: &Pdf) -> anyhow::Result<FakePdfOutput> {
        let request = pdf::to_service_request(opts);
        ferrimock::services::fake_pdf::generate_pdf(&request).map_err(anyhow::Error::from)
    }

    #[cfg(feature = "fake-media")]
    /// Generate `count` PDF documents described by `opts` and return each structured output.
    pub fn generate_pdfs(opts: &Pdf) -> anyhow::Result<Vec<FakePdfOutput>> {
        let request = pdf::to_service_request(opts);
        ferrimock::services::fake_pdf::generate_pdfs(&request).map_err(anyhow::Error::from)
    }

    #[cfg(feature = "fake-media")]
    /// Write or print the file `request` describes.
    pub fn file(request: &FakeFileRequest, target: &Target) -> anyhow::Result<()> {
        file::write(request, target)
    }

    #[cfg(feature = "fake-media")]
    /// Write, print, or open the PDF `opts` describes.
    pub fn pdf(opts: &Pdf) -> anyhow::Result<()> {
        pdf::generate_fake_pdf(opts)
    }

    /// What `fake preview` needs to render a template.
    #[derive(Debug, Clone)]
    pub struct Preview {
        /// The template text; `file` is read when this is `None`.
        pub template: Option<String>,
        pub file: Option<String>,
        /// Request context as JSON: `captures`, `headers`, `query`, `body`.
        pub context: Option<String>,
        /// How many times to render it.
        pub count: usize,
        /// `text` or `json`.
        pub format: String,
    }

    impl Default for Preview {
        fn default() -> Self {
            Self {
                template: None,
                file: None,
                context: None,
                count: 1,
                format: "text".to_string(),
            }
        }
    }

    /// Render the template `opts` names and return each rendered output string.
    pub async fn preview_template(opts: &Preview) -> anyhow::Result<Vec<String>> {
        let template_content = if let Some(ref t) = opts.template {
            t.clone()
        } else if let Some(ref f) = opts.file {
            tokio::fs::read_to_string(f).await?
        } else {
            anyhow::bail!("Provide a template string or --file path");
        };

        let context = match opts.context.as_deref() {
            Some(raw) => Some(serde_json::from_str::<serde_json::Value>(raw)?),
            None => None,
        };

        ferrimock::services::template::render(ferrimock::services::template::TemplateInput {
            template: template_content,
            context,
            count: opts.count.max(1),
        })
        .map_err(|e| anyhow::anyhow!("Template error: {e}"))
    }

    /// Render the template `opts` names, the way a mock response would, and print it.
    pub async fn preview(opts: Preview) -> anyhow::Result<()> {
        preview::preview_template(
            opts.template.as_deref(),
            opts.file.as_deref(),
            opts.context.as_deref(),
            opts.count,
            &opts.format,
        )
        .await
    }

    /// What `fake serve` needs to listen.
    #[derive(Debug, Clone)]
    pub struct Server {
        pub port: u16,
        pub host: String,
        pub cors: bool,
        pub open: bool,
        pub verbose: bool,
    }

    impl Default for Server {
        fn default() -> Self {
            Self {
                port: 3005,
                host: "127.0.0.1".to_string(),
                cors: false,
                open: false,
                verbose: false,
            }
        }
    }

    /// Serve the generators and template rendering over HTTP until stopped.
    pub async fn serve(opts: Server) -> anyhow::Result<()> {
        server::serve_fake_data(opts.port, &opts.host, opts.cors, opts.open, opts.verbose).await
    }
}

#[cfg(test)]
// A test that cannot set up is a failed test; expect is the shortest way to say so.
#[allow(clippy::expect_used)]
mod tests {
    use super::{CreateMock, create_mock};

    /// A host builds `CreateMock` from its own flags and gets a file the
    /// registry loads. `template: true` is the branch that once wrote an
    /// unregistered function into the body.
    #[tokio::test]
    async fn create_mock_with_template_writes_a_loadable_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let output = dir.path().join("users.yaml");

        create_mock(CreateMock {
            url: Some("/api/users/:id".to_string()),
            output: Some(output.to_string_lossy().into_owned()),
            template: true,
            id: Some("get-user".to_string()),
            ..CreateMock::default()
        })
        .expect("create_mock");

        let registry = ferrimock::engine::MockRegistry::new();
        let loaded = registry
            .load_from_directory(dir.path().to_string_lossy().as_ref())
            .await
            .expect("the written mock loads");
        assert_eq!(loaded, 1, "one mock loaded from {}", output.display());
    }

    #[tokio::test]
    async fn ops_consolidate_applies_declarative_profile() {
        let dir = tempfile::tempdir().expect("tempdir");
        let input = dir.path().join("in.json");
        let output = dir.path().join("out.json");

        let collection = serde_json::json!({
            "name": "session",
            "enabled": true,
            "mocks": [
                {
                    "id": "m1",
                    "match": "GET exact:/v2/orders/90001",
                    "response": { "status": 200, "text": r#"{"code":"a","secret_key":"k1"}"# }
                },
                {
                    "id": "m2",
                    "match": "GET exact:/v2/orders/90002",
                    "response": { "status": 200, "text": r#"{"code":"b","secret_key":"k2"}"# }
                },
                {
                    "id": "m3",
                    "match": "GET exact:/v2/orders/90003",
                    "response": { "status": 200, "text": r#"{"code":"c","secret_key":"k3"}"# }
                }
            ]
        });
        tokio::fs::write(
            &input,
            serde_json::to_string_pretty(&collection).expect("json"),
        )
        .await
        .expect("write input");

        let profile = super::DeclarativeProfile::from_str_auto(
            r#"
literal_segments: ["v2"]
placeholder_rules:
  - after_segment: orders
    placeholder_name: order_id
field_type_overrides:
  code: uuid
redact_fields: ["secret_key"]
"#,
        )
        .expect("profile");

        Box::pin(super::consolidate_mocks(super::ConsolidateArgs {
            input: input.to_string_lossy().into_owned(),
            output: output.to_string_lossy().into_owned(),
            format: "json".to_string(),
            min_pattern: 3,
            enable_templates: true,
            profile: Some(profile),
            ..super::ConsolidateArgs::default()
        }))
        .await
        .expect("consolidate_mocks");

        let written = tokio::fs::read_to_string(&output)
            .await
            .expect("read output");
        assert!(written.contains("/v2/orders/{order_id}"), "got:\n{written}");
        assert!(written.contains("uuid()"), "got:\n{written}");
        assert!(!written.contains("k1"), "secret leaked:\n{written}");
        assert!(
            written.contains("[REDACTED]"),
            "missing redaction:\n{written}"
        );
    }

    #[tokio::test]
    async fn ops_fake_data_returning_functions_and_catalogue_parity() {
        use super::fake;

        let cli_catalogue = fake::list_generators(None, None);
        let svc_catalogue = ferrimock::services::fake_data::list_generators(None, None);
        assert_eq!(cli_catalogue, svc_catalogue);

        let emails = fake::generate_data(&fake::Data {
            generator: "email".into(),
            count: 3,
            ..fake::Data::default()
        })
        .expect("generate_data");
        assert_eq!(emails.len(), 3);
        assert!(emails.iter().all(|e| e.contains('@')));

        let rendered = fake::preview_template(&fake::Preview {
            template: Some("hello {{ captures.name }}".into()),
            context: Some(r#"{"captures":{"name":"ferrimock"}}"#.into()),
            count: 2,
            ..fake::Preview::default()
        })
        .await
        .expect("preview_template");
        assert_eq!(rendered, vec!["hello ferrimock", "hello ferrimock"]);
    }

    #[cfg(feature = "fake-media")]
    #[test]
    fn ops_fake_media_returns_bytes() {
        use super::fake;

        let images = fake::generate_images(&fake::Image {
            kind: "identicon".into(),
            width: 64,
            height: 64,
            seed: Some("alice".into()),
            count: 2,
            ..fake::Image::default()
        })
        .expect("generate_images");
        assert_eq!(images.len(), 2);
        assert!(
            images
                .first()
                .expect("first image")
                .bytes
                .starts_with(&[0x89, b'P', b'N', b'G'])
        );

        let pdf = fake::generate_pdf(&fake::Pdf {
            preset: "invoice".into(),
            pages: 1,
            tables: vec!["2x2".into()],
            ..fake::Pdf::default()
        })
        .expect("generate_pdf");
        assert!(pdf.bytes.starts_with(b"%PDF-"));
    }
}
