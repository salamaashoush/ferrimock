//! Deterministic, wait-free seeded chaos & fault-injection engine.
//!
//! Each hit on a mock with an active [`ChaosProfile`] draws a fresh per-hit
//! [`SplitMix64`] stream keyed by `(seed, mock_id, hit_seq)`, where `hit_seq`
//! comes from a per-mock [`std::sync::atomic::AtomicU64`] counter on
//! [`crate::engine::MockRegistry`]. Because no mutex or shared RNG state is
//! needed, evaluation is wait-free and resetting counters replays the exact
//! same sequence of latencies, fault choices, status codes, and byte
//! corruptions bit-for-bit.

pub use crate::types::{
    CHAOS_HEADER, ChaosProfile, CorruptMode, FaultKind, FaultRule, LatencyModel,
};
use bytes::Bytes;
use http::header::{HeaderName, HeaderValue};
use http::{HeaderMap, StatusCode};
use rustc_hash::FxHashMap;
use std::time::Duration;

/// Fast, deterministic 64-bit PRNG (Steele, Lea, Flood 2014).
///
/// Zero heap allocation, constant-time step, passes BigCrush, and produces
/// identical output on every platform and Rust toolchain version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    /// Initialize a `SplitMix64` stream from a 64-bit seed.
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    /// Advance state and return the next 64-bit pseudo-random integer.
    #[must_use]
    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform `f64` in `[0.0, 1.0)` with full 53-bit significand precision.
    #[must_use]
    #[inline]
    #[allow(clippy::cast_precision_loss)]
    pub fn next_f64(&mut self) -> f64 {
        const SCALE: f64 = 1.0 / ((1u64 << 53) as f64);
        ((self.next_u64() >> 11) as f64) * SCALE
    }

    /// Standard normal variate `Z ~ N(0, 1)` via the Box-Muller transform.
    #[must_use]
    pub fn next_normal(&mut self) -> f64 {
        // Clamp strictly above 0.0 so `ln(u1)` is always finite.
        let u1 = self.next_f64().max(f64::MIN_POSITIVE);
        let u2 = self.next_f64();
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    }

    /// Uniform index in `0..len` (returns `0` when `len <= 1`).
    #[must_use]
    #[inline]
    #[allow(clippy::cast_possible_truncation)]
    pub fn next_index(&mut self, len: usize) -> usize {
        if len <= 1 {
            return 0;
        }
        (self.next_u64() % (len as u64)) as usize
    }
}

