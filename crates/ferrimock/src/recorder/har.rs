//! HAR format conversion utilities

use super::types::{
    RecordedInteraction, RecordedRequest, RecordedResponse, RecordedSseEvent, format_sse_events,
};
use har::v1_2;

/// Convert RecordedInteraction to HAR Entry
pub fn to_har_entry(interaction: &RecordedInteraction) -> v1_2::Entries {
    // Build request URL (combine uri + query)
    let url = interaction.request.url();

    // Convert headers to HAR format
    let request_headers: Vec<v1_2::Headers> = interaction
        .request
        .headers
        .iter()
        .map(|(name, value): &(String, String)| v1_2::Headers {
            name: name.clone(),
            value: value.clone(),
            comment: None,
        })
        .collect();

    let response_headers: Vec<v1_2::Headers> = interaction
        .response
        .headers
        .iter()
        .map(|(name, value): &(String, String)| v1_2::Headers {
            name: name.clone(),
            value: value.clone(),
            comment: None,
        })
        .collect();

    // Parse query string into HAR format
    let query_string: Vec<v1_2::QueryString> =
        interaction.request.query.as_ref().map_or_default(|q| {
            q.split('&')
                .filter_map(|pair| {
                    let mut parts = pair.splitn(2, '=');
                    let name = parts.next()?;
                    let value = parts.next().unwrap_or("");
                    Some(v1_2::QueryString {
                        name: name.to_string(),
                        value: value.to_string(),
                        comment: None,
                    })
                })
                .collect()
        });

    // Calculate body sizes
    let request_body_size = interaction
        .request
        .body
        .as_ref()
        .map_or(0, |b| i64::try_from(b.len()).unwrap_or(i64::MAX));

    // Detect content type from response headers (or text/event-stream for SSE)
    let mime_type = interaction
        .response
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map_or_else(
            || {
                if interaction.sse_events.is_some() {
                    "text/event-stream".to_string()
                } else {
                    "application/json".to_string()
                }
            },
            |(_, v)| v.clone(),
        );

    // For SSE interactions with empty raw body, synthesize the standard SSE wire text
    let effective_body = if interaction.response.body.is_empty()
        && let Some(ref events) = interaction.sse_events
    {
        format_sse_events(events)
    } else {
        interaction.response.body.clone()
    };

    let response_body_size = if interaction.response.base64 {
        interaction.response.bytes().len()
    } else {
        effective_body.len()
    };
    let response_body_size = i64::try_from(response_body_size).unwrap_or(i64::MAX);

    let encoding = interaction.response.base64.then(|| "base64".to_string());
    let request_type = interaction
        .request
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map_or("application/octet-stream", |(_, value)| value.as_str());

    v1_2::Entries {
        pageref: None,
        started_date_time: crate::rfc3339::with_utc_offset(interaction.timestamp),
        time: interaction.duration.as_secs_f64() * 1000.0,
        request: v1_2::Request {
            method: interaction.request.method.clone(),
            url,
            http_version: "HTTP/1.1".to_string(),
            cookies: vec![],
            headers: request_headers,
            query_string,
            post_data: interaction
                .request
                .body
                .as_ref()
                .map(|body| v1_2::PostData {
                    mime_type: request_type.to_string(),
                    params: None,
                    text: Some(body.clone()),
                    // The format has a word for this in an answer only.
                    comment: interaction.request.base64.then(|| "base64".to_string()),
                }),
            headers_size: -1,
            body_size: request_body_size,
            comment: None,
        },
        response: v1_2::Response {
            status: i64::from(interaction.response.status),
            status_text: status_code_to_text(interaction.response.status),
            http_version: "HTTP/1.1".to_string(),
            cookies: vec![],
            headers: response_headers,
            content: v1_2::Content {
                size: response_body_size,
                compression: None,
                mime_type: Some(mime_type),
                text: Some(effective_body),
                encoding,
                comment: None,
            },
            redirect_url: Some(String::new()),
            headers_size: -1,
            body_size: response_body_size,
            comment: None,
        },
        cache: v1_2::Cache {
            before_request: None,
            after_request: None,
        },
        timings: v1_2::Timings {
            blocked: None,
            dns: None,
            connect: None,
            send: 0.0,
            wait: interaction.duration.as_secs_f64() * 1000.0,
            receive: 0.0,
            ssl: None,
            comment: None,
        },
        server_ip_address: None,
        connection: None,
        comment: None,
    }
}

/// Convert a [`RecordedInteraction`] to a HAR 1.2 entry JSON value,
/// attaching `_sseEvents` when the interaction captured SSE events.
pub fn to_har_entry_json(interaction: &RecordedInteraction) -> crate::Result<serde_json::Value> {
    let entry = to_har_entry(interaction);
    let mut value = serde_json::to_value(&entry)?;
    if let Some(ref events) = interaction.sse_events
        && !events.is_empty()
        && let Some(obj) = value.as_object_mut()
    {
        obj.insert("_sseEvents".to_string(), serde_json::to_value(events)?);
    }
    Ok(value)
}

