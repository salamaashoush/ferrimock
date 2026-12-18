//! Declarative YAML/JSON configuration for deterministic chaos & fault injection.

use crate::config::response::parse_duration;
use crate::types::{ChaosProfile, CorruptMode, FaultKind, FaultRule, LatencyModel};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Duration expressed either as a human-readable string (`"50ms"`, `"1.5s"`, `"500us"`)
/// or as an integer number of milliseconds (`50`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum DurationSpec {
    /// Milliseconds as a plain integer.
    Millis(u64),
    /// Human-readable duration string parsed by [`parse_duration`].
    Text(String),
}

impl DurationSpec {
    /// Parse this duration spec into a [`Duration`].
    pub fn into_duration(self) -> crate::Result<Duration> {
        match self {
            Self::Millis(ms) => Ok(Duration::from_millis(ms)),
            Self::Text(text) => parse_duration(&text),
        }
    }
}

/// Declarative latency distribution configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LatencyConfig {
    /// Fixed deterministic delay.
    Fixed { duration: DurationSpec },
    /// Uniform delay sampled from `[min, max]`.
    Uniform {
        min: DurationSpec,
        max: DurationSpec,
    },
    /// Normal (Gaussian) delay `N(mean, stddev^2)` clamped to `[0, max]`.
    Normal {
        mean: DurationSpec,
        stddev: DurationSpec,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<DurationSpec>,
    },
    /// Log-normal delay with target mean and standard deviation, clamped to `[0, max]`.
    LogNormal {
        mean: DurationSpec,
        stddev: DurationSpec,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<DurationSpec>,
    },
}

impl LatencyConfig {
    /// Validate and lower into a runtime [`LatencyModel`].
    pub fn into_latency_model(self) -> crate::Result<LatencyModel> {
        match self {
            Self::Fixed { duration } => Ok(LatencyModel::Fixed(duration.into_duration()?)),
            Self::Uniform { min, max } => {
                let min = min.into_duration()?;
                let max = max.into_duration()?;
                if max < min {
                    return Err(crate::mp_err!(
                        "chaos latency uniform: `max` ({max:?}) must be >= `min` ({min:?})"
                    ));
                }
                Ok(LatencyModel::Uniform { min, max })
            }
            Self::Normal { mean, stddev, max } => {
                let mean = mean.into_duration()?;
                let stddev = stddev.into_duration()?;
                let max = max.map(DurationSpec::into_duration).transpose()?;
                Ok(LatencyModel::Normal { mean, stddev, max })
            }
            Self::LogNormal { mean, stddev, max } => {
                let mean = mean.into_duration()?;
                let stddev = stddev.into_duration()?;
                let max = max.map(DurationSpec::into_duration).transpose()?;
                if mean.is_zero() {
                    return Err(crate::mp_err!(
                        "chaos latency log_normal: `mean` must be > 0"
                    ));
                }
                Ok(LatencyModel::LogNormal { mean, stddev, max })
            }
        }
    }
}

