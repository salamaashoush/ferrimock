use std::path::PathBuf;
use std::sync::Arc;

use ferrimock::engine::{MatchReport, MockMatcher, MockRegistry, ResponseGeneratorExt};
use ferrimock::types::{MockDefinition, RequestContext};
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};

use crate::load_path;

/// A request, to see which mock answers it.
#[derive(Debug, Clone, Default)]
pub struct Probe {
    /// A mock file or directory. Defaults to [`mocks_dir`](crate::mocks_dir).
    pub mocks: Option<PathBuf>,
    pub method: String,
    /// With the query, unless that is in `query`.
    pub path: String,
    pub query: Option<String>,
    /// Each as `Name: Value`.
    pub headers: Vec<String>,
    /// Text, or `@path` to read a file.
    pub body: Option<String>,
    /// Make the response too.
    pub render: bool,
    /// Say of every mock what it failed on.
    pub explain: bool,
}

/// What came of a [`Probe`].
#[derive(Debug, Clone)]
pub struct Probed {
    pub method: Method,
    /// The mock that answers, if one does.
    pub mock: Option<Arc<MockDefinition>>,
    /// What the pattern took from the URL, decoded.
    pub captures: Vec<(String, String)>,
    pub report: Option<MatchReport>,
    /// The response, or why it does not render.
    pub response: Option<Result<Rendered, String>>,
}

/// The response of a mock.
#[derive(Debug, Clone)]
pub struct Rendered {
    pub status: StatusCode,
    /// Those that the mock declares.
    pub headers: Vec<(String, String)>,
    /// Those that rendering it set, if it did.
    pub rendered_headers: Option<Vec<(String, String)>>,
    pub body: Vec<u8>,
}

/// Find the mock that answers a request.
///
/// # Errors
/// When the request makes no sense, or the mocks do not load.
pub async fn probe(probe: &Probe) -> anyhow::Result<Probed> {
    let (path, query) = match (&probe.query, probe.path.split_once('?')) {
        (None, Some((path, query))) => (path, Some(query)),
        (query, _) => (probe.path.as_str(), query.as_deref()),
    };
    let headers = parse_headers(&probe.headers)?;
    let body = read_body(probe.body.as_deref())?;
    let body = body.as_deref();
    let method = probe
        .method
        .to_uppercase()
        .parse::<Method>()
        .map_err(|_| anyhow::anyhow!("Invalid HTTP method: {}", probe.method))?;
    let registry = MockRegistry::new();
    let mocks = probe
        .mocks
        .clone()
        .unwrap_or_else(|| crate::mocks_dir().into());
    load_path(&registry, &mocks)
        .await
        .map_err(|e| anyhow::anyhow!("Failed to load mocks: {e}"))?;

    let matcher = MockMatcher::new(registry);
    let report = probe
        .explain
        .then(|| matcher.explain(&method, path, query, &headers, body));
    let Some(matched) = matcher.find_match(&method, path, query, &headers, body) else {
        return Ok(Probed {
            method,
            mock: None,
            captures: Vec::new(),
            report,
            response: None,
        });
    };
    let mock = Arc::clone(&matched.mock);
    let mut request = RequestContext::new();
    request.captures.clone_from(&matched.captures);
    let captures = request.decoded_captures().into_iter().collect();
    let response = if probe.render {
        let made = mock
            .response
            .generate_dynamic(
                method.as_str(),
                path,
                query,
                &headers,
                body,
                matched.captures.clone(),
                mock.vars.as_ref(),
            )
            .await;
        let listed = |(name, value): (&String, &String)| (name.clone(), value.clone());
        Some(match made {
            Ok(made) => Ok(Rendered {
                status: made.status.unwrap_or(mock.response.status),
                headers: mock.response.headers.iter().map(listed).collect(),
                rendered_headers: made
                    .headers
                    .as_ref()
                    .map(|headers| headers.iter().map(listed).collect()),
                body: made.body.to_vec(),
            }),
            Err(error) => Err(error.to_string()),
        })
    } else {
        None
    };
    Ok(Probed {
        method,
        mock: Some(mock),
        captures,
        report,
        response,
    })
}

/// `Name: Value`, as curl takes them.
fn parse_headers(headers: &[String]) -> anyhow::Result<HeaderMap> {
    let mut map = HeaderMap::new();
    for header in headers {
        let (name, value) = header
            .split_once(':')
            .ok_or_else(|| anyhow::anyhow!("{header:?} is no header: write `Name: Value`"))?;
        map.append(
            HeaderName::try_from(name.trim())?,
            HeaderValue::from_str(value.trim())?,
        );
    }
    Ok(map)
}

/// A body, or the content of `@FILE`.
fn read_body(body: Option<&str>) -> anyhow::Result<Option<Vec<u8>>> {
    let Some(body) = body else {
        return Ok(None);
    };
    let Some(file) = body.strip_prefix('@') else {
        return Ok(Some(body.as_bytes().to_vec()));
    };
    std::fs::read(file)
        .map(Some)
        .map_err(|e| anyhow::anyhow!("could not read {file}: {e}"))
}
