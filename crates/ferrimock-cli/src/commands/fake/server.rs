//! Fake data HTTP server

use crate::commands::ui;
use base64::Engine;
use ferrimock::types::RequestContext;

use crate::ops::fake::{self, Data};

/// Start a fake data HTTP server
#[allow(clippy::disallowed_types)] // axum Query extractor requires std HashMap
#[allow(clippy::items_after_statements)] // Inner functions/structs are the standard axum handler pattern
pub async fn serve_fake_data(
    port: u16,
    host: &str,
    cors: bool,
    open_browser: bool,
    verbose: bool,
) -> anyhow::Result<()> {
    use axum::{
        Router,
        extract::{Path, Query},
        http::{HeaderMap, HeaderValue, StatusCode, header},
        response::{Html, IntoResponse, Response},
        routing::{get, post},
    };
    use std::collections::HashMap;

    // Index page handler
    async fn index_handler() -> Html<String> {
        Html(INDEX_HTML.to_string())
    }

    // Fake data handler
    async fn fake_data_handler(
        Path(generator): Path<String>,
        Query(params): Query<HashMap<String, String>>,
    ) -> Response {
        // Whatever is a number or a flag is one, as it would be in a template.
        let mut with: HashMap<String, serde_json::Value> = params
            .into_iter()
            .map(|(name, value)| {
                let says = serde_json::from_str::<serde_json::Value>(&value).ok();
                let says = says.filter(|says| says.is_number() || says.is_boolean());
                (name, says.unwrap_or_else(|| value.into()))
            })
            .collect();
        let mut whole = |name: &str| {
            let given = with.remove(name)?.as_u64()?;
            usize::try_from(given).ok()
        };
        let options = Data {
            generator,
            count: whole("count").unwrap_or(1),
            words: whole("words"),
            with,
            ..Data::default()
        };
        let results = match fake::generate_values(&options) {
            Ok(results) => results,
            Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
        };

        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );

        let body = serde_json::to_string(&results).unwrap_or_default();

        (headers, body).into_response()
    }

    // Image handler
    async fn fake_image_handler(
        Path(image_type): Path<String>,
        Query(params): Query<HashMap<String, String>>,
    ) -> Response {
        let mut args: HashMap<String, serde_json::Value> = params
            .into_iter()
            .map(|(name, value)| {
                let says = serde_json::from_str(&value).ok();
                (name, says.unwrap_or_else(|| value.into()))
            })
            .collect();
        if let Some(background) = args.remove("bg") {
            args.insert("bg_color".into(), background);
        }
        // A kind that is added to the service is served here without a further edit.
        let image = ferrimock::services::fake_image::request_from(Some(&image_type), &args)
            .and_then(|request| ferrimock::services::fake_image::generate_one(&request));
        match image {
            Ok(image) => ([(header::CONTENT_TYPE, image.mime_type)], image.bytes).into_response(),
            Err(e) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
        }
    }

    async fn fake_file_handler(
        Path(name): Path<String>,
        Query(params): Query<HashMap<String, String>>,
    ) -> Response {
        let mut args: HashMap<String, serde_json::Value> = params
            .into_iter()
            .map(|(name, value)| {
                let says = serde_json::from_str(&value).ok();
                (name, says.unwrap_or_else(|| value.into()))
            })
            .collect();
        args.insert("name".into(), name.into());
        let file = ferrimock::services::fake_file::request_from(&args)
            .and_then(|request| ferrimock::services::fake_file::generate_file(&request));
        match file {
            Ok(file) => {
                let name = file.name.replace(['"', '\r', '\n'], "");
                let headers = [
                    (header::CONTENT_TYPE, file.mime_type),
                    (
                        header::CONTENT_DISPOSITION,
                        format!("inline; filename=\"{name}\""),
                    ),
                ];
                (headers, file.bytes).into_response()
            }
            Err(e) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
        }
    }

    // PDF handler
    async fn fake_pdf_handler(Query(params): Query<HashMap<String, String>>) -> Response {
        let opts = crate::ops::fake::Pdf {
            pages: params
                .get("pages")
                .and_then(|v| v.parse().ok())
                .unwrap_or(1),
            text: params.get("text").cloned(),
            title: params.get("title").cloned(),
            preset: params
                .get("preset")
                .cloned()
                .unwrap_or_else(|| "plain".to_string()),
            page_size: params
                .get("page_size")
                .cloned()
                .unwrap_or_else(|| "a4".to_string()),
            orientation: params.get("orientation").cloned(),
            font: params.get("font").cloned(),
            accent: params.get("accent").cloned(),
            watermark: params.get("watermark").cloned(),
            data: params
                .get("data")
                .and_then(|data| serde_json::from_str(data).ok()),
            locale: params.get("locale").cloned(),
            scanned: params.get("scanned").is_some_and(|v| v != "false"),
            password: params.get("password").cloned(),
            header: params.get("header").cloned(),
            footer: params.get("footer").cloned(),
            paragraphs: params
                .get("paragraphs")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            ..crate::ops::fake::Pdf::default()
        };
        let spec = match super::pdf::build_spec(&opts) {
            Ok(spec) => spec,
            Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
        };
        let base64_data = ferrimock::fake_data::document::fake_pdf_document(&spec).base64;

        let bytes = match base64::engine::general_purpose::STANDARD.decode(&base64_data) {
            Ok(b) => b,
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        };

        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/pdf"),
        );
        headers.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("inline; filename=\"document.pdf\""),
        );
        (headers, bytes).into_response()
    }

    // Template render handler
    #[derive(serde::Deserialize)]
    struct RenderRequest {
        template: String,
        #[serde(default)]
        context: serde_json::Value,
    }

    async fn render_handler(axum::Json(req): axum::Json<RenderRequest>) -> Response {
        // Build RequestContext from the provided context
        let mut req_ctx = RequestContext::new();
        if !req.context.is_null() {
            if let Some(captures) = req.context.get("captures").and_then(|v| v.as_object()) {
                for (k, v) in captures {
                    if let Some(s) = v.as_str() {
                        req_ctx.captures.insert(k.clone(), s.to_string());
                    }
                }
            }
            if let Some(headers) = req.context.get("headers").and_then(|v| v.as_object()) {
                for (k, v) in headers {
                    if let Some(s) = v.as_str() {
                        req_ctx.headers.insert(k.clone(), s.to_string());
                    }
                }
            }
            if let Some(query) = req.context.get("query").and_then(|v| v.as_object()) {
                for (k, v) in query {
                    if let Some(s) = v.as_str() {
                        req_ctx.query.insert(k.clone(), s.to_string());
                    }
                }
            }
            if let Some(body) = req.context.get("body") {
                req_ctx.body = Some(body.to_string());
                req_ctx.body_json = Some(body.clone());
            }
        }

        match ferrimock::template::render_template(&req.template, &req_ctx) {
            Ok(result) => {
                let mut headers = HeaderMap::new();
                // Check if result is JSON
                if result.trim().starts_with('{') || result.trim().starts_with('[') {
                    headers.insert(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/json"),
                    );
                } else {
                    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
                }
                (headers, result).into_response()
            }
            Err(e) => (StatusCode::BAD_REQUEST, format!("Template error: {e}")).into_response(),
        }
    }

    // Build router
    let mut app = Router::new()
        .route("/", get(index_handler))
        .route("/fake/{generator}", get(fake_data_handler))
        .route("/fake/image/{image_type}", get(fake_image_handler))
        .route("/fake/pdf", get(fake_pdf_handler))
        .route("/fake/file/{name}", get(fake_file_handler))
        .route("/render", post(render_handler));

    // Add CORS if enabled
    if cors {
        use tower_http::cors::{Any, CorsLayer};
        app = app.layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods(Any)
                .allow_headers(Any),
        );
    }

    // Add logging if verbose
    if verbose {
        app = app.layer(axum::middleware::from_fn(
            |request: axum::extract::Request, next: axum::middleware::Next| async move {
                let (method, uri) = (request.method().clone(), request.uri().clone());
                let response = next.run(request).await;
                tracing::info!(
                    target: ferrimock::REQUEST_LOG,
                "{method} {uri} {}", response.status().as_u16()
                );
                response
            },
        ));
    }

    let listener = crate::commands::listen(host, port).await?;
    let address = format!("http://{}", listener.local_addr()?);
    crate::say!("{}", ui::success(&address));
    for (route, does) in [
        ("GET  /fake/:generator", "values"),
        ("GET  /fake/image/:kind", "images"),
        ("GET  /fake/pdf", "PDFs"),
        ("POST /render", "templates"),
    ] {
        crate::say!("  {route:<24}{}", ui::dim(does));
    }
    if open_browser {
        let _ = open::that(&address);
    }
    ferrimock::server::serve_with_graceful_shutdown(listener, app, std::future::pending())?
        .await
        .map_err(|e| anyhow::anyhow!("Server error: {e}"))?;

    Ok(())
}