/// Convert a HAR entry back into a recorded interaction.
///
/// HAR is the only recording format that keeps the request alongside the
/// response, which makes it the only one a replay can be checked against. The
/// entry index stands in for the interaction id, since HAR carries none.
pub fn from_har_entry(index: usize, entry: &v1_2::Entries) -> RecordedInteraction {
    let (origin, line) = origin_of(&entry.request.url);
    let (uri, query) = match line.split_once('?') {
        Some((uri, query)) => (uri.to_string(), Some(query.to_string())),
        None => (line.to_string(), None),
    };

    let request_headers = entry
        .request
        .headers
        .iter()
        .map(|header| (header.name.clone(), header.value.clone()))
        .collect();

    let mut response_headers: Vec<(String, String)> = entry
        .response
        .headers
        .iter()
        .map(|header| (header.name.clone(), header.value.clone()))
        .collect();
    // Some tools write the type of a body only beside the body.
    if let Some(kind) = &entry.response.content.mime_type
        && !kind.is_empty()
        && !response_headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
    {
        response_headers.push(("content-type".to_string(), kind.clone()));
    }

    let timestamp = entry
        .started_date_time
        .parse::<jiff::Timestamp>()
        .unwrap_or_else(|_| jiff::Timestamp::now());

    let duration = if entry.time.is_finite() && entry.time > 0.0 {
        std::time::Duration::from_secs_f64(entry.time / 1000.0)
    } else {
        std::time::Duration::ZERO
    };

    let (response_body, is_base64) = content_text(&entry.response.content);
    let is_sse = entry
        .response
        .content
        .mime_type
        .as_deref()
        .is_some_and(|m| {
            m.trim_start()
                .to_ascii_lowercase()
                .starts_with("text/event-stream")
        })
        || entry.response.headers.iter().any(|h| {
            h.name.eq_ignore_ascii_case("content-type")
                && h.value
                    .trim_start()
                    .to_ascii_lowercase()
                    .starts_with("text/event-stream")
        });
    let sse_events = if is_sse && !response_body.is_empty() {
        let mut parser = crate::streaming::SseFrameParser::default();
        let frames = parser.push(&response_body);
        if frames.is_empty() {
            None
        } else {
            Some(
                frames
                    .into_iter()
                    .map(|msg| RecordedSseEvent {
                        event: msg.event,
                        id: msg.id,
                        retry: msg.retry,
                        data: msg.data,
                        delay_ms: 0,
                    })
                    .collect(),
            )
        }
    } else {
        None
    };

    RecordedInteraction {
        id: format!("har-{}", index + 1),
        timestamp,
        request: RecordedRequest {
            method: entry.request.method.clone(),
            origin,
            uri,
            query,
            headers: request_headers,
            body: entry
                .request
                .post_data
                .as_ref()
                .and_then(|post| post.text.clone()),
            base64: entry
                .request
                .post_data
                .as_ref()
                .is_some_and(|post| post.comment.as_deref() == Some("base64")),
        },
        response: RecordedResponse {
            status: u16::try_from(entry.response.status).unwrap_or(0),
            headers: response_headers,
            body: response_body,
            base64: is_base64,
        },
        duration,
        sse_events,
    }
}

/// `https://api.example.com` and `/users?page=2` of one URL, or no origin where the URL is
/// only the path.
fn origin_of(url: &str) -> (Option<String>, &str) {
    let Some(host) = url.find("://").map(|scheme| scheme + 3) else {
        return (None, url);
    };
    let path = url.get(host..).and_then(|rest| rest.find(['/', '?']));
    let (origin, line) = path.map_or((url, "/"), |path| url.split_at(host + path));
    (Some(origin.to_string()), line)
}

/// The body of an answer as text, and whether that is base64. A browser writes some texts
/// as base64 as well, which are read as what they are.
pub fn content_text(content: &v1_2::Content) -> (String, bool) {
    use base64::Engine as _;
    let text = content.text.clone().unwrap_or_default();
    if content.encoding.as_deref() != Some("base64") {
        return (text, false);
    }
    match base64::engine::general_purpose::STANDARD.decode(text.trim()) {
        Ok(bytes) => super::types::as_text(&bytes),
        Err(_) => (text, false),
    }
}

/// Convert HTTP status code to status text
fn status_code_to_text(code: u16) -> String {
    match code {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Unknown",
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(started_date_time: &str) -> serde_json::Result<v1_2::Entries> {
        serde_json::from_value(serde_json::json!({
            "startedDateTime": started_date_time,
            "time": 12.0,
            "request": {
                "method": "GET",
                "url": "https://api.example.com/v1/items",
                "httpVersion": "HTTP/1.1",
                "cookies": [],
                "headers": [],
                "queryString": [],
                "headersSize": -1,
                "bodySize": 0
            },
            "response": {
                "status": 200,
                "statusText": "OK",
                "httpVersion": "HTTP/1.1",
                "cookies": [],
                "headers": [],
                "content": { "size": 2, "mimeType": "application/json", "text": "{}" },
                "redirectURL": "",
                "headersSize": -1,
                "bodySize": 2
            },
            "cache": {},
            "timings": { "send": 0.0, "wait": 12.0, "receive": 0.0 }
        }))
    }

    #[test]
    fn a_started_date_time_survives_a_round_trip_unchanged() -> serde_json::Result<()> {
        for written in [
            "2024-03-17T05:00:00+00:00",
            "2024-03-17T05:00:00.120+00:00",
            "2024-03-17T05:00:00.123456+00:00",
            "2024-03-17T05:00:00.123456789+00:00",
        ] {
            let interaction = from_har_entry(0, &entry(written)?);
            assert_eq!(to_har_entry(&interaction).started_date_time, written);
        }
        Ok(())
    }

    #[test]
    fn a_started_date_time_in_another_zone_is_written_back_in_utc() -> serde_json::Result<()> {
        for written in ["2024-03-17T05:00:00Z", "2024-03-17T10:30:00+05:30"] {
            let interaction = from_har_entry(0, &entry(written)?);
            assert_eq!(
                to_har_entry(&interaction).started_date_time,
                "2024-03-17T05:00:00+00:00"
            );
        }
        Ok(())
    }
}
