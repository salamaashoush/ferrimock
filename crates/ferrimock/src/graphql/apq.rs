//! Automatic Persisted Queries (APQ) cache and protocol resolution.
//!
//! Implements the Apollo APQ v1 protocol:
//! - Hash-only request whose SHA-256 hash is absent from the store yields
//!   [`ApqError::NotFound`] (`PERSISTED_QUERY_NOT_FOUND`).
//! - Request carrying both `query` and `extensions.persistedQuery.sha256Hash`
//!   verifies the SHA-256 digest (yielding [`ApqError::HashMismatch`] on
//!   mismatch), registers `hash -> query`, and returns the query.
//! - Subsequent hash-only requests resolve the cached query string directly.

use dashmap::DashMap;
use sha2::{Digest, Sha256};

/// Default maximum number of persisted queries retained per registry.
const DEFAULT_MAX_ENTRIES: usize = 10_000;

/// Parsed `extensions.persistedQuery` payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedQueryExtension {
    /// APQ protocol version (only `1` is supported).
    pub version: u64,
    /// Hex-encoded SHA-256 hash of the GraphQL document.
    pub sha256_hash: String,
}

/// Errors produced during Automatic Persisted Query resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApqError {
    /// Hash-only request missed the APQ cache; client should retry with the full query.
    NotFound,
    /// Client requested an unsupported APQ protocol version.
    NotSupported,
    /// Supplied `query` text did not hash to the supplied `sha256Hash`.
    HashMismatch,
}

impl ApqError {
    /// Standard GraphQL `extensions.code` string.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::NotFound => "PERSISTED_QUERY_NOT_FOUND",
            Self::NotSupported => "PERSISTED_QUERY_NOT_SUPPORTED",
            Self::HashMismatch => "PERSISTED_QUERY_HASH_MISMATCH",
        }
    }

    /// Standard GraphQL error message.
    #[must_use]
    pub const fn message(&self) -> &'static str {
        match self {
            Self::NotFound => "PersistedQueryNotFound",
            Self::NotSupported => "PersistedQueryNotSupported",
            Self::HashMismatch => "provided sha does not match query",
        }
    }

    /// Render a single GraphQL error object (`{ message, extensions: { code } }`).
    #[must_use]
    pub fn to_error_object(&self) -> serde_json::Value {
        serde_json::json!({
            "message": self.message(),
            "extensions": {
                "code": self.code()
            }
        })
    }

    /// Render a full GraphQL error envelope (`{ errors: [...] }`).
    #[must_use]
    pub fn to_graphql_error_json(&self) -> serde_json::Value {
        serde_json::json!({
            "errors": [self.to_error_object()]
        })
    }
}

impl std::fmt::Display for ApqError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for ApqError {}

/// Concurrent in-memory Automatic Persisted Queries store (`sha256_hex -> query`).
#[derive(Debug)]
pub struct ApqStore {
    entries: DashMap<String, String>,
    max_entries: usize,
}

impl Default for ApqStore {
    fn default() -> Self {
        Self::new()
    }
}

impl ApqStore {
    /// Create a new APQ store with the default capacity limit.
    #[must_use]
    pub fn new() -> Self {
        Self::with_max_entries(DEFAULT_MAX_ENTRIES)
    }

    /// Create a new APQ store bounded to `max_entries` cached queries.
    #[must_use]
    pub fn with_max_entries(max_entries: usize) -> Self {
        Self {
            entries: DashMap::new(),
            max_entries,
        }
    }

    /// Compute the lowercase hex SHA-256 digest of a GraphQL query string.
    #[must_use]
    pub fn sha256_hex(query: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(query.as_bytes());
        hasher
            .finalize()
            .iter()
            .fold(String::with_capacity(64), |mut acc, byte| {
                use std::fmt::Write;
                let _ = write!(acc, "{byte:02x}");
                acc
            })
    }

    /// Look up a cached query by SHA-256 hash (case-insensitive hex).
    #[must_use]
    pub fn get(&self, sha256_hash: &str) -> Option<String> {
        let key = sha256_hash.to_ascii_lowercase();
        self.entries.get(&key).map(|entry| entry.value().clone())
    }

