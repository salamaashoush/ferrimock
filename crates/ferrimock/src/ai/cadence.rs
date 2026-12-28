//! Deterministic token streaming cadence (`SplitMix64` jitter, chunking,
//! and template rendering helpers).

use std::time::Duration;

use serde_json::Value;

use crate::config::DurationSpec;
use crate::config::ai::{CadenceConfig, ChunkByConfig};
use crate::types::RequestContext;

/// Default deterministic seed when none is configured.
pub const DEFAULT_CADENCE_SEED: u64 = 0x517c_c1b7_2722_0a95;

/// Deterministic 64-bit SplitMix64 PRNG for zero-drift jitter schedules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    #[must_use]
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform integer in `[0, bound]` inclusive (returns 0 when `bound == 0`).
    #[must_use]
    pub fn next_inclusive(&mut self, bound: u64) -> u64 {
        if bound == 0 {
            return 0;
        }
        let span = bound.saturating_add(1);
        if span == 0 {
            self.next_u64()
        } else {
            self.next_u64() % span
        }
    }

    /// Uniform `f64` in `[0.0, 1.0)` with 53-bit significand precision.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn next_f64(&mut self) -> f64 {
        const SCALE: f64 = 1.0 / ((1u64 << 53) as f64);
        ((self.next_u64() >> 11) as f64) * SCALE
    }
}

/// Token chunking strategy for streamed text.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ChunkBy {
    /// Split into word-like tokens preserving exact whitespace so concatenation
    /// reconstructs the original string verbatim.
    #[default]
    Word,
    /// One Unicode scalar value per token.
    Char,
    /// Fixed number of Unicode scalar values per token.
    FixedChars(usize),
    /// Explicit token sequence.
    Explicit(Vec<String>),
}

/// Resolved token streaming cadence with deterministic seeded jitter.
#[derive(Debug, Clone, PartialEq)]
pub struct TokenCadence {
    pub ttft: Duration,
    pub inter_token: Option<Duration>,
    pub tokens_per_sec: Option<f64>,
    pub jitter: Duration,
    pub seed: u64,
    pub chunk_by: ChunkBy,
}

impl Default for TokenCadence {
    fn default() -> Self {
        Self {
            ttft: Duration::ZERO,
            inter_token: None,
            tokens_per_sec: None,
            jitter: Duration::ZERO,
            seed: DEFAULT_CADENCE_SEED,
            chunk_by: ChunkBy::Word,
        }
    }
}

impl TokenCadence {
    /// Build a resolved [`TokenCadence`] from declarative config plus optional
    /// explicit token override.
    #[must_use]
    pub fn from_config(config: &CadenceConfig, explicit_tokens: Option<&[String]>) -> Self {
        let chunk_by = if let Some(tokens) = explicit_tokens {
            ChunkBy::Explicit(tokens.to_vec())
        } else {
            match config.chunk_by.as_ref() {
                None | Some(ChunkByConfig::Word) => ChunkBy::Word,
                Some(ChunkByConfig::Char) => ChunkBy::Char,
                Some(ChunkByConfig::FixedChars(n)) => ChunkBy::FixedChars((*n).max(1)),
                Some(ChunkByConfig::Explicit(v)) => ChunkBy::Explicit(v.clone()),
            }
        };

        Self {
            ttft: config
                .ttft
                .as_ref()
                .map_or(Duration::ZERO, DurationSpec::as_duration),
            inter_token: config.inter_token.as_ref().map(DurationSpec::as_duration),
            tokens_per_sec: config.tokens_per_sec,
            jitter: config
                .jitter
                .as_ref()
                .map_or(Duration::ZERO, DurationSpec::as_duration),
            seed: config.seed.unwrap_or(DEFAULT_CADENCE_SEED),
            chunk_by,
        }
    }

    /// Effective base inter-token delay before jitter.
    #[must_use]
    pub fn base_inter_token(&self) -> Duration {
        if let Some(d) = self.inter_token {
            return d;
        }
        if let Some(tps) = self.tokens_per_sec
            && tps.is_finite()
            && tps > 0.0
        {
            let secs = 1.0 / tps;
            if secs.is_finite() && secs >= 0.0 {
                return Duration::from_secs_f64(secs);
            }
        }
        Duration::ZERO
    }

    /// Compute the exact deterministic per-token sleep schedule for `count` tokens.
    ///
    /// Index 0 uses `ttft + jitter`; indices `1..count` use `base_inter_token + jitter`.
    /// Identical `(self, count)` inputs always yield the exact same schedule.
    #[must_use]
    pub fn delay_schedule(&self, count: usize) -> Vec<Duration> {
        let mut rng = SplitMix64::new(self.seed);
        let base = self.base_inter_token();
        let jitter_micros = u64::try_from(self.jitter.as_micros()).unwrap_or(u64::MAX);

        let mut schedule = Vec::with_capacity(count);
        for i in 0..count {
            let base_delay = if i == 0 { self.ttft } else { base };
            let extra = if jitter_micros > 0 {
                Duration::from_micros(rng.next_inclusive(jitter_micros))
            } else {
                Duration::ZERO
            };
            schedule.push(base_delay.saturating_add(extra));
        }
        schedule
    }

