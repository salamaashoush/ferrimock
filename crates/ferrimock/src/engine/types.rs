//! Re-export all types from `crate::types` and provide template rendering extensions

// Re-export everything from `crate::types`
pub use crate::types::*;

use http::HeaderMap;
use rustc_hash::FxHashMap;

/// Extension trait for ResponseGenerator to add template rendering support
///
/// This trait provides the original `generate()` and `generate_dynamic()` methods
/// that were removed from `crate::types` to avoid circular dependencies.
pub trait ResponseGeneratorExt {
    /// Generate the response as bytes (supports templates)
    fn generate(
        &self,
    ) -> impl std::future::Future<Output = Result<bytes::Bytes, crate::FerrimockError>> + Send;

    /// Generate the response with request context (supports templates)
    fn generate_with_context(
        &self,
        context: &RequestContext,
    ) -> impl std::future::Future<Output = Result<bytes::Bytes, crate::FerrimockError>> + Send;

    /// Generate response dynamically (for templates with request context)
    /// Returns DynamicResponse which may override status and headers
    #[allow(clippy::too_many_arguments)]
    fn generate_dynamic(
        &self,
        method: &str,
        uri: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body: Option<&[u8]>,
        captures: FxHashMap<String, String>,
        vars: Option<&serde_json::Map<String, serde_json::Value>>,
    ) -> impl std::future::Future<Output = Result<DynamicResponse, crate::FerrimockError>> + Send;

    /// [`Self::generate_dynamic_with_runtime`] for a host that can send a body in
    /// pieces: see [`DynamicResponse::stream`].
    #[allow(clippy::too_many_arguments)]
    fn generate_open(
        &self,
        method: &str,
        uri: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body: Option<&[u8]>,
        captures: FxHashMap<String, String>,
        vars: Option<&serde_json::Map<String, serde_json::Value>>,
        runtime: Option<crate::template::TemplateRuntime>,
    ) -> impl std::future::Future<Output = Result<DynamicResponse, crate::FerrimockError>> + Send;

    /// Generate response dynamically with an optional registry-scoped template runtime.
    #[allow(clippy::too_many_arguments)]
    fn generate_dynamic_with_runtime(
        &self,
        method: &str,
        uri: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body: Option<&[u8]>,
        captures: FxHashMap<String, String>,
        vars: Option<&serde_json::Map<String, serde_json::Value>>,
        runtime: Option<crate::template::TemplateRuntime>,
    ) -> impl std::future::Future<Output = Result<DynamicResponse, crate::FerrimockError>> + Send;

    /// Synchronous response generation for Inline, FileCached, and Template bodies.
    ///
    /// Returns `Err` with `"NEEDS_ASYNC"` for `File` bodies (which need crate::fs::read)
    /// or if the mock has a delay configured (which needs tokio::time::sleep).
    ///
    /// This avoids the ~98us NAPI async bridge overhead for the common case where
    /// no actual I/O is needed.
    #[allow(clippy::too_many_arguments)]
    fn generate_dynamic_sync(
        &self,
        method: &str,
        uri: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body: Option<&[u8]>,
        captures: FxHashMap<String, String>,
        vars: Option<&serde_json::Map<String, serde_json::Value>>,
    ) -> Result<DynamicResponse, crate::FerrimockError>;

    /// Synchronous response generation with an optional registry-scoped template runtime.
    #[allow(clippy::too_many_arguments)]
    fn generate_dynamic_sync_with_runtime(
        &self,
        method: &str,
        uri: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body: Option<&[u8]>,
        captures: FxHashMap<String, String>,
        vars: Option<&serde_json::Map<String, serde_json::Value>>,
        runtime: Option<crate::template::TemplateRuntime>,
    ) -> Result<DynamicResponse, crate::FerrimockError>;

    /// Check if this response can be generated synchronously (no file I/O, no delay).
    fn can_generate_sync(&self) -> bool;
}