const fn default_fault_rate() -> f64 {
    1.0
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(v: &bool) -> bool {
    !*v
}

/// Declarative fault rule configuration.
///
/// Internally tagged by `type` so YAML and JSON entries stay flat and readable:
///
/// ```yaml
/// faults:
///   - type: status
///     rate: 0.25
///     codes: [500, 502, 503]
///     body: '{"error": "injected"}'
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FaultRuleConfig {
    /// Drop the TCP connection before sending response headers.
    TcpReset {
        #[serde(default = "default_fault_rate")]
        rate: f64,
    },
    /// Short-circuit with an injected HTTP error status code.
    Status {
        #[serde(default = "default_fault_rate")]
        rate: f64,
        codes: Vec<u16>,
        #[serde(default, skip_serializing_if = "FxHashMap::is_empty")]
        #[cfg_attr(
            feature = "schema",
            schemars(with = "std::collections::HashMap<String, String>")
        )]
        headers: FxHashMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
    },
    /// Emit only a prefix of the response body, optionally aborting the stream.
    TruncateBody {
        #[serde(default = "default_fault_rate")]
        rate: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_bytes: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ratio: Option<f64>,
        #[serde(default, skip_serializing_if = "is_false")]
        reset_after: bool,
    },
    /// Deterministically corrupt the response body.
    CorruptBody {
        #[serde(default = "default_fault_rate")]
        rate: f64,
        mode: CorruptMode,
    },
    /// Stream response body chunks paced to `bytes_per_sec`.
    Throttle {
        #[serde(default = "default_fault_rate")]
        rate: f64,
        bytes_per_sec: u64,
    },
    /// Sleep `duration` before writing response headers.
    Stall {
        #[serde(default = "default_fault_rate")]
        rate: f64,
        duration: DurationSpec,
    },
    /// Abort an SSE stream cleanly after `after_events`, optionally emitting an error event.
    SseAbort {
        #[serde(default = "default_fault_rate")]
        rate: f64,
        after_events: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_payload: Option<String>,
    },
}

fn validate_rate(rate: f64, kind_name: &str) -> crate::Result<f64> {
    if !rate.is_finite() || !(0.0..=1.0).contains(&rate) {
        return Err(crate::mp_err!(
            "chaos fault `{kind_name}`: `rate` must be in 0.0..=1.0 (got {rate})"
        ));
    }
    Ok(rate)
}

impl FaultRuleConfig {
    /// Validate and lower into a runtime [`FaultRule`].
    pub fn into_fault_rule(self) -> crate::Result<FaultRule> {
        match self {
            Self::TcpReset { rate } => Ok(FaultRule {
                rate: validate_rate(rate, "tcp_reset")?,
                kind: FaultKind::TcpReset,
            }),
            Self::Status {
                rate,
                codes,
                headers,
                body,
            } => {
                let rate = validate_rate(rate, "status")?;
                if codes.is_empty() {
                    return Err(crate::mp_err!(
                        "chaos fault `status`: `codes` must contain at least one HTTP status code"
                    ));
                }
                for &code in &codes {
                    if http::StatusCode::from_u16(code).is_err() {
                        return Err(crate::mp_err!(
                            "chaos fault `status`: invalid HTTP status code `{code}`"
                        ));
                    }
                }
                Ok(FaultRule {
                    rate,
                    kind: FaultKind::Status {
                        codes,
                        headers,
                        body,
                    },
                })
            }
            Self::TruncateBody {
                rate,
                after_bytes,
                ratio,
                reset_after,
            } => {
                let rate = validate_rate(rate, "truncate_body")?;
                if let Some(r) = ratio
                    && (!r.is_finite() || !(0.0..=1.0).contains(&r))
                {
                    return Err(crate::mp_err!(
                        "chaos fault `truncate_body`: `ratio` must be in 0.0..=1.0 (got {r})"
                    ));
                }
                Ok(FaultRule {
                    rate,
                    kind: FaultKind::TruncateBody {
                        after_bytes,
                        ratio,
                        reset_after,
                    },
                })
            }
            Self::CorruptBody { rate, mode } => Ok(FaultRule {
                rate: validate_rate(rate, "corrupt_body")?,
                kind: FaultKind::CorruptBody { mode },
            }),
            Self::Throttle {
                rate,
                bytes_per_sec,
            } => {
                let rate = validate_rate(rate, "throttle")?;
                if bytes_per_sec == 0 {
                    return Err(crate::mp_err!(
                        "chaos fault `throttle`: `bytes_per_sec` must be > 0"
                    ));
                }
                Ok(FaultRule {
                    rate,
                    kind: FaultKind::Throttle { bytes_per_sec },
                })
            }
            Self::Stall { rate, duration } => Ok(FaultRule {
                rate: validate_rate(rate, "stall")?,
                kind: FaultKind::Stall {
                    duration: duration.into_duration()?,
                },
            }),
            Self::SseAbort {
                rate,
                after_events,
                error_payload,
            } => Ok(FaultRule {
                rate: validate_rate(rate, "sse_abort")?,
                kind: FaultKind::SseAbort {
                    after_events,
                    error_payload,
                },
            }),
        }
    }
}