    /// Split rendered text into token chunks according to [`Self::chunk_by`].
    #[must_use]
    pub fn tokenize(&self, text: &str, ctx: &RequestContext) -> Vec<String> {
        match &self.chunk_by {
            ChunkBy::Explicit(tokens) => {
                tokens.iter().map(|t| render_template_str(t, ctx)).collect()
            }
            ChunkBy::Word => split_word_tokens(text),
            ChunkBy::Char => text.chars().map(|c| c.to_string()).collect(),
            ChunkBy::FixedChars(n) => chunk_string_chars(text, (*n).max(1)),
        }
    }
}

/// Split `text` into word tokens preserving every character (including spaces
/// and newlines) so `tokens.concat() == text`.
#[must_use]
pub fn split_word_tokens(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut seen_non_ws = false;

    for ch in text.chars() {
        if ch.is_whitespace() {
            if seen_non_ws {
                tokens.push(std::mem::take(&mut current));
                seen_non_ws = false;
            }
            current.push(ch);
        } else {
            seen_non_ws = true;
            current.push(ch);
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Split `text` into chunks of at most `max_chars` Unicode scalar values.
#[must_use]
pub fn chunk_string_chars(text: &str, max_chars: usize) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let step = max_chars.max(1);
    let mut chunks = Vec::new();
    let mut buf = String::new();
    let mut count = 0usize;

    for ch in text.chars() {
        buf.push(ch);
        count += 1;
        if count >= step {
            chunks.push(std::mem::take(&mut buf));
            count = 0;
        }
    }
    if !buf.is_empty() {
        chunks.push(buf);
    }
    chunks
}

/// Render a Tera template string if it contains template syntax (`{{` or `{%`),
/// otherwise return it verbatim without touching the template engine.
#[must_use]
pub fn render_template_str(source: &str, ctx: &RequestContext) -> String {
    if !source.contains("{{") && !source.contains("{%") {
        return source.to_string();
    }
    match crate::template::render_template(source, ctx) {
        Ok(rendered) => rendered,
        Err(err) => {
            tracing::warn!(error = %err, "AI/MCP template rendering failed; falling back to literal");
            source.to_string()
        }
    }
}

/// Recursively render Tera templates inside every JSON string of `value`.
#[must_use]
pub fn render_json_templates(value: &Value, ctx: &RequestContext) -> Value {
    match value {
        Value::String(s) => Value::String(render_template_str(s, ctx)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| render_json_templates(item, ctx))
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), render_json_templates(v, ctx));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Sleep for `delay` if non-zero.
pub async fn sleep_if_nonzero(delay: Duration) {
    if !delay.is_zero() {
        crate::task::sleep(delay).await;
    }
}

/// Rough deterministic token count estimate for default usage reporting.
#[must_use]
pub fn estimate_token_count(text: &str) -> u64 {
    let words = text.split_whitespace().count();
    if words == 0 {
        u64::from(!text.is_empty())
    } else {
        u64::try_from(words).unwrap_or(u64::MAX)
    }
}

/// Estimate prompt tokens from a request JSON payload (`messages`, `input`, or `contents`).
#[must_use]
pub fn estimate_prompt_tokens(body_json: Option<&Value>) -> u64 {
    let Some(body) = body_json else {
        return 10;
    };
    let text = body.to_string();
    let approx = text.len() / 4;
    u64::try_from(approx.max(1)).unwrap_or(10)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn splitmix64_and_cadence_are_deterministic() {
        let cadence = TokenCadence {
            ttft: Duration::from_millis(25),
            inter_token: None,
            tokens_per_sec: Some(50.0),
            jitter: Duration::from_millis(10),
            seed: 42,
            chunk_by: ChunkBy::Word,
        };
        let a = cadence.delay_schedule(12);
        let b = cadence.delay_schedule(12);
        assert_eq!(a, b);
        assert!(a.first().is_some_and(|d| *d >= Duration::from_millis(25)));
        assert!(a.first().is_some_and(|d| *d <= Duration::from_millis(35)));
        for d in a.iter().skip(1) {
            assert!(*d >= Duration::from_millis(20));
            assert!(*d <= Duration::from_millis(30));
        }

        let mut other = cadence;
        other.seed = 43;
        assert_ne!(a, other.delay_schedule(12));
    }

    #[test]
    fn word_and_fixed_char_chunking_round_trips_verbatim() {
        let sample = "  Hello, 🌍 world!\nNext line.  ";
        assert_eq!(split_word_tokens(sample).concat(), sample);
        assert_eq!(chunk_string_chars(sample, 3).concat(), sample);
        assert_eq!(chunk_string_chars(sample, 1).concat(), sample);
    }
}