/// Fast base64 detection using byte-level checks.
/// Short-circuits immediately for JSON/HTML/text (first byte is `{`, `[`, `"`, `<`).
fn is_likely_base64(s: &str) -> bool {
    let bytes = s.trim().as_bytes();
    match bytes.first() {
        Some(b'{' | b'[' | b'"' | b'<') | None => false,
        _ => bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'='),
    }
}

/// Try to decode a rendered string as base64 binary data.
/// Returns `Some(Bytes)` if the output looks like pure base64, `None` otherwise.
fn try_decode_base64(rendered: &str) -> Option<bytes::Bytes> {
    if is_likely_base64(rendered) {
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, rendered.trim())
            .ok()
            .map(bytes::Bytes::from)
    } else {
        None
    }
}

/// A file, with its type unless the mock says which one it has.
fn file_response(
    coded: &str,
    bytes: bytes::Bytes,
    headers: &FxHashMap<String, String>,
) -> DynamicResponse {
    let is_named = headers
        .keys()
        .any(|name| name.eq_ignore_ascii_case("content-type"));
    let media = crate::template::fake_data::type_of_file(coded.trim(), &bytes);
    let mut response = DynamicResponse::body_only(bytes);
    if let Some(media) = media.filter(|_| !is_named) {
        let mut headers = FxHashMap::default();
        headers.insert("content-type".to_string(), media);
        response.headers = Some(headers);
    }
    response
}

/// Render a template and convert to DynamicResponse, handling base64 and structured responses.
fn render_to_dynamic(
    template: &str,
    hash: u64,
    context: &RequestContext,
    mock_id: Option<&str>,
    headers: &FxHashMap<String, String>,
    structured_response: bool,
    may_produce_base64: bool,
    may_be_envelope: bool,
) -> Result<DynamicResponse, crate::FerrimockError> {
    let rendered = crate::template::render_template_with_hash(template, hash, context, mock_id)
        .map_err(|e| crate::mp_err!("Template rendering failed: {e}"))?;

    if may_produce_base64 && let Some(decoded) = try_decode_base64(&rendered) {
        return Ok(file_response(&rendered, decoded, headers));
    }

    if structured_response && may_be_envelope {
        Ok(DynamicResponse::from_rendered_string(rendered))
    } else {
        Ok(DynamicResponse::body_only(bytes::Bytes::from(rendered)))
    }
}

/// Convert fast-rendered bytes into a `DynamicResponse`, applying base64 /
/// structured-envelope detection ONLY when compile-time hints say it's possible.
fn fast_bytes_to_dynamic(
    output: bytes::Bytes,
    headers: &FxHashMap<String, String>,
    structured_response: bool,
    may_produce_base64: bool,
    may_be_envelope: bool,
) -> DynamicResponse {
    if !(may_produce_base64 || structured_response && may_be_envelope) {
        return DynamicResponse::body_only(output);
    }
    if let Ok(rendered) = std::str::from_utf8(&output) {
        if may_produce_base64 && let Some(decoded) = try_decode_base64(rendered) {
            return file_response(rendered, decoded, headers);
        }
        if structured_response && may_be_envelope {
            return DynamicResponse::from_rendered_string(rendered.to_string());
        }
    }
    DynamicResponse::body_only(output)
}

impl ResponseGeneratorExt for ResponseGenerator {
    async fn generate(&self) -> Result<bytes::Bytes, crate::FerrimockError> {
        self.generate_with_context(&RequestContext::new()).await
    }