/// Derive a deterministic 64-bit per-hit seed from `(seed, mock_id, hit_seq)`.
///
/// Uses fixed FNV-1a mixing with explicit separators followed by a SplitMix64
/// avalanche step so the output is completely platform- and toolchain-independent.
#[must_use]
pub fn seed_for_hit(seed: u64, mock_id: &str, hit_seq: u64) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;

    let mut h = FNV_OFFSET;
    for byte in seed.to_le_bytes() {
        h ^= u64::from(byte);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h ^= 0xff;
    h = h.wrapping_mul(FNV_PRIME);
    for &byte in mock_id.as_bytes() {
        h ^= u64::from(byte);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h ^= 0xff;
    h = h.wrapping_mul(FNV_PRIME);
    for byte in hit_seq.to_le_bytes() {
        h ^= u64::from(byte);
        h = h.wrapping_mul(FNV_PRIME);
    }

    let mut mixer = SplitMix64::new(h);
    mixer.next_u64()
}

/// Sample a deterministic latency duration from `model` using `rng`.
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn sample_latency(model: LatencyModel, rng: &mut SplitMix64) -> Duration {
    match model {
        LatencyModel::Fixed(d) => d,
        LatencyModel::Uniform { min, max } => {
            if max <= min {
                return min;
            }
            let min_ns = min.as_nanos();
            let max_ns = max.as_nanos();
            let span = max_ns.saturating_sub(min_ns);
            // Draw in [0, span] using 64-bit random offset (sufficient up to ~584 years).
            let span_u64 = u64::try_from(span).unwrap_or(u64::MAX);
            let offset = if span_u64 == u64::MAX {
                rng.next_u64()
            } else {
                rng.next_u64() % (span_u64 + 1)
            };
            let total_ns = min_ns.saturating_add(u128::from(offset));
            duration_from_nanos_u128(total_ns)
        }
        LatencyModel::Normal { mean, stddev, max } => {
            let m = mean.as_secs_f64();
            let s = stddev.as_secs_f64().max(0.0);
            let z = rng.next_normal();
            let sample_secs = s.mul_add(z, m).max(0.0);
            let dur = duration_from_secs_f64_clamped(sample_secs);
            clamp_max(dur, max)
        }
        LatencyModel::LogNormal { mean, stddev, max } => {
            let m = mean.as_secs_f64();
            if !m.is_finite() || m <= 0.0 {
                return Duration::ZERO;
            }
            let s = stddev.as_secs_f64().max(0.0);
            if s <= 0.0 {
                return clamp_max(mean, max);
            }
            // Convert target arithmetic mean `m` and stddev `s` to log-space (mu, sigma).
            let cv_sq = (s / m) * (s / m);
            let sigma_sq = cv_sq.ln_1p();
            let sigma = sigma_sq.sqrt();
            let mu = 0.5_f64.mul_add(-sigma_sq, m.ln());
            let z = rng.next_normal();
            let sample_secs = sigma.mul_add(z, mu).exp();
            let dur = duration_from_secs_f64_clamped(sample_secs);
            clamp_max(dur, max)
        }
    }
}

fn duration_from_nanos_u128(nanos: u128) -> Duration {
    let secs = u64::try_from(nanos / 1_000_000_000).unwrap_or(u64::MAX);
    let subsec_nanos = u32::try_from(nanos % 1_000_000_000).unwrap_or(0);
    Duration::new(secs, subsec_nanos)
}

fn duration_from_secs_f64_clamped(secs: f64) -> Duration {
    // Cap at 1 year to avoid Duration::from_secs_f64 panic on overflow.
    const MAX_SECS: f64 = 365.0 * 24.0 * 3600.0;
    if !secs.is_finite() || secs <= 0.0 {
        return Duration::ZERO;
    }
    Duration::from_secs_f64(secs.min(MAX_SECS))
}

fn clamp_max(dur: Duration, max: Option<Duration>) -> Duration {
    match max {
        Some(cap) => dur.min(cap),
        None => dur,
    }
}

/// Concrete resolved fault selected for a single request hit.
#[derive(Debug, Clone, PartialEq)]
pub enum ChaosFault {
    /// Tear down the TCP connection before sending response headers.
    TcpReset,
    /// Short-circuit with an injected HTTP error status and optional headers/body.
    Status {
        status: StatusCode,
        headers: FxHashMap<String, String>,
        body: Bytes,
    },
    /// Truncate response body to a prefix, optionally aborting the stream mid-body.
    TruncateBody {
        after_bytes: Option<usize>,
        ratio: Option<f64>,
        reset_after: bool,
    },
    /// Deterministically corrupt the rendered response body.
    CorruptBody { mode: CorruptMode, seed: u64 },
    /// Pace body delivery asynchronously at `bytes_per_sec`.
    Throttle { bytes_per_sec: u64 },
    /// Sleep `duration` before writing response headers.
    Stall { duration: Duration },
    /// Abort an SSE stream cleanly after `after_events`, optionally emitting an error event.
    SseAbort {
        after_events: usize,
        error_payload: Option<String>,
    },
}

impl ChaosFault {
    /// Stable snake_case label emitted in `X-Ferrimock-Chaos: <kind>;seq=<n>`.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::TcpReset => "tcp_reset",
            Self::Status { .. } => "status",
            Self::TruncateBody { .. } => "truncate_body",
            Self::CorruptBody { .. } => "corrupt_body",
            Self::Throttle { .. } => "throttle",
            Self::Stall { .. } => "stall",
            Self::SseAbort { .. } => "sse_abort",
        }
    }
}