    /// Insert a `sha256_hash -> query` mapping into the store.
    pub fn insert(&self, sha256_hash: &str, query: String) {
        let key = sha256_hash.to_ascii_lowercase();
        if self.entries.len() >= self.max_entries && !self.entries.contains_key(&key) {
            let evict_key = self.entries.iter().next().map(|e| e.key().clone());
            if let Some(evict_key) = evict_key {
                self.entries.remove(&evict_key);
            }
        }
        self.entries.insert(key, query);
    }

    /// Remove all cached queries.
    pub fn clear(&self) {
        self.entries.clear();
    }

    /// Number of cached persisted queries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the store holds no persisted queries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Extract `extensions.persistedQuery` from a GraphQL `extensions` JSON value.
    #[must_use]
    pub fn extract_extension(
        extensions: Option<&serde_json::Value>,
    ) -> Option<PersistedQueryExtension> {
        let pq = extensions?.get("persistedQuery")?.as_object()?;
        let version = pq.get("version").and_then(serde_json::Value::as_u64)?;
        let sha256_hash = pq
            .get("sha256Hash")
            .and_then(serde_json::Value::as_str)?
            .to_string();
        if sha256_hash.is_empty() {
            return None;
        }
        Some(PersistedQueryExtension {
            version,
            sha256_hash,
        })
    }

    /// Resolve a GraphQL request's optional `query` and `extensions` against this store.
    ///
    /// - Non-APQ requests return `Ok(query.map(ToString::to_string))`.
    /// - APQ hash+query requests validate the hash, register it, and return `Ok(Some(query))`.
    /// - APQ hash-only requests return `Ok(Some(cached))` on hit or `Err(ApqError::NotFound)` on miss.
    pub fn resolve(
        &self,
        query: Option<&str>,
        extensions: Option<&serde_json::Value>,
    ) -> Result<Option<String>, ApqError> {
        let Some(ext) = Self::extract_extension(extensions) else {
            return Ok(query.map(ToString::to_string));
        };

        if ext.version != 1 {
            return Err(ApqError::NotSupported);
        }

        let normalized_hash = ext.sha256_hash.to_ascii_lowercase();
        match query.filter(|q| !q.is_empty()) {
            Some(q) => {
                let actual_hash = Self::sha256_hex(q);
                if actual_hash != normalized_hash {
                    return Err(ApqError::HashMismatch);
                }
                self.insert(&normalized_hash, q.to_string());
                Ok(Some(q.to_string()))
            }
            None => self.get(&normalized_hash).map(Some).ok_or(ApqError::NotFound),
        }
    }

    /// Convenience wrapper that resolves a JSON GraphQL request object (`{ query?, extensions? }`).
    pub fn resolve_json_request(
        &self,
        request: &serde_json::Value,
    ) -> Result<Option<String>, ApqError> {
        let query = request.get("query").and_then(serde_json::Value::as_str);
        let extensions = request.get("extensions");
        self.resolve(query, extensions)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn apq_full_lifecycle() {
        let store = ApqStore::new();
        let query = "query GetUser { user { id name } }";
        let hash = ApqStore::sha256_hex(query);

        let ext = serde_json::json!({
            "persistedQuery": {
                "version": 1,
                "sha256Hash": hash,
            }
        });

        // 1. Hash-only miss -> NotFound
        assert_eq!(store.resolve(None, Some(&ext)), Err(ApqError::NotFound));

        // 2. Hash + query -> registers and returns query
        assert_eq!(
            store.resolve(Some(query), Some(&ext)),
            Ok(Some(query.to_string()))
        );
        assert_eq!(store.len(), 1);

        // 3. Subsequent hash-only -> cache hit
        assert_eq!(
            store.resolve(None, Some(&ext)),
            Ok(Some(query.to_string()))
        );

        // 4. Wrong hash -> HashMismatch
        let bad_ext = serde_json::json!({
            "persistedQuery": {
                "version": 1,
                "sha256Hash": "0000000000000000000000000000000000000000000000000000000000000000",
            }
        });
        assert_eq!(
            store.resolve(Some(query), Some(&bad_ext)),
            Err(ApqError::HashMismatch)
        );
    }

    #[test]
    fn unsupported_version_rejected() {
        let store = ApqStore::new();
        let ext = serde_json::json!({
            "persistedQuery": {
                "version": 2,
                "sha256Hash": "abc",
            }
        });
        assert_eq!(
            store.resolve(None, Some(&ext)),
            Err(ApqError::NotSupported)
        );
    }
}