const INDEX_HTML: &str = r#"<!DOCTYPE html>
<html>
<head>
  <title>Fake Data Server</title>
  <style>
    body { font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif; max-width: 800px; margin: 0 auto; padding: 2rem; }
    h1 { color: #333; }
    h2 { color: #666; margin-top: 2rem; }
    code { background: #f4f4f4; padding: 0.2rem 0.4rem; border-radius: 3px; }
    pre { background: #f4f4f4; padding: 1rem; border-radius: 5px; overflow-x: auto; }
    .endpoint { margin: 1rem 0; padding: 1rem; border: 1px solid #ddd; border-radius: 5px; }
    .method { font-weight: bold; color: #0066cc; }
    a { color: #0066cc; }
  </style>
</head>
<body>
  <h1>Fake Data Server</h1>
  <p>Generate fake data on-demand via HTTP.</p>

  <h2>Endpoints</h2>

  <div class="endpoint">
    <p><span class="method">GET</span> <code>/fake/:type</code></p>
    <p>Generate fake data. Examples:</p>
    <ul>
      <li><a href="/fake/name">/fake/name</a> - Random name</li>
      <li><a href="/fake/email">/fake/email</a> - Random email</li>
      <li><a href="/fake/uuid">/fake/uuid</a> - Random UUID</li>
      <li><a href="/fake/user">/fake/user</a> - Random user object</li>
      <li><a href="/fake/number?min=1&max=100">/fake/number?min=1&max=100</a> - Random number</li>
    </ul>
  </div>

  <div class="endpoint">
    <p><span class="method">GET</span> <code>/fake/image/:type</code></p>
    <p>Generate images. Examples:</p>
    <ul>
      <li><a href="/fake/image/placeholder?width=400&height=300">/fake/image/placeholder</a> - Placeholder image</li>
      <li><a href="/fake/image/avatar?initials=JS">/fake/image/avatar?initials=JS</a> - Avatar with initials</li>
      <li><a href="/fake/image/gradient">/fake/image/gradient</a> - Gradient image</li>
    </ul>
  </div>

  <div class="endpoint">
    <p><span class="method">GET</span> <code>/fake/pdf</code></p>
    <p>Generate PDF document.</p>
    <ul>
      <li><a href="/fake/pdf">/fake/pdf</a> - Single page PDF</li>
      <li><a href="/fake/pdf?pages=5">/fake/pdf?pages=5</a> - Multi-page PDF</li>
    </ul>
  </div>

  <div class="endpoint">
    <p><span class="method">POST</span> <code>/render</code></p>
    <p>Render a template with fake data.</p>
    <pre>curl -X POST http://localhost:PORT/render \
  -H "Content-Type: application/json" \
  -d '{"template": "{\"name\": \"{{ fake_name() }}\"}"}'</pre>
  </div>

  <h2>Available Generators</h2>
  <p>identity: name, first_name, last_name, username, password, title, suffix</p>
  <p>contact: email, free_email, phone, cell_phone</p>
  <p>company: company, job_title, industry</p>
  <p>internet: url, domain, ipv4, ipv6, mac_address, user_agent</p>
  <p>finance: credit_card, currency_code, price, amount</p>
  <p>datetime: date, time, iso_date, unix_timestamp</p>
  <p>location: city, state, country, latitude, longitude</p>
  <p>text: word, words, sentence, paragraph, slug</p>
  <p>identifiers: uuid, token, sha256, md5, jwt</p>
  <p>composite: user, address</p>
</body>
</html>"#;