/// Deterministic chaos decision computed for one matched request hit.
#[derive(Debug, Clone, PartialEq)]
pub struct ChaosDecision {
    /// Per-mock sequence number that produced this decision.
    pub seq: u64,
    /// Latency to sleep before headers (from `ChaosProfile::latency`).
    pub latency: Option<Duration>,
    /// Active fault, if any rule fired on this hit.
    pub fault: Option<ChaosFault>,
}

impl ChaosDecision {
    /// Formatted `X-Ferrimock-Chaos` header value (`<kind>;seq=<n>`) when a fault fired.
    #[must_use]
    pub fn chaos_header_value(&self) -> Option<String> {
        self.fault
            .as_ref()
            .map(|f| format!("{};seq={}", f.label(), self.seq))
    }

    /// Total pre-header sleep combining latency distribution and `Stall` fault.
    #[must_use]
    pub fn pre_header_sleep(&self) -> Duration {
        let base = self.latency.unwrap_or(Duration::ZERO);
        let stall = match &self.fault {
            Some(ChaosFault::Stall { duration }) => *duration,
            _ => Duration::ZERO,
        };
        base.saturating_add(stall)
    }
}

/// Evaluate `profile` deterministically for `(mock_id, hit_seq)`.
///
/// Rules are evaluated sequentially against independent uniform `[0.0, 1.0)`
/// draws from `SplitMix64(seed_for_hit(profile.seed, mock_id, hit_seq))`.
/// The first rule whose draw triggers wins so each hit gets at most one fault.
#[must_use]
pub fn evaluate_chaos(profile: &ChaosProfile, mock_id: &str, hit_seq: u64) -> ChaosDecision {
    let mut rng = SplitMix64::new(seed_for_hit(profile.seed, mock_id, hit_seq));
    let latency = profile.latency.map(|model| sample_latency(model, &mut rng));

    let mut fault = None;
    for rule in &profile.faults {
        let draw = rng.next_f64();
        let fired = rule.rate > 0.0 && (rule.rate >= 1.0 || draw < rule.rate);
        if fired {
            fault = Some(resolve_fault(&rule.kind, &mut rng));
            break;
        }
    }

    ChaosDecision {
        seq: hit_seq,
        latency,
        fault,
    }
}

fn resolve_fault(kind: &FaultKind, rng: &mut SplitMix64) -> ChaosFault {
    match kind {
        FaultKind::TcpReset => ChaosFault::TcpReset,
        FaultKind::Status {
            codes,
            headers,
            body,
        } => {
            let code = codes
                .get(rng.next_index(codes.len()))
                .copied()
                .unwrap_or(500);
            let status = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            ChaosFault::Status {
                status,
                headers: headers.clone(),
                body: body.clone().map_or_else(Bytes::new, Bytes::from),
            }
        }
        FaultKind::TruncateBody {
            after_bytes,
            ratio,
            reset_after,
        } => ChaosFault::TruncateBody {
            after_bytes: *after_bytes,
            ratio: *ratio,
            reset_after: *reset_after,
        },
        FaultKind::CorruptBody { mode } => ChaosFault::CorruptBody {
            mode: *mode,
            seed: rng.next_u64(),
        },
        FaultKind::Throttle { bytes_per_sec } => ChaosFault::Throttle {
            bytes_per_sec: *bytes_per_sec,
        },
        FaultKind::Stall { duration } => ChaosFault::Stall {
            duration: *duration,
        },
        FaultKind::SseAbort {
            after_events,
            error_payload,
        } => ChaosFault::SseAbort {
            after_events: *after_events,
            error_payload: error_payload.clone(),
        },
    }
}

/// Compute the truncated prefix length for `TruncateBody`.
#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub fn truncated_len(total_len: usize, after_bytes: Option<usize>, ratio: Option<f64>) -> usize {
    if let Some(n) = after_bytes {
        return n.min(total_len);
    }
    if let Some(r) = ratio {
        let clamped = if r.is_finite() {
            r.clamp(0.0, 1.0)
        } else {
            0.5
        };
        let cut = ((total_len as f64) * clamped).floor() as usize;
        return cut.min(total_len);
    }
    total_len / 2
}

