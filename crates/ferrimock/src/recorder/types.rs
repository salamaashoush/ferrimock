//! Types for recording HTTP interactions

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// A single Server-Sent Event captured from a `text/event-stream` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedSseEvent {
    /// Event name (`event:` field), if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    /// Event identifier (`id:` field), if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Reconnection time (`retry:` field in milliseconds), if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<u32>,
    /// Event payload (`data:` lines joined with `\n`).
    pub data: String,
    /// Elapsed milliseconds since stream start or previous event.
    #[serde(default)]
    pub delay_ms: u64,
}

/// Format captured SSE events into standard WHATWG `text/event-stream` wire text.
#[must_use]
pub fn format_sse_events(events: &[RecordedSseEvent]) -> String {
    let mut out = String::new();
    for ev in events {
        if let Some(ref event) = ev.event {
            out.push_str("event: ");
            out.push_str(event);
            out.push('\n');
        }
        if let Some(ref id) = ev.id {
            out.push_str("id: ");
            out.push_str(id);
            out.push('\n');
        }
        if let Some(retry) = ev.retry {
            out.push_str("retry: ");
            out.push_str(&retry.to_string());
            out.push('\n');
        }
        let pure_retry =
            ev.retry.is_some() && ev.data.is_empty() && ev.id.is_none() && ev.event.is_none();
        if !pure_retry {
            for line in ev.data.split("\r\n").flat_map(|s| s.split(['\r', '\n'])) {
                out.push_str("data: ");
                out.push_str(line);
                out.push('\n');
            }
        }
        out.push('\n');
    }
    out
}

/// Recorded HTTP interaction (request + response)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordedInteraction {
    /// Unique ID for this interaction
    pub id: String,
    /// Timestamp when recorded
    #[serde(serialize_with = "crate::rfc3339::serialize")]
    pub timestamp: jiff::Timestamp,
    /// Recorded request
    pub request: RecordedRequest,
    /// Recorded response
    pub response: RecordedResponse,
    /// Duration of the interaction
    #[serde(with = "duration_serde")]
    pub duration: Duration,
    /// Captured SSE events when the response was `text/event-stream`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sse_events: Option<Vec<RecordedSseEvent>>,
}

/// Recorded HTTP request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordedRequest {
    /// HTTP method
    pub method: String,
    /// Whom it was sent to, such as `https://api.example.com`, where that is known
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// Request URI/path
    pub uri: String,
    /// Query string
    pub query: Option<String>,
    /// Request headers
    pub headers: Vec<(String, String)>,
    /// Request body (if any)
    pub body: Option<String>,
    /// Whether the body is base64, because it is no text
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub base64: bool,
}

impl RecordedRequest {
    /// The URL that was asked for: a whole one if it is known whom it was sent to.
    #[must_use]
    pub fn url(&self) -> String {
        let origin = self.origin.as_deref().unwrap_or_default();
        match &self.query {
            Some(query) => format!("{origin}{}?{query}", self.uri),
            None => format!("{origin}{}", self.uri),
        }
    }
}

/// Recorded HTTP response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordedResponse {
    /// HTTP status code
    pub status: u16,
    /// Response headers
    pub headers: Vec<(String, String)>,
    /// Response body
    pub body: String,
    /// Whether the body is base64, because it is no text
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub base64: bool,
}

impl RecordedResponse {
    /// The first value of a header.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        let known = self
            .headers
            .iter()
            .find(|(known, _)| known.eq_ignore_ascii_case(name));
        known.map(|(_, value)| value.as_str())
    }

    /// The body as it was sent.
    #[must_use]
    pub fn bytes(&self) -> Vec<u8> {
        if self.base64 {
            let decoded = base64::engine::general_purpose::STANDARD.decode(&self.body);
            if let Ok(bytes) = decoded {
                return bytes;
            }
        }
        self.body.clone().into_bytes()
    }
}

/// Bytes as the text they are, or as base64 with a word that they are that.
pub fn as_text(bytes: &[u8]) -> (String, bool) {
    match std::str::from_utf8(bytes) {
        Ok(text) => (text.to_owned(), false),
        Err(_) => (
            base64::engine::general_purpose::STANDARD.encode(bytes),
            true,
        ),
    }
}

/// Recording session
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingSession {
    /// Session ID
    pub id: String,
    /// Session name
    pub name: String,
    /// Creation timestamp
    #[serde(serialize_with = "crate::rfc3339::serialize")]
    pub created_at: jiff::Timestamp,
    /// All recorded interactions
    pub interactions: Vec<RecordedInteraction>,
}

// Custom serialization for Duration
pub mod duration_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::time::Duration;

    pub fn serialize<S>(duration: &Duration, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        duration.as_millis().serialize(serializer)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Duration, D::Error>
    where
        D: Deserializer<'de>,
    {
        let millis = u64::deserialize(deserializer)?;
        Ok(Duration::from_millis(millis))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_chrono_wrote_reads_back_and_writes_the_same_text() -> serde_json::Result<()> {
        let written = r#"{"id":"s1","name":"acme","created_at":"2024-03-17T05:00:00Z","interactions":[{"id":"i1","timestamp":"2024-03-17T05:00:01.120Z","request":{"method":"GET","uri":"/v1/items","query":null,"headers":[],"body":null},"response":{"status":200,"headers":[],"body":"{}"},"duration":12},{"id":"i2","timestamp":"2024-03-17T05:00:02.123456Z","request":{"method":"GET","uri":"/v1/items","query":null,"headers":[],"body":null},"response":{"status":200,"headers":[],"body":"{}"},"duration":3}]}"#;

        let session: RecordingSession = serde_json::from_str(written)?;

        assert_eq!(session.created_at.as_second(), 1_710_651_600);
        assert_eq!(serde_json::to_string(&session)?, written);
        Ok(())
    }

    #[test]
    fn a_timestamp_written_with_an_offset_reads_as_the_same_instant() -> serde_json::Result<()> {
        let written = r#"{"id":"s1","name":"acme","created_at":"2024-03-17T14:00:00+09:00","interactions":[]}"#;

        let session: RecordingSession = serde_json::from_str(written)?;

        assert_eq!(
            serde_json::to_string(&session)?,
            r#"{"id":"s1","name":"acme","created_at":"2024-03-17T05:00:00Z","interactions":[]}"#
        );
        Ok(())
    }
}
