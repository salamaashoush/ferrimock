//! What every request handler shares.

use parking_lot::RwLock;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::ca::MitmCa;
use super::client::UpstreamClient;
use super::config::{HostMatch, MitmPolicy, ProxyConfig, VcrMode};
use crate::engine::MockMatcher;
use crate::recorder::{MockRecorder, RecordingFormat};

/// Shared, immutable-per-request proxy state.
pub struct ProxyState {
    /// Listener, routes, limits.
    pub config: ProxyConfig,
    /// The mock engine, absent when the proxy runs as a plain gateway.
    pub matcher: Option<MockMatcher>,
    /// The pooled upstream client.
    pub client: UpstreamClient,
    /// Local MITM CA for forward-proxy HTTPS `CONNECT` decryption, initialized
    /// when `config.forward.enabled && config.forward.mitm != MitmPolicy::Off`.
    mitm_ca: Option<Arc<MitmCa>>,
    /// Compiled bypass host matchers from `config.forward.bypass_hosts`.
    bypass_matchers: Vec<HostMatch>,
    /// Monotonic counter for hot-inserted VCR (`record-new`) mock IDs.
    vcr_counter: AtomicU64,
    /// The recorder, when one is running.
    ///
    /// A `parking_lot` lock rather than an async one: this is read on every
    /// forwarded request and the guard never crosses an await, so an async
    /// lock would buy nothing and cost a scheduler interaction per request.
    recorder: RwLock<Option<Arc<MockRecorder>>>,
}

impl ProxyState {
    /// Assemble the state a running proxy needs.
    ///
    /// # Errors
    /// Fails when the upstream client or MITM CA cannot be initialized.
    pub fn new(config: ProxyConfig, matcher: Option<MockMatcher>) -> crate::Result<Self> {
        let client = UpstreamClient::new(&config.upstream)?;
        let mitm_ca = if config.forward.enabled && config.forward.mitm != MitmPolicy::Off {
            let ca = match config.forward.ca_dir.as_deref() {
                Some(dir) => MitmCa::load_or_generate(dir)?,
                None => MitmCa::ephemeral()?,
            };
            Some(Arc::new(ca))
        } else {
            None
        };
        let bypass_matchers = config
            .forward
            .bypass_hosts
            .iter()
            .map(|raw| HostMatch::parse(raw))
            .collect();

        Ok(Self {
            config,
            matcher,
            client,
            mitm_ca,
            bypass_matchers,
            vcr_counter: AtomicU64::new(0),
            recorder: RwLock::new(None),
        })
    }

    /// Whether a request should be offered to the matcher at all.
    ///
    /// Both halves matter: `mocks_enabled` is the operator's switch and
    /// `is_enabled` is the registry's own, which the management API toggles.
    pub fn mocks_enabled(&self) -> bool {
        self.config.mocks_enabled
            && self
                .matcher
                .as_ref()
                .is_some_and(|matcher| matcher.registry().is_enabled())
    }

    /// Whether this request should check mocks before forwarding upstream.
    ///
    /// Returns `false` in [`VcrMode::RecordAll`], which intentionally bypasses
    /// mocks and re-records every interaction against upstream.
    pub fn should_replay_mocks(&self) -> bool {
        self.mocks_enabled() && self.config.vcr != VcrMode::RecordAll
    }

    /// The local MITM CA, present when forward proxy MITM is enabled.
    pub fn mitm_ca(&self) -> Option<&Arc<MitmCa>> {
        self.mitm_ca.as_ref()
    }

    /// Whether `host` is explicitly listed in `forward.bypass_hosts` and must
    /// never be MITM-decrypted.
    pub fn is_mitm_bypassed(&self, host: &str) -> bool {
        self.bypass_matchers.iter().any(|m| m.matches(host))
    }

    /// Allocate a unique mock ID for a VCR `record-new` hot-cached entry.
    pub fn next_vcr_mock_id(&self) -> String {
        let seq = self.vcr_counter.fetch_add(1, Ordering::Relaxed) + 1;
        format!("vcr-recorded-{seq}")
    }

    /// The running recorder, if any.
    pub fn recorder(&self) -> Option<Arc<MockRecorder>> {
        self.recorder.read().clone()
    }

    /// Begin recording forwarded traffic into `storage_dir`.
    ///
    /// Only traffic that reaches an upstream is recorded. A mocked response is
    /// not an observation of anything, and recording one would feed the
    /// consolidator its own output.
    ///
    /// # Errors
    /// Fails when a recording is already running, or the session file cannot
    /// be created.
    pub async fn start_recording(
        &self,
        storage_dir: impl Into<PathBuf>,
        session_name: Option<String>,
        format: RecordingFormat,
    ) -> crate::Result<String> {
        if self.recorder.read().is_some() {
            return Err(crate::mp_err!("recording is already in progress"));
        }

        let session = session_name.unwrap_or_else(self::session_name);

        self.record_with(MockRecorder::with_format(
            &session,
            storage_dir.into(),
            format,
        ))
        .await?;
        Ok(session)
    }

    /// Record forwarded traffic with a recorder of the caller's, such as one that adds to a
    /// cassette.
    ///
    /// # Errors
    /// As [`Self::start_recording`].
    pub async fn record_with(&self, recorder: MockRecorder) -> crate::Result<()> {
        if self.recorder.read().is_some() {
            return Err(crate::mp_err!("recording is already in progress"));
        }
        // The file is created before the lock is taken, so a failure leaves
        // the proxy in the state it was already in.
        recorder.init_file().await?;
        *self.recorder.write() = Some(Arc::new(recorder));
        Ok(())
    }

    /// Stop recording and finalize the session file.
    ///
    /// # Errors
    /// Fails when no recording is running, or the session file cannot be
    /// finalized.
    pub async fn stop_recording(&self) -> crate::Result<Option<PathBuf>> {
        let recorder = self.recorder.write().take();
        let Some(recorder) = recorder else {
            return Err(crate::mp_err!("no recording is in progress"));
        };

        recorder.finalize_file().await?;
        Ok(recorder.get_file_path().await)
    }
}

/// What a recording is called that was given no name.
pub(super) fn session_name() -> String {
    jiff::Timestamp::now()
        .strftime("recording-%Y%m%d-%H%M%S")
        .to_string()
}

impl std::fmt::Debug for ProxyState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyState")
            .field("routes", &self.config.routes.len())
            .field("mocks_enabled", &self.mocks_enabled())
            .field("forward_enabled", &self.config.forward.enabled)
            .field("mitm", &self.config.forward.mitm)
            .field("vcr", &self.config.vcr)
            .field("recording", &self.recorder.read().is_some())
            .finish_non_exhaustive()
    }
}