/// Deterministically corrupt `body` according to `mode` and `seed`.
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn corrupt_body(body: &Bytes, mode: CorruptMode, seed: u64) -> Bytes {
    match mode {
        CorruptMode::InvalidJson => {
            const CORRUPT_SUFFIX: &[u8] = b"{[corrupt_json";
            let prefix_len = if body.is_empty() {
                0
            } else {
                (body.len() / 2).max(1).min(body.len())
            };
            let mut out = Vec::with_capacity(prefix_len + CORRUPT_SUFFIX.len());
            if let Some(prefix) = body.get(..prefix_len) {
                out.extend_from_slice(prefix);
            }
            out.extend_from_slice(CORRUPT_SUFFIX);
            Bytes::from(out)
        }
        CorruptMode::FlipBytes(count) => {
            if body.is_empty() || count == 0 {
                return body.clone();
            }
            let mut buf = body.to_vec();
            let mut rng = SplitMix64::new(seed);
            for _ in 0..count {
                let idx = rng.next_index(buf.len());
                // Non-zero XOR mask ensures the target byte is always modified.
                let mask = ((rng.next_u64() & 0xff) as u8).max(1);
                if let Some(slot) = buf.get_mut(idx) {
                    *slot ^= mask;
                }
            }
            Bytes::from(buf)
        }
    }
}

/// Total duration required to deliver `body_len` bytes at `bytes_per_sec`.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn throttle_duration(body_len: usize, bytes_per_sec: u64) -> Duration {
    if body_len == 0 || bytes_per_sec == 0 {
        return Duration::ZERO;
    }
    duration_from_secs_f64_clamped((body_len as f64) / (bytes_per_sec as f64))
}

/// Build an injected HTTP error response for `ChaosFault::Status`.
#[must_use]
#[allow(clippy::implicit_hasher)]
pub fn build_status_fault_response(
    mock_id: &str,
    status: StatusCode,
    fault_headers: &FxHashMap<String, String>,
    body: Bytes,
    chaos_header_value: &str,
) -> http::Response<Bytes> {
    let mut headers = HeaderMap::with_capacity(fault_headers.len() + 2);
    if let Ok(val) = HeaderValue::from_str(mock_id) {
        headers.insert(HeaderName::from_static("x-mock-id"), val);
    }
    if let Ok(val) = HeaderValue::from_str(chaos_header_value) {
        headers.insert(HeaderName::from_static(CHAOS_HEADER), val);
    }
    for (k, v) in fault_headers {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            headers.insert(name, val);
        }
    }
    let mut response = http::Response::new(body);
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}

/// Attach `X-Ferrimock-Chaos: <value>` to a `HeaderMap`.
pub fn insert_chaos_header(headers: &mut HeaderMap, chaos_header_value: &str) {
    if let Ok(val) = HeaderValue::from_str(chaos_header_value) {
        headers.insert(HeaderName::from_static(CHAOS_HEADER), val);
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::cast_precision_loss
)]
mod tests {
    use super::*;

    #[test]
    fn splitmix64_is_deterministic_and_in_range() {
        let mut a = SplitMix64::new(42);
        let mut b = SplitMix64::new(42);
        for _ in 0..1000 {
            assert_eq!(a.next_u64(), b.next_u64());
            let f = a.next_f64();
            assert!((0.0..1.0).contains(&f));
            let _ = b.next_f64();
        }
    }

    #[test]
    fn seed_for_hit_separates_mock_ids_and_seqs() {
        let s1 = seed_for_hit(42, "mock-a", 0);
        let s2 = seed_for_hit(42, "mock-a", 1);
        let s3 = seed_for_hit(42, "mock-b", 0);
        let s4 = seed_for_hit(43, "mock-a", 0);
        assert_ne!(s1, s2);
        assert_ne!(s1, s3);
        assert_ne!(s1, s4);
        assert_eq!(s1, seed_for_hit(42, "mock-a", 0));
    }