    async fn generate_with_context(
        &self,
        context: &RequestContext,
    ) -> Result<bytes::Bytes, crate::FerrimockError> {
        if let Some(delay) = self.delay {
            crate::task::sleep(delay).await;
        }

        match &self.body {
            BodySource::Inline(cached_bytes) => Ok(cached_bytes.clone()),
            BodySource::FileCached(file) => Ok(file.bytes.clone()),
            BodySource::File(path) => {
                let content = crate::fs::read(path).await?;
                Ok(bytes::Bytes::from(content))
            }
            BodySource::Folder(folder) => Err(crate::mp_err!(
                "which file of {} it is depends on the request",
                folder.root.display()
            )),
            BodySource::Template { source, hash } => {
                let dynamic = render_to_dynamic(
                    source,
                    *hash,
                    context,
                    None,
                    &self.headers,
                    self.structured_response,
                    true,
                    true,
                )?;
                Ok(dynamic.body)
            }
            BodySource::Handler { handler, .. } | BodySource::ForeignHandler(handler) => {
                let dynamic = handler(context.clone()).await?.whole().await?;
                Ok(dynamic.body)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn generate_dynamic(
        &self,
        method: &str,
        uri: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body: Option<&[u8]>,
        captures: FxHashMap<String, String>,
        vars: Option<&serde_json::Map<String, serde_json::Value>>,
    ) -> Result<DynamicResponse, crate::FerrimockError> {
        self.generate_dynamic_with_runtime(method, uri, query, headers, body, captures, vars, None)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn generate_dynamic_with_runtime(
        &self,
        method: &str,
        uri: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body: Option<&[u8]>,
        captures: FxHashMap<String, String>,
        vars: Option<&serde_json::Map<String, serde_json::Value>>,
        runtime: Option<crate::template::TemplateRuntime>,
    ) -> Result<DynamicResponse, crate::FerrimockError> {
        let open = self
            .generate_open(method, uri, query, headers, body, captures, vars, runtime)
            .await?;
        Ok(open.whole().await?)
    }

    #[allow(clippy::too_many_arguments)]
    async fn generate_open(
        &self,
        method: &str,
        uri: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body: Option<&[u8]>,
        captures: FxHashMap<String, String>,
        vars: Option<&serde_json::Map<String, serde_json::Value>>,
        runtime: Option<crate::template::TemplateRuntime>,
    ) -> Result<DynamicResponse, crate::FerrimockError> {
        if let Some(delay) = self.delay {
            crate::task::sleep(delay).await;
        }

        match &self.body {
            BodySource::Template { source, hash } => {
                // Scoped synchronously around template rendering (never held across .await)
                let _runtime_guard = runtime.map(crate::template::ScopedTemplateRuntime::enter);
                match crate::template::fast::try_render_fast(
                    source, *hash, method, uri, query, headers, &captures, vars, None,
                ) {
                    crate::template::fast::FastRenderOutcome::Rendered {
                        output,
                        may_produce_base64,
                        may_be_envelope,
                    } => Ok(fast_bytes_to_dynamic(
                        output,
                        &self.headers,
                        self.structured_response,
                        may_produce_base64,
                        may_be_envelope,
                    )),
                    crate::template::fast::FastRenderOutcome::FallbackToTera {
                        may_produce_base64,
                        may_be_envelope,
                    } => {
                        let mut context = RequestContext::from_request_selective(
                            method,
                            uri,
                            query,
                            headers,
                            body,
                            self.context_uses_headers,
                            self.context_uses_body,
                        );
                        context.captures = captures;
                        context.vars = vars.cloned();
                        render_to_dynamic(
                            source,
                            *hash,
                            &context,
                            None,
                            &self.headers,
                            self.structured_response,
                            may_produce_base64,
                            may_be_envelope,
                        )
                    }
                }
            }
            BodySource::Handler { handler, needs } => {
                let mut context = RequestContext::from_request_for_handler_selective(
                    method, uri, query, headers, body, *needs,
                );
                context.captures = captures;
                context.vars = vars.cloned();
                handler(context).await
            }
            BodySource::ForeignHandler(handler) => {
                let mut context =
                    RequestContext::from_request_for_handler(method, uri, query, headers, body);
                context.captures = captures;
                context.vars = vars.cloned();
                handler(context).await
            }
            // Read here rather than through `generate`, which would wait for the
            // delay a second time.
            BodySource::Inline(bytes) => Ok(DynamicResponse::body_only(bytes.clone())),
            file @ (BodySource::FileCached(_) | BodySource::File(_) | BodySource::Folder(_)) => {
                let asked = crate::files::Asked {
                    status: self.status,
                    named: &self.headers,
                    method,
                    path: uri,
                    headers,
                    captures: &captures,
                };
                // Few mocks are files, and the others need not make room for this.
                let answered = Box::pin(async move {
                    match crate::files::answer(file, asked).await? {
                        Some(answer) => answer.open().await,
                        None => Ok(DynamicResponse::fallthrough()),
                    }
                });
                Ok(answered.await?)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn generate_dynamic_sync(
        &self,
        method: &str,
        uri: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body: Option<&[u8]>,
        captures: FxHashMap<String, String>,
        vars: Option<&serde_json::Map<String, serde_json::Value>>,
    ) -> Result<DynamicResponse, crate::FerrimockError> {
        self.generate_dynamic_sync_with_runtime(
            method, uri, query, headers, body, captures, vars, None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn generate_dynamic_sync_with_runtime(
        &self,
        method: &str,
        uri: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body: Option<&[u8]>,
        captures: FxHashMap<String, String>,
        vars: Option<&serde_json::Map<String, serde_json::Value>>,
        runtime: Option<crate::template::TemplateRuntime>,
    ) -> Result<DynamicResponse, crate::FerrimockError> {
        if self.delay.is_some() {
            return Err(crate::mp_err!("NEEDS_ASYNC"));
        }

        match &self.body {
            BodySource::File(_)
            | BodySource::Folder(_)
            | BodySource::Handler { .. }
            | BodySource::ForeignHandler(_) => Err(crate::mp_err!("NEEDS_ASYNC")),
            BodySource::Template { source, hash } => {
                let _runtime_guard = runtime.map(crate::template::ScopedTemplateRuntime::enter);
                match crate::template::fast::try_render_fast(
                    source, *hash, method, uri, query, headers, &captures, vars, None,
                ) {
                    crate::template::fast::FastRenderOutcome::Rendered {
                        output,
                        may_produce_base64,
                        may_be_envelope,
                    } => Ok(fast_bytes_to_dynamic(
                        output,
                        &self.headers,
                        self.structured_response,
                        may_produce_base64,
                        may_be_envelope,
                    )),
                    crate::template::fast::FastRenderOutcome::FallbackToTera {
                        may_produce_base64,
                        may_be_envelope,
                    } => {
                        let mut context = RequestContext::from_request_selective(
                            method,
                            uri,
                            query,
                            headers,
                            body,
                            self.context_uses_headers,
                            self.context_uses_body,
                        );
                        context.captures = captures;
                        context.vars = vars.cloned();
                        render_to_dynamic(
                            source,
                            *hash,
                            &context,
                            None,
                            &self.headers,
                            self.structured_response,
                            may_produce_base64,
                            may_be_envelope,
                        )
                    }
                }
            }
            BodySource::Inline(cached_bytes) => {
                Ok(DynamicResponse::body_only(cached_bytes.clone()))
            }
            BodySource::FileCached(file) => {
                let asked = crate::files::Asked {
                    status: self.status,
                    named: &self.headers,
                    method,
                    path: uri,
                    headers,
                    captures: &captures,
                };
                let answer = crate::files::answer_from_memory(file, asked);
                let body = match answer.content {
                    crate::files::Content::Memory(bytes) => bytes,
                    crate::files::Content::Disk { .. } => {
                        return Err(crate::mp_err!("NEEDS_ASYNC"));
                    }
                };
                Ok(DynamicResponse {
                    status: Some(answer.status),
                    headers: Some(answer.headers),
                    body,
                    ..DynamicResponse::default()
                })
            }
        }
    }

    fn can_generate_sync(&self) -> bool {
        self.delay.is_none()
            && !matches!(&self.body, BodySource::File(_) | BodySource::Folder(_))
            && !self.body.is_handler()
    }
}