/// Top-level chaos profile configuration usable on collections, mocks, and `PUT /__ferrimock/chaos`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ChaosConfig {
    /// Deterministic PRNG seed (defaults to `0` when omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    /// Optional latency distribution applied before sending headers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency: Option<LatencyConfig>,
    /// Ordered list of fault injection rules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub faults: Vec<FaultRuleConfig>,
}

impl ChaosConfig {
    /// Validate and lower into a runtime [`ChaosProfile`].
    pub fn into_chaos_profile(self) -> crate::Result<ChaosProfile> {
        let latency = self
            .latency
            .map(LatencyConfig::into_latency_model)
            .transpose()?;
        let mut faults = Vec::with_capacity(self.faults.len());
        for rule in self.faults {
            faults.push(rule.into_fault_rule()?);
        }
        Ok(ChaosProfile {
            seed: self.seed.unwrap_or(0),
            latency,
            faults,
        })
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_fault_and_latency_variants_from_yaml_and_json() {
        let yaml = r#"
seed: 42
latency:
  type: log_normal
  mean: "50ms"
  stddev: "15ms"
  max: 250
faults:
  - type: tcp_reset
    rate: 0.1
  - type: status
    rate: 0.2
    codes: [500, 502, 503]
    headers:
      retry-after: "2"
    body: '{"error":"chaos"}'
  - type: truncate_body
    rate: 0.15
    after_bytes: 12
    reset_after: true
  - type: corrupt_body
    rate: 0.1
    mode: invalid_json
  - type: corrupt_body
    rate: 0.1
    mode:
      flip_bytes: 4
  - type: throttle
    rate: 0.5
    bytes_per_sec: 4096
  - type: stall
    rate: 0.25
    duration: "100ms"
  - type: sse_abort
    rate: 1.0
    after_events: 2
    error_payload: '{"error":"cut"}'
"#;
        let parsed: ChaosConfig = serde_yaml_ng::from_str(yaml).expect("parse yaml");
        let json_str = serde_json::to_string(&parsed).expect("to json");
        let roundtrip: ChaosConfig = serde_json::from_str(&json_str).expect("from json");
        assert_eq!(parsed, roundtrip);

        let profile = parsed.into_chaos_profile().expect("lower profile");
        assert_eq!(profile.seed, 42);
        assert!(matches!(
            profile.latency,
            Some(LatencyModel::LogNormal { .. })
        ));
        assert_eq!(profile.faults.len(), 8);
    }

    #[test]
    fn rejects_invalid_rates_codes_and_bounds() {
        let bad_rate: ChaosConfig =
            serde_json::from_str(r#"{"faults":[{"type":"tcp_reset","rate":1.5}]}"#).unwrap();
        assert!(bad_rate.into_chaos_profile().is_err());

        let empty_codes: ChaosConfig =
            serde_json::from_str(r#"{"faults":[{"type":"status","rate":0.5,"codes":[]}]}"#)
                .unwrap();
        assert!(empty_codes.into_chaos_profile().is_err());

        let bad_uniform: ChaosConfig =
            serde_json::from_str(r#"{"latency":{"type":"uniform","min":"100ms","max":"10ms"}}"#)
                .unwrap();
        assert!(bad_uniform.into_chaos_profile().is_err());

        let zero_throttle: ChaosConfig = serde_json::from_str(
            r#"{"faults":[{"type":"throttle","rate":1.0,"bytes_per_sec":0}]}"#,
        )
        .unwrap();
        assert!(zero_throttle.into_chaos_profile().is_err());
    }
}