    #[test]
    fn latency_models_respect_bounds_and_determinism() {
        let fixed = LatencyModel::Fixed(Duration::from_millis(25));
        let mut rng = SplitMix64::new(1);
        assert_eq!(sample_latency(fixed, &mut rng), Duration::from_millis(25));

        let uniform = LatencyModel::Uniform {
            min: Duration::from_millis(10),
            max: Duration::from_millis(50),
        };
        let mut r1 = SplitMix64::new(99);
        let mut r2 = SplitMix64::new(99);
        for _ in 0..200 {
            let d1 = sample_latency(uniform, &mut r1);
            let d2 = sample_latency(uniform, &mut r2);
            assert_eq!(d1, d2);
            assert!(d1 >= Duration::from_millis(10) && d1 <= Duration::from_millis(50));
        }

        let normal = LatencyModel::Normal {
            mean: Duration::from_millis(100),
            stddev: Duration::from_millis(25),
            max: Some(Duration::from_millis(180)),
        };
        let mut rn = SplitMix64::new(7);
        let mut sum_ms = 0.0;
        for _ in 0..500 {
            let d = sample_latency(normal, &mut rn);
            assert!(d <= Duration::from_millis(180));
            sum_ms = d.as_secs_f64().mul_add(1000.0, sum_ms);
        }
        let avg = sum_ms / 500.0;
        assert!((80.0..120.0).contains(&avg), "normal avg was {avg}");

        let lognorm = LatencyModel::LogNormal {
            mean: Duration::from_millis(80),
            stddev: Duration::from_millis(30),
            max: Some(Duration::from_millis(300)),
        };
        let mut rl = SplitMix64::new(123);
        let mut sum_ln = 0.0;
        for _ in 0..500 {
            let d = sample_latency(lognorm, &mut rl);
            assert!(d <= Duration::from_millis(300));
            sum_ln = d.as_secs_f64().mul_add(1000.0, sum_ln);
        }
        let avg_ln = sum_ln / 500.0;
        assert!(
            (60.0..105.0).contains(&avg_ln),
            "lognormal avg was {avg_ln}"
        );
    }

    #[test]
    fn corrupt_body_invalid_json_always_breaks_json_parsing() {
        for sample in [
            "",
            "{}",
            "[]",
            "123",
            "\"hello\"",
            "true",
            r#"{"user":{"id":1,"name":"alice"}}"#,
        ] {
            let out = corrupt_body(&Bytes::from(sample), CorruptMode::InvalidJson, 42);
            assert!(
                serde_json::from_slice::<serde_json::Value>(&out).is_err(),
                "expected invalid JSON for sample `{sample}`, got {:?}",
                String::from_utf8_lossy(&out)
            );
        }
    }

    #[test]
    fn corrupt_body_flip_bytes_is_deterministic_and_mutates() {
        let original = Bytes::from_static(b"abcdefghijklmnopqrstuvwxyz0123456789");
        let a = corrupt_body(&original, CorruptMode::FlipBytes(4), 1234);
        let b = corrupt_body(&original, CorruptMode::FlipBytes(4), 1234);
        assert_eq!(a, b);
        assert_ne!(a, original);
        assert_eq!(a.len(), original.len());
    }

    #[test]
    fn evaluate_chaos_is_bit_identical_for_same_seed_and_seq() {
        let profile = ChaosProfile {
            seed: 42,
            latency: Some(LatencyModel::Uniform {
                min: Duration::from_millis(1),
                max: Duration::from_millis(5),
            }),
            faults: vec![
                FaultRule {
                    rate: 0.25,
                    kind: FaultKind::Status {
                        codes: vec![500, 502, 503],
                        headers: FxHashMap::default(),
                        body: Some("err".to_string()),
                    },
                },
                FaultRule {
                    rate: 0.25,
                    kind: FaultKind::TcpReset,
                },
            ],
        };

        for seq in 0..100 {
            let d1 = evaluate_chaos(&profile, "payments", seq);
            let d2 = evaluate_chaos(&profile, "payments", seq);
            assert_eq!(d1, d2);
        }
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    fn a_truncated_body_is_never_longer_than_the_body() {
        let total: usize = kani::any();
        assert!(truncated_len(total, kani::any(), kani::any()) <= total);
    }

    #[kani::proof]
    fn a_uniform_draw_stays_below_one() {
        let draw = SplitMix64::new(kani::any()).next_f64();
        assert!((0.0..1.0).contains(&draw));
    }
}
