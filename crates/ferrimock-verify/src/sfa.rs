//! Pure-Rust Symbolic Finite Automaton (SFA) / Minterm-Partitioned DFA Engine.
//!
//! Provides exact regular-language Boolean algebra (`union`, `intersect`,
//! `complement`, `difference`, `is_empty`, `is_subset_of`) and shortest
//! printable-ASCII witness extraction over UTF-8 strings, with zero FFI and
//! deterministic state-space bounds.
//!
//! Every `ferrimock` string pattern (`UrlPattern`, `HostMatcher`,
//! `HeaderMatchPattern`, `QueryMatchPattern`, `McpPattern`, `AiStringPattern`,
//! `AiTextPattern`, and JSON Schema `pattern` + length bounds) lowers directly
//! into this exact engine.

use std::collections::{BTreeMap, VecDeque};
use std::sync::OnceLock;

use ferrimock::types::{
    AiStringPattern, AiTextPattern, HeaderMatchPattern, HostMatcher, McpPattern, QueryMatchPattern,
    UrlPattern, normalize_host, normalize_host_preserving_port,
};
use regex_syntax::hir::{Class, Hir, HirKind, Look};
use regex_syntax::utf8::Utf8Sequences;
use rustc_hash::FxHashMap;

use crate::kernel::{self, Combine, Graph, Table};
use crate::verdict::UncheckedReason;

/// Default maximum number of DFA states allowed in any single automaton operation.
pub const DEFAULT_MAX_DFA_STATES: usize = 16_384;

/// Maximum expanded finite repetition count before hitting the state cap.
const MAX_REPEAT_EXPAND: u32 = 1024;

// ============================================================================
// ByteSet: O(1) 256-bit predicate over bytes 0..=255
// ============================================================================

/// Exact 256-bit set of bytes representing a character-class predicate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ByteSet([u64; 4]);

impl ByteSet {
    /// The empty byte set ($\emptyset$).
    pub const EMPTY: Self = Self([0, 0, 0, 0]);
    /// The full byte set (`0x00..=0xFF`).
    pub const ALL: Self = Self([u64::MAX, u64::MAX, u64::MAX, u64::MAX]);

    /// Singleton byte set `{b}`.
    #[must_use]
    pub const fn single(b: u8) -> Self {
        let mask = 1u64 << (b & 63);
        match b >> 6 {
            0 => Self([mask, 0, 0, 0]),
            1 => Self([0, mask, 0, 0]),
            2 => Self([0, 0, mask, 0]),
            _ => Self([0, 0, 0, mask]),
        }
    }

    /// Inclusive byte range `lo..=hi`.
    #[must_use]
    pub fn range(lo: u8, hi: u8) -> Self {
        if lo > hi {
            return Self::EMPTY;
        }
        let mut out = Self::EMPTY;
        for b in lo..=hi {
            out.insert(b);
        }
        out
    }

    /// Insert a single byte.
    #[inline]
    pub fn insert(&mut self, b: u8) {
        if let Some(word) = self.0.get_mut((b >> 6) as usize) {
            *word |= 1u64 << (b & 63);
        }
    }

    /// Test membership of a byte.
    #[must_use]
    #[inline]
    pub fn contains(&self, b: u8) -> bool {
        self.0
            .get((b >> 6) as usize)
            .is_some_and(|w| (*w & (1u64 << (b & 63))) != 0)
    }

    /// Whether the byte set is empty.
    #[must_use]
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.0[0] == 0 && self.0[1] == 0 && self.0[2] == 0 && self.0[3] == 0
    }

    /// Set union (`self | other`).
    #[must_use]
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self([
            self.0[0] | other.0[0],
            self.0[1] | other.0[1],
            self.0[2] | other.0[2],
            self.0[3] | other.0[3],
        ])
    }

    /// Set intersection (`self & other`).
    #[must_use]
    #[inline]
    pub const fn intersect(self, other: Self) -> Self {
        Self([
            self.0[0] & other.0[0],
            self.0[1] & other.0[1],
            self.0[2] & other.0[2],
            self.0[3] & other.0[3],
        ])
    }

    /// Set complement (`!self`).
    #[must_use]
    #[inline]
    pub const fn complement(self) -> Self {
        Self([!self.0[0], !self.0[1], !self.0[2], !self.0[3]])
    }

    /// Set difference (`self \ other`).
    #[must_use]
    #[inline]
    pub const fn difference(self, other: Self) -> Self {
        self.intersect(other.complement())
    }

    /// Smallest byte in the set, if non-empty.
    #[must_use]
    pub fn first_byte(&self) -> Option<u8> {
        for (idx, &word) in self.0.iter().enumerate() {
            if word != 0 {
                let bit = word.trailing_zeros();
                let idx_u32 = u32::try_from(idx).ok()?;
                let val = idx_u32 * 64 + bit;
                return u8::try_from(val).ok();
            }
        }
        None
    }

    /// Pick a human-readable byte from this set for witness synthesis,
    /// preferring lowercase ASCII letters, digits, safe URL tokens, then
    /// printable ASCII, avoiding bytes in `avoid` whenever an alternative exists.
    #[must_use]
    pub fn preferred_witness_byte(&self, avoid: &Self) -> Option<u8> {
        let filtered = self.difference(*avoid);
        let target = if filtered.is_empty() { self } else { &filtered };

        // 1. Lowercase ASCII letters
        for b in b'a'..=b'z' {
            if target.contains(b) {
                return Some(b);
            }
        }
        // 2. Digits
        for b in b'0'..=b'9' {
            if target.contains(b) {
                return Some(b);
            }
        }
        // 3. Uppercase ASCII letters
        for b in b'A'..=b'Z' {
            if target.contains(b) {
                return Some(b);
            }
        }
        // 4. Clean URL / token punctuation
        for &b in b"-_./:@~" {
            if target.contains(b) {
                return Some(b);
            }
        }
        // 5. Remaining printable non-space ASCII
        for b in 0x21u8..=0x7Eu8 {
            if target.contains(b) {
                return Some(b);
            }
        }
        // 6. Space
        if target.contains(b' ') {
            return Some(b' ');
        }
        // 7. Any ASCII byte
        for b in 0x00u8..=0x7Fu8 {
            if target.contains(b) {
                return Some(b);
            }
        }
        // 8. Any byte (UTF-8 multi-byte sequence)
        target.first_byte()
    }

    /// Whether this byte set contains at least one printable ASCII byte (`0x20..=0x7E`).
    #[must_use]
    pub fn has_printable_ascii(&self) -> bool {
        (0x20u8..=0x7Eu8).any(|b| self.contains(b))
    }

    /// Whether this byte set contains at least one ASCII byte (`0x00..=0x7F`).
    #[must_use]
    pub const fn has_ascii(&self) -> bool {
        self.0[0] != 0 || self.0[1] != 0
    }

    /// Exact preimage of `self` under `u8::to_ascii_lowercase`:
    /// returns the set of raw bytes `b` such that `b.to_ascii_lowercase()` is in `self`.
    #[must_use]
    pub fn preimage_ascii_lowercase(self) -> Self {
        let mut out = self;
        for lower in b'a'..=b'z' {
            let upper = lower.to_ascii_uppercase();
            if self.contains(lower) {
                out.insert(upper);
            } else {
                // Clear `upper` since `upper.to_ascii_lowercase() == lower` is not in `self`.
                if let Some(word) = out.0.get_mut((upper >> 6) as usize) {
                    *word &= !(1u64 << (upper & 63));
                }
            }
        }
        out
    }
}

// ============================================================================
// Minterm Partition: collapses 256 bytes into minimal equivalence classes
// ============================================================================

/// Partition of `{0..=255}` into disjoint non-empty equivalence classes (minterms).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MintermPartition {
    /// Non-empty disjoint byte classes covering `0..=255`.
    pub classes: Vec<ByteSet>,
    /// Lookup from raw byte `b` to its minterm class ID (`0..classes.len()`).
    pub byte_to_class: Box<[u8; 256]>,
}

impl MintermPartition {
    /// Trivial single-class partition containing all 256 bytes.
    #[must_use]
    pub fn trivial() -> Self {
        Self {
            classes: vec![ByteSet::ALL],
            byte_to_class: Box::new([0u8; 256]),
        }
    }

    /// Build minimal equivalence classes refining all `predicates`.
    #[must_use]
    pub fn from_predicates(predicates: &[ByteSet]) -> Self {
        let mut classes = vec![ByteSet::ALL];
        let mut next = Vec::new();

        for &pred in predicates {
            if pred.is_empty() || pred == ByteSet::ALL {
                continue;
            }
            next.clear();
            for &cls in &classes {
                let inside = cls.intersect(pred);
                let outside = cls.difference(pred);
                if !inside.is_empty() {
                    next.push(inside);
                }
                if !outside.is_empty() {
                    next.push(outside);
                }
            }
            std::mem::swap(&mut classes, &mut next);
            if classes.len() == 256 {
                break;
            }
        }

        let mut byte_to_class = [0u8; 256];
        for (cid, cls) in classes.iter().enumerate() {
            let cid_u8 = u8::try_from(cid).unwrap_or(0);
            for b in 0u8..=255u8 {
                if cls.contains(b)
                    && let Some(slot) = byte_to_class.get_mut(usize::from(b))
                {
                    *slot = cid_u8;
                }
            }
        }

        Self {
            classes,
            byte_to_class: Box::new(byte_to_class),
        }
    }

    /// Number of equivalence classes (`1..=256`).
    #[must_use]
    #[inline]
    pub fn len(&self) -> usize {
        self.classes.len()
    }

    /// Whether the partition is empty (never true for a valid partition).
    #[must_use]
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.classes.is_empty()
    }

    /// Map a byte to its minterm class index.
    #[must_use]
    #[inline]
    pub fn class_of(&self, b: u8) -> usize {
        self.byte_to_class
            .get(usize::from(b))
            .map_or(0, |&c| usize::from(c))
    }

    /// Collect all minterm class IDs that are subsets of `pred` (equivalently intersect `pred`).
    #[must_use]
    pub fn matching_classes(&self, pred: ByteSet) -> Vec<usize> {
        self.classes
            .iter()
            .enumerate()
            .filter_map(|(i, cls)| (!cls.intersect(pred).is_empty()).then_some(i))
            .collect()
    }
}

// ============================================================================
// RegAst: Extended Regular Expression AST with native Boolean combinators
// ============================================================================

/// Extended regular-language AST supporting Boolean intersection, complement, and difference.
#[derive(Debug, Clone)]
pub enum RegAst {
    /// Empty language ($\emptyset$).
    Empty,
    /// Empty string language ($\{\varepsilon\}$).
    Epsilon,
    /// Single byte matching the given [`ByteSet`].
    CharSet(ByteSet),
    /// One character out of a set of disjoint scalar value ranges.
    CharClass(Vec<(char, char)>),
    /// Concatenation $R_1 \cdot R_2 \cdots R_k$.
    Concat(Vec<RegAst>),
    /// Alternation (union) $R_1 \cup R_2 \cup \cdots \cup R_k$.
    Alt(Vec<RegAst>),
    /// Repetition $R^{\{\text{min}, \text{max}\}}$ (`max == None` means unbounded).
    Repeat {
        inner: Box<RegAst>,
        min: u32,
        max: Option<u32>,
    },
    /// Exact regular intersection $R_1 \cap R_2$.
    Inter(Box<RegAst>, Box<RegAst>),
    /// Exact UTF-8 regular complement $\Sigma_{\text{UTF-8}}^* \setminus R$.
    Compl(Box<RegAst>),
    /// Exact regular set difference $R_1 \setminus R_2$.
    Diff(Box<RegAst>, Box<RegAst>),
}

impl RegAst {
    /// Exact literal string AST (UTF-8 bytes).
    #[must_use]
    pub fn literal(s: &str) -> Self {
        if s.is_empty() {
            return Self::Epsilon;
        }
        Self::Concat(
            s.bytes()
                .map(|b| Self::CharSet(ByteSet::single(b)))
                .collect(),
        )
    }

    /// Case-insensitive ASCII literal string AST.
    #[must_use]
    pub fn ci_ascii_literal(s: &str) -> Self {
        if s.is_empty() {
            return Self::Epsilon;
        }
        Self::Concat(
            s.bytes()
                .map(|b| {
                    let mut set = ByteSet::single(b);
                    if b.is_ascii_alphabetic() {
                        set.insert(b.to_ascii_lowercase());
                        set.insert(b.to_ascii_uppercase());
                    }
                    Self::CharSet(set)
                })
                .collect(),
        )
    }

    /// Single valid UTF-8 scalar value (1 to 4 bytes per RFC 3629).
    #[must_use]
    pub fn any_utf8_char() -> Self {
        let cont = Self::CharSet(ByteSet::range(0x80, 0xBF));
        Self::Alt(vec![
            Self::CharSet(ByteSet::range(0x00, 0x7F)),
            Self::Concat(vec![
                Self::CharSet(ByteSet::range(0xC2, 0xDF)),
                cont.clone(),
            ]),
            Self::Concat(vec![
                Self::CharSet(ByteSet::single(0xE0)),
                Self::CharSet(ByteSet::range(0xA0, 0xBF)),
                cont.clone(),
            ]),
            Self::Concat(vec![
                Self::CharSet(ByteSet::range(0xE1, 0xEC).union(ByteSet::range(0xEE, 0xEF))),
                cont.clone(),
                cont.clone(),
            ]),
            Self::Concat(vec![
                Self::CharSet(ByteSet::single(0xED)),
                Self::CharSet(ByteSet::range(0x80, 0x9F)),
                cont.clone(),
            ]),
            Self::Concat(vec![
                Self::CharSet(ByteSet::single(0xF0)),
                Self::CharSet(ByteSet::range(0x90, 0xBF)),
                cont.clone(),
                cont.clone(),
            ]),
            Self::Concat(vec![
                Self::CharSet(ByteSet::range(0xF1, 0xF3)),
                cont.clone(),
                cont.clone(),
                cont.clone(),
            ]),
            Self::Concat(vec![
                Self::CharSet(ByteSet::single(0xF4)),
                Self::CharSet(ByteSet::range(0x80, 0x8F)),
                cont.clone(),
                cont,
            ]),
        ])
    }

    /// Arbitrary valid UTF-8 string ($\Sigma_{\text{UTF-8}}^*$).
    #[must_use]
    pub fn any_utf8_star() -> Self {
        Self::Repeat {
            inner: Box::new(Self::any_utf8_char()),
            min: 0,
            max: None,
        }
    }

    /// Arbitrary non-empty valid UTF-8 string ($\Sigma_{\text{UTF-8}}^+$).
    #[must_use]
    pub fn any_utf8_plus() -> Self {
        Self::Repeat {
            inner: Box::new(Self::any_utf8_char()),
            min: 1,
            max: None,
        }
    }

    /// Lower a Rust `regex` string (unanchored semantics matching `regex::Regex::is_match`).
    pub fn from_regex(pattern: &str) -> Result<Self, UncheckedReason> {
        let hir = regex_syntax::Parser::new()
            .parse(pattern)
            .map_err(|_| UncheckedReason::UnsupportedRegexFeature("invalid-regex-syntax"))?;
        lower_hir_unanchored(&hir)
    }

    /// Lower an anchored Rust `regex` string (full-string semantics).
    ///
    /// Strips outer `^`/`$` anchors (`Look::Start`/`Look::End`) so patterns like
    /// `"^foo$"` compile cleanly alongside unanchored fragments like `"foo"`.
    pub fn from_anchored_regex(pattern: &str) -> Result<Self, UncheckedReason> {
        let hir = regex_syntax::Parser::new()
            .parse(pattern)
            .map_err(|_| UncheckedReason::UnsupportedRegexFeature("invalid-regex-syntax"))?;
        lower_hir_anchored_top(&hir)
    }

    /// Compute the exact AST preimage under `str::to_ascii_lowercase` (for matching
    /// raw case-variant spellings against a normalized lowercase regex).
    #[must_use]
    pub fn preimage_ascii_lowercase(&self) -> Self {
        match self {
            Self::Empty => Self::Empty,
            Self::Epsilon => Self::Epsilon,
            Self::CharSet(bs) => {
                let pre = bs.preimage_ascii_lowercase();
                if pre.is_empty() {
                    Self::Empty
                } else {
                    Self::CharSet(pre)
                }
            }
            Self::CharClass(ranges) => {
                let mut ascii = ByteSet::EMPTY;
                let mut branches = Vec::new();
                for &(lo, hi) in ranges {
                    if let (Ok(lo), Ok(hi)) = (u8::try_from(lo), u8::try_from(hi.min('\x7f')))
                        && lo <= hi
                    {
                        ascii = ascii.union(ByteSet::range(lo, hi));
                    }
                    if hi > '\x7f' {
                        branches.push(Self::CharClass(vec![(lo.max('\u{80}'), hi)]));
                    }
                }
                branches.push(Self::CharSet(ascii).preimage_ascii_lowercase());
                Self::Alt(branches)
            }
            Self::Concat(parts) => {
                Self::Concat(parts.iter().map(Self::preimage_ascii_lowercase).collect())
            }
            Self::Alt(branches) => Self::Alt(
                branches
                    .iter()
                    .map(Self::preimage_ascii_lowercase)
                    .collect(),
            ),
            Self::Repeat { inner, min, max } => Self::Repeat {
                inner: Box::new(inner.preimage_ascii_lowercase()),
                min: *min,
                max: *max,
            },
            Self::Inter(a, b) => Self::Inter(
                Box::new(a.preimage_ascii_lowercase()),
                Box::new(b.preimage_ascii_lowercase()),
            ),
            Self::Compl(inner) => Self::Compl(Box::new(inner.preimage_ascii_lowercase())),
            Self::Diff(a, b) => Self::Diff(
                Box::new(a.preimage_ascii_lowercase()),
                Box::new(b.preimage_ascii_lowercase()),
            ),
        }
    }

    /// Lower a `globset` glob pattern (default `literal_separator = false` semantics).
    pub fn from_glob(pattern: &str) -> Result<Self, UncheckedReason> {
        let glob = globset::Glob::new(pattern)
            .map_err(|_| UncheckedReason::UnsupportedRegexFeature("invalid-glob"))?;
        Self::from_compiled_glob(&glob)
    }

    /// Lower the regex `globset` itself compiles a glob to, so the two cannot
    /// disagree about separators, `**`, empty alternates or character classes.
    pub fn from_compiled_glob(glob: &globset::Glob) -> Result<Self, UncheckedReason> {
        let hir = regex_syntax::ParserBuilder::new()
            .utf8(false)
            .dot_matches_new_line(true)
            .build()
            .parse(glob.regex())
            .map_err(|_| UncheckedReason::UnsupportedRegexFeature("glob-regex-syntax"))?;
        // The generated regex works on bytes; only UTF-8 inputs are in scope.
        Ok(Self::Inter(
            Box::new(lower_hir_unanchored(&hir)?),
            Box::new(Self::any_utf8_star()),
        ))
    }
}

// ============================================================================
// Lowering regex_syntax::hir::Hir -> RegAst
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnchorKind {
    None,
    Text,
    LineLF,
    LineCRLF,
    /// Both of these at once: only a `\n` that no `\r` precedes ends the line.
    LineLFAndCRLF,
}

impl AnchorKind {
    /// Two anchors in the same place, which both have to hold.
    fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::None, kind) | (kind, Self::None) => kind,
            (Self::Text, _) | (_, Self::Text) => Self::Text,
            (a, b) if a == b => a,
            _ => Self::LineLFAndCRLF,
        }
    }
}

fn leading_anchor(hir: &Hir) -> Option<AnchorKind> {
    match hir.kind() {
        HirKind::Look(Look::Start) => Some(AnchorKind::Text),
        HirKind::Look(Look::StartLF) => Some(AnchorKind::LineLF),
        HirKind::Look(Look::StartCRLF) => Some(AnchorKind::LineCRLF),
        _ => None,
    }
}

fn trailing_anchor(hir: &Hir) -> Option<AnchorKind> {
    match hir.kind() {
        HirKind::Look(Look::End) => Some(AnchorKind::Text),
        HirKind::Look(Look::EndLF) => Some(AnchorKind::LineLF),
        HirKind::Look(Look::EndCRLF) => Some(AnchorKind::LineCRLF),
        _ => None,
    }
}

fn is_word_boundary(look: Look) -> bool {
    matches!(
        look,
        Look::WordAscii
            | Look::WordAsciiNegate
            | Look::WordUnicode
            | Look::WordUnicodeNegate
            | Look::WordStartAscii
            | Look::WordEndAscii
            | Look::WordStartUnicode
            | Look::WordEndUnicode
            | Look::WordStartHalfAscii
            | Look::WordEndHalfAscii
            | Look::WordStartHalfUnicode
            | Look::WordEndHalfUnicode
    )
}

/// One alternative of a pattern, without the anchors around it.
struct Alternative {
    start: AnchorKind,
    end: AnchorKind,
    core: RegAst,
}

/// Any text that has `hir` somewhere in it.
///
/// Alternatives with the same anchors share the text around them. With text of
/// its own around each, the automaton would double in size with every one.
fn lower_hir_unanchored(hir: &Hir) -> Result<RegAst, UncheckedReason> {
    let mut alternatives = Vec::new();
    split_alternatives(hir, &mut alternatives)?;
    let mut groups: Vec<(AnchorKind, AnchorKind, Vec<RegAst>)> = Vec::new();
    for Alternative { start, end, core } in alternatives {
        match groups.iter_mut().find(|(s, e, _)| (*s, *e) == (start, end)) {
            Some((_, _, cores)) => cores.push(core),
            None => groups.push((start, end, vec![core])),
        }
    }
    Ok(RegAst::Alt(
        groups
            .into_iter()
            .map(|(start, end, cores)| with_text_around(start, &RegAst::Alt(cores), end))
            .collect(),
    ))
}

fn split_alternatives(hir: &Hir, out: &mut Vec<Alternative>) -> Result<(), UncheckedReason> {
    let (mut start, mut end) = (AnchorKind::None, AnchorKind::None);
    let core = match hir.kind() {
        HirKind::Capture(cap) => return split_alternatives(&cap.sub, out),
        HirKind::Alternation(branches) => {
            return branches.iter().try_for_each(|b| split_alternatives(b, out));
        }
        HirKind::Concat(parts) => {
            let mut slice = parts.as_slice();
            while let Some((kind, rest)) = slice
                .split_first()
                .and_then(|(first, rest)| Some((leading_anchor(first)?, rest)))
            {
                start = start.and(kind);
                slice = rest;
            }
            while let Some((kind, rest)) = slice
                .split_last()
                .and_then(|(last, rest)| Some((trailing_anchor(last)?, rest)))
            {
                end = end.and(kind);
                slice = rest;
            }
            RegAst::Concat(
                slice
                    .iter()
                    .map(lower_hir_anchored)
                    .collect::<Result<_, _>>()?,
            )
        }
        HirKind::Look(look) if is_word_boundary(*look) => {
            return Err(UncheckedReason::UnsupportedRegexFeature("word-boundary"));
        }
        // Every text has a start and an end.
        HirKind::Look(_) => RegAst::Epsilon,
        _ => lower_hir_anchored(hir)?,
    };
    out.push(Alternative { start, end, core });
    Ok(())
}

/// Every text with a match of `core` between these two anchors.
fn with_text_around(start: AnchorKind, core: &RegAst, end: AnchorKind) -> RegAst {
    let any = RegAst::any_utf8_star;
    let up_to = |line_end: &str| RegAst::Concat(vec![any(), RegAst::literal(line_end)]);
    let from = |line_end: &str| RegAst::Concat(vec![RegAst::literal(line_end), any()]);
    let maybe = |text: RegAst| RegAst::Alt(vec![RegAst::Epsilon, text]);
    let without = |text: RegAst, those: RegAst| RegAst::Diff(Box::new(text), Box::new(those));

    // With `R`, a line ends at `\r`, at `\n` or at `\r\n`, but never between the
    // two. The second entry says that this is still to be ruled out.
    let lead_ins = match start {
        AnchorKind::Text => vec![(RegAst::Epsilon, false)],
        // Every line starts after a `\n`, whatever came before that.
        AnchorKind::LineLF | AnchorKind::LineLFAndCRLF => vec![(maybe(up_to("\n")), false)],
        AnchorKind::LineCRLF => vec![(maybe(up_to("\n")), false), (up_to("\r"), true)],
        AnchorKind::None => vec![(any(), false)],
    };
    let lead_outs = match end {
        AnchorKind::Text => vec![(RegAst::Epsilon, false)],
        AnchorKind::LineLF => vec![(maybe(from("\n")), false)],
        AnchorKind::LineCRLF => vec![(maybe(from("\r")), false), (from("\n"), true)],
        AnchorKind::LineLFAndCRLF => vec![(RegAst::Epsilon, false), (from("\n"), true)],
        AnchorKind::None => vec![(any(), false)],
    };
    let mut texts = Vec::new();
    for (before, ends_in_cr) in &lead_ins {
        for (after, starts_with_lf) in &lead_outs {
            let (before, core, after) = (before.clone(), core.clone(), after.clone());
            texts.push(RegAst::Concat(match (ends_in_cr, starts_with_lf) {
                (false, false) => vec![before, core, after],
                (true, false) => {
                    let rest = RegAst::Concat(vec![core, after]);
                    vec![before, without(rest, from("\n"))]
                }
                (false, true) => {
                    let rest = RegAst::Concat(vec![before, core]);
                    vec![without(rest, up_to("\r")), after]
                }
                (true, true) => {
                    let split = RegAst::Alt(vec![RegAst::Epsilon, from("\n"), up_to("\r")]);
                    vec![before, without(core, split), after]
                }
            }));
        }
    }
    RegAst::Alt(texts)
}

fn lower_hir_anchored_top(hir: &Hir) -> Result<RegAst, UncheckedReason> {
    match hir.kind() {
        HirKind::Capture(cap) => lower_hir_anchored_top(&cap.sub),
        HirKind::Alternation(branches) => {
            let mut alts = Vec::with_capacity(branches.len());
            for b in branches {
                alts.push(lower_hir_anchored_top(b)?);
            }
            Ok(RegAst::Alt(alts))
        }
        HirKind::Concat(parts) => {
            let mut slice = parts.as_slice();
            while let Some(first) = slice.first() {
                if matches!(first.kind(), HirKind::Look(Look::Start)) {
                    slice = slice.get(1..).unwrap_or(&[]);
                } else {
                    break;
                }
            }
            while let Some(last) = slice.last() {
                if matches!(last.kind(), HirKind::Look(Look::End)) {
                    slice = slice.get(..slice.len().saturating_sub(1)).unwrap_or(&[]);
                } else {
                    break;
                }
            }
            match slice {
                [] => Ok(RegAst::Epsilon),
                [only] => lower_hir_anchored_top(only),
                _ => {
                    let mut seq = Vec::with_capacity(slice.len());
                    for p in slice {
                        seq.push(lower_hir_anchored(p)?);
                    }
                    Ok(RegAst::Concat(seq))
                }
            }
        }
        HirKind::Look(Look::Start | Look::End) => Ok(RegAst::Epsilon),
        _ => lower_hir_anchored(hir),
    }
}

fn lower_hir_anchored(hir: &Hir) -> Result<RegAst, UncheckedReason> {
    match hir.kind() {
        HirKind::Empty => Ok(RegAst::Epsilon),
        HirKind::Literal(lit) => {
            if lit.0.is_empty() {
                Ok(RegAst::Epsilon)
            } else {
                Ok(RegAst::Concat(
                    lit.0
                        .iter()
                        .map(|&b| RegAst::CharSet(ByteSet::single(b)))
                        .collect(),
                ))
            }
        }
        HirKind::Class(Class::Bytes(cb)) => {
            let mut bs = ByteSet::EMPTY;
            for r in cb.iter() {
                bs = bs.union(ByteSet::range(r.start(), r.end()));
            }
            if bs.is_empty() {
                Ok(RegAst::Empty)
            } else {
                Ok(RegAst::CharSet(bs))
            }
        }
        HirKind::Class(Class::Unicode(cu)) => Ok(RegAst::CharClass(
            cu.iter().map(|r| (r.start(), r.end())).collect(),
        )),
        HirKind::Capture(cap) => lower_hir_anchored(&cap.sub),
        HirKind::Concat(parts) => {
            let mut seq = Vec::with_capacity(parts.len());
            for p in parts {
                seq.push(lower_hir_anchored(p)?);
            }
            Ok(RegAst::Concat(seq))
        }
        HirKind::Alternation(branches) => {
            let mut alts = Vec::with_capacity(branches.len());
            for b in branches {
                alts.push(lower_hir_anchored(b)?);
            }
            Ok(RegAst::Alt(alts))
        }
        HirKind::Repetition(rep) => {
            let inner = lower_hir_anchored(&rep.sub)?;
            Ok(RegAst::Repeat {
                inner: Box::new(inner),
                min: rep.min,
                max: rep.max,
            })
        }
        HirKind::Look(look) => {
            if is_word_boundary(*look) {
                Err(UncheckedReason::UnsupportedRegexFeature("word-boundary"))
            } else {
                Err(UncheckedReason::UnsupportedRegexFeature("interior-anchor"))
            }
        }
    }
}

enum ResolvedAst {
    Empty,
    Epsilon,
    CharSet(ByteSet),
    Compiled(Box<Sfa>),
    Concat(Vec<ResolvedAst>),
    Alt(Vec<ResolvedAst>),
    Repeat {
        inner: Box<ResolvedAst>,
        min: u32,
        max: Option<u32>,
    },
}

impl ResolvedAst {
    fn collect_predicates(&self, out: &mut Vec<ByteSet>) {
        match self {
            Self::Empty | Self::Epsilon => {}
            Self::CharSet(bs) => out.push(*bs),
            Self::Compiled(dfa) => out.extend_from_slice(&dfa.partition.classes),
            Self::Concat(items) | Self::Alt(items) => {
                for item in items {
                    item.collect_predicates(out);
                }
            }
            Self::Repeat { inner, .. } => inner.collect_predicates(out),
        }
    }
}

fn resolve_boolean_nodes(ast: &RegAst, max_states: usize) -> Result<ResolvedAst, UncheckedReason> {
    match ast {
        RegAst::Empty => Ok(ResolvedAst::Empty),
        RegAst::Epsilon => Ok(ResolvedAst::Epsilon),
        RegAst::CharSet(bs) => Ok(ResolvedAst::CharSet(*bs)),
        RegAst::CharClass(ranges) => Ok(ResolvedAst::Compiled(Box::new(Sfa::char_class(ranges)))),
        RegAst::Concat(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(resolve_boolean_nodes(item, max_states)?);
            }
            Ok(ResolvedAst::Concat(out))
        }
        RegAst::Alt(branches) => {
            let mut out = Vec::with_capacity(branches.len());
            for b in branches {
                out.push(resolve_boolean_nodes(b, max_states)?);
            }
            Ok(ResolvedAst::Alt(out))
        }
        RegAst::Repeat { inner, min, max } => Ok(ResolvedAst::Repeat {
            inner: Box::new(resolve_boolean_nodes(inner, max_states)?),
            min: *min,
            max: *max,
        }),
        RegAst::Inter(_, _) | RegAst::Compl(_) | RegAst::Diff(_, _) => Ok(ResolvedAst::Compiled(
            Box::new(Sfa::compile(ast, max_states)?),
        )),
    }
}

// ============================================================================
// Thompson NFA -> Subset-Construction Minterm DFA
// ============================================================================

struct Nfa {
    /// Epsilon transitions per state.
    eps: Vec<Vec<usize>>,
    /// Symbol transitions per state: `(class_id, target_state)`.
    trans: Vec<Vec<(usize, usize)>>,
}

impl Nfa {
    fn new() -> Self {
        Self {
            eps: Vec::new(),
            trans: Vec::new(),
        }
    }

    fn add_state(&mut self) -> usize {
        let id = self.eps.len();
        self.eps.push(Vec::new());
        self.trans.push(Vec::new());
        id
    }

    fn add_eps(&mut self, from: usize, to: usize) {
        if let Some(v) = self.eps.get_mut(from) {
            v.push(to);
        }
    }

    fn add_trans(&mut self, from: usize, class_id: usize, to: usize) {
        if let Some(v) = self.trans.get_mut(from) {
            v.push((class_id, to));
        }
    }

    fn build_resolved(
        &mut self,
        ast: &ResolvedAst,
        partition: &MintermPartition,
        max_states: usize,
    ) -> Result<(usize, usize), UncheckedReason> {
        if self.eps.len() > max_states * 4 {
            return Err(UncheckedReason::AutomatonStateLimit { limit: max_states });
        }
        match ast {
            ResolvedAst::Empty => {
                let s = self.add_state();
                let e = self.add_state();
                Ok((s, e))
            }
            ResolvedAst::Epsilon => {
                let s = self.add_state();
                let e = self.add_state();
                self.add_eps(s, e);
                Ok((s, e))
            }
            ResolvedAst::CharSet(bs) => {
                let s = self.add_state();
                let e = self.add_state();
                for cid in partition.matching_classes(*bs) {
                    self.add_trans(s, cid, e);
                }
                Ok((s, e))
            }
            ResolvedAst::Compiled(dfa) => {
                let base = self.eps.len();
                for _ in 0..dfa.num_states {
                    self.add_state();
                }
                let end = self.add_state();
                let dfa_classes = dfa.partition.len();
                let part_classes = partition.len();
                // Map each unified minterm class to its corresponding class in `dfa`
                let proj: Vec<usize> = (0..part_classes)
                    .map(|cid| {
                        let rep = partition
                            .classes
                            .get(cid)
                            .and_then(ByteSet::first_byte)
                            .unwrap_or(0);
                        dfa.partition.class_of(rep)
                    })
                    .collect();
                let live = dfa.states_reaching_acceptance();
                for st in 0..dfa.num_states {
                    if dfa.accept.get(st).copied().unwrap_or(false) {
                        self.add_eps(base + st, end);
                    }
                    for (cid, &dfa_cid) in proj.iter().enumerate() {
                        if let Some(&next_st) = dfa.transitions.get(st * dfa_classes + dfa_cid)
                            && live.get(next_st) == Some(&true)
                        {
                            self.add_trans(base + st, cid, base + next_st);
                        }
                    }
                }
                Ok((base + dfa.start, end))
            }
            ResolvedAst::Concat(items) => {
                if items.is_empty() {
                    return self.build_resolved(&ResolvedAst::Epsilon, partition, max_states);
                }
                let mut iter = items.iter();
                let Some(first) = iter.next() else {
                    return self.build_resolved(&ResolvedAst::Epsilon, partition, max_states);
                };
                let (start, mut curr_end) = self.build_resolved(first, partition, max_states)?;
                for item in iter {
                    let (s, e) = self.build_resolved(item, partition, max_states)?;
                    self.add_eps(curr_end, s);
                    curr_end = e;
                }
                Ok((start, curr_end))
            }
            ResolvedAst::Alt(branches) => {
                let s = self.add_state();
                let e = self.add_state();
                for branch in branches {
                    let (bs, be) = self.build_resolved(branch, partition, max_states)?;
                    self.add_eps(s, bs);
                    self.add_eps(be, e);
                }
                Ok((s, e))
            }
            ResolvedAst::Repeat { inner, min, max } => {
                if *min > MAX_REPEAT_EXPAND || max.is_some_and(|m| m > MAX_REPEAT_EXPAND) {
                    return Err(UncheckedReason::AutomatonStateLimit { limit: max_states });
                }
                let s = self.add_state();
                let mut curr = s;
                // Required `min` copies
                for _ in 0..*min {
                    let (is, ie) = self.build_resolved(inner, partition, max_states)?;
                    self.add_eps(curr, is);
                    curr = ie;
                }
                if let Some(max_val) = max {
                    if *max_val < *min {
                        // Empty language
                        let dead = self.add_state();
                        return Ok((s, dead));
                    }
                    let extra = *max_val - *min;
                    let e = self.add_state();
                    self.add_eps(curr, e);
                    for _ in 0..extra {
                        let (is, ie) = self.build_resolved(inner, partition, max_states)?;
                        self.add_eps(curr, is);
                        self.add_eps(ie, e);
                        curr = ie;
                    }
                    Ok((s, e))
                } else {
                    // Unbounded tail: inner*
                    let loop_start = self.add_state();
                    let e = self.add_state();
                    let (is, ie) = self.build_resolved(inner, partition, max_states)?;
                    self.add_eps(curr, loop_start);
                    self.add_eps(loop_start, is);
                    self.add_eps(loop_start, e);
                    self.add_eps(ie, is);
                    self.add_eps(ie, e);
                    Ok((s, e))
                }
            }
        }
    }
}

struct EpsWorkspace {
    visited: Vec<bool>,
    stack: Vec<usize>,
}

impl EpsWorkspace {
    fn new(nfa_states: usize) -> Self {
        Self {
            visited: vec![false; nfa_states],
            stack: Vec::new(),
        }
    }
}

impl Nfa {
    fn eps_closure_with(&self, seeds: &[usize], ws: &mut EpsWorkspace) -> Vec<usize> {
        let mut out = Vec::with_capacity(seeds.len());
        for &s in seeds {
            if let Some(slot) = ws.visited.get_mut(s)
                && !*slot
            {
                *slot = true;
                ws.stack.push(s);
                out.push(s);
            }
        }
        while let Some(u) = ws.stack.pop() {
            if let Some(edges) = self.eps.get(u) {
                for &v in edges {
                    if let Some(slot) = ws.visited.get_mut(v)
                        && !*slot
                    {
                        *slot = true;
                        ws.stack.push(v);
                        out.push(v);
                    }
                }
            }
        }
        for &s in &out {
            if let Some(slot) = ws.visited.get_mut(s) {
                *slot = false;
            }
        }
        out.sort_unstable();
        out
    }
}

// ============================================================================
// Sfa: Minterm-Partitioned Total Deterministic Finite Automaton
// ============================================================================

/// Minterm-partitioned total DFA over UTF-8 strings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sfa {
    partition: MintermPartition,
    num_states: usize,
    start: usize,
    accept: Vec<bool>,
    /// Flat transition table of length `num_states * partition.len()`.
    transitions: Vec<usize>,
}

/// States that witness emptiness: closed under transitions, none accepting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmptinessCertificate {
    closed: Vec<bool>,
}

impl EmptinessCertificate {
    /// Re-validate against `sfa` without trusting whoever built the set.
    ///
    /// The set has to contain the start state, contain no accepting state, and
    /// contain the target of every transition leaving it. By induction on the
    /// input no word can then reach an accepting state.
    #[must_use]
    pub fn validates(&self, sfa: &Sfa) -> bool {
        kernel::accepts_nothing(sfa.table(), &self.closed)
    }

    #[must_use]
    pub fn state_count(&self) -> usize {
        self.closed.iter().filter(|&&member| member).count()
    }
}

impl Sfa {
    fn table(&self) -> Table<'_> {
        Table {
            classes: self.partition.len(),
            class_of: &self.partition.byte_to_class,
            start: self.start,
            accept: &self.accept,
            next: &self.transitions,
        }
    }

    /// Certificate that this language is empty, or `None` when it is not.
    #[must_use]
    pub fn emptiness_certificate(&self) -> Option<EmptinessCertificate> {
        let classes = self.partition.len();
        let mut closed = vec![false; self.num_states];
        let mut stack = vec![self.start];
        while let Some(state) = stack.pop() {
            match closed.get_mut(state) {
                Some(slot) if !*slot => *slot = true,
                _ => continue,
            }
            stack.extend(
                self.transitions
                    .get(state * classes..(state + 1) * classes)
                    .unwrap_or(&[]),
            );
        }
        let certificate = EmptinessCertificate { closed };
        certificate.validates(self).then_some(certificate)
    }

    /// Empty language ($\emptyset$).
    #[must_use]
    pub fn empty() -> Self {
        Self {
            partition: MintermPartition::trivial(),
            num_states: 1,
            start: 0,
            accept: vec![false],
            transitions: vec![0],
        }
    }

    /// Epsilon language ($\{\varepsilon\}$).
    #[must_use]
    pub fn epsilon() -> Self {
        Self {
            partition: MintermPartition::trivial(),
            num_states: 2,
            start: 0,
            accept: vec![true, false],
            transitions: vec![1, 1],
        }
    }

    /// Universal valid UTF-8 language ($\Sigma_{\text{UTF-8}}^*$, cached exact 9-state RFC 3629 DFA).
    #[must_use]
    pub fn all_utf8() -> Self {
        Self::all_utf8_ref().clone()
    }

    fn all_utf8_ref() -> &'static Self {
        static ALL_UTF8_SFA: OnceLock<Sfa> = OnceLock::new();
        ALL_UTF8_SFA.get_or_init(Self::build_all_utf8)
    }

    fn build_all_utf8() -> Self {
        let preds = [
            ByteSet::range(0x00, 0x7F),
            ByteSet::range(0x80, 0x8F),
            ByteSet::range(0x90, 0x9F),
            ByteSet::range(0xA0, 0xBF),
            ByteSet::range(0xC2, 0xDF),
            ByteSet::single(0xE0),
            ByteSet::range(0xE1, 0xEC).union(ByteSet::range(0xEE, 0xEF)),
            ByteSet::single(0xED),
            ByteSet::single(0xF0),
            ByteSet::range(0xF1, 0xF3),
            ByteSet::single(0xF4),
        ];
        let partition = MintermPartition::from_predicates(&preds);
        let num_classes = partition.len();
        let num_states = 9usize;
        let dead = 8usize;
        let mut transitions = vec![dead; num_states * num_classes];

        let mut set_trans = |from: usize, bs: ByteSet, to: usize| {
            for cid in partition.matching_classes(bs) {
                if let Some(slot) = transitions.get_mut(from * num_classes + cid) {
                    *slot = to;
                }
            }
        };

        let cont = ByteSet::range(0x80, 0xBF);
        set_trans(0, ByteSet::range(0x00, 0x7F), 0);
        set_trans(0, ByteSet::range(0xC2, 0xDF), 1);
        set_trans(0, ByteSet::single(0xE0), 2);
        set_trans(
            0,
            ByteSet::range(0xE1, 0xEC).union(ByteSet::range(0xEE, 0xEF)),
            3,
        );
        set_trans(0, ByteSet::single(0xED), 4);
        set_trans(0, ByteSet::single(0xF0), 5);
        set_trans(0, ByteSet::range(0xF1, 0xF3), 6);
        set_trans(0, ByteSet::single(0xF4), 7);

        set_trans(1, cont, 0);
        set_trans(2, ByteSet::range(0xA0, 0xBF), 1);
        set_trans(3, cont, 1);
        set_trans(4, ByteSet::range(0x80, 0x9F), 1);
        set_trans(5, ByteSet::range(0x90, 0xBF), 3);
        set_trans(6, cont, 3);
        set_trans(7, ByteSet::range(0x80, 0x8F), 3);

        let mut accept = vec![false; num_states];
        if let Some(slot) = accept.get_mut(0) {
            *slot = true;
        }

        Self {
            partition,
            num_states,
            start: 0,
            accept,
            transitions,
        }
    }

    /// One character out of `ranges`, as a deterministic automaton.
    ///
    /// A class such as `\w` has hundreds of UTF-8 byte sequences. As an
    /// alternation they make subset construction explode; sharing the states
    /// that have the same remaining sequences keeps it near a hundred states.
    fn char_class(ranges: &[(char, char)]) -> Self {
        type Tails = Vec<Vec<(u8, u8)>>;
        let sequences: Tails = ranges
            .iter()
            .flat_map(|&(lo, hi)| Utf8Sequences::new(lo, hi))
            .map(|seq| seq.as_slice().iter().map(|r| (r.start, r.end)).collect())
            .collect();
        let bytes: Vec<ByteSet> = sequences
            .iter()
            .flatten()
            .map(|&(lo, hi)| ByteSet::range(lo, hi))
            .collect();
        let partition = MintermPartition::from_predicates(&bytes);

        // A state is the set of sequences still open; the empty one is dead,
        // and one holding the empty sequence accepts.
        let mut ids: FxHashMap<Tails, usize> = FxHashMap::default();
        let mut states: Vec<Tails> = vec![sequences.clone()];
        ids.insert(sequences, 0);
        let mut transitions = Vec::new();
        let mut accept = Vec::new();
        let mut next = 0;
        while let Some(open) = states.get(next).cloned() {
            next += 1;
            accept.push(open.iter().any(Vec::is_empty));
            for class in &partition.classes {
                let mut tails: Tails = class.first_byte().map_or_else(Vec::new, |byte| {
                    open.iter()
                        .filter_map(|seq| seq.split_first())
                        .filter(|((lo, hi), _)| (*lo..=*hi).contains(&byte))
                        .map(|(_, tail)| tail.to_vec())
                        .collect()
                });
                tails.sort_unstable();
                tails.dedup();
                let fresh = states.len();
                let id = *ids.entry(tails).or_insert_with_key(|tails| {
                    states.push(tails.clone());
                    fresh
                });
                transitions.push(id);
            }
        }
        Self {
            partition,
            num_states: accept.len(),
            start: 0,
            accept,
            transitions,
        }
        .minimize()
    }

    /// Exact literal string SFA (`{s}`).
    pub fn literal(s: &str) -> Self {
        if s.is_empty() {
            return Self::epsilon();
        }
        let bytes = s.as_bytes();
        let preds: Vec<ByteSet> = bytes.iter().map(|&b| ByteSet::single(b)).collect();
        let partition = MintermPartition::from_predicates(&preds);
        let num_classes = partition.len();
        let num_states = bytes.len() + 2; // 0..=len plus dead state
        let dead = bytes.len() + 1;
        let mut transitions = vec![dead; num_states * num_classes];
        for (i, &b) in bytes.iter().enumerate() {
            let cid = partition.class_of(b);
            if let Some(slot) = transitions.get_mut(i * num_classes + cid) {
                *slot = i + 1;
            }
        }
        let mut accept = vec![false; num_states];
        if let Some(slot) = accept.get_mut(bytes.len()) {
            *slot = true;
        }
        Self {
            partition,
            num_states,
            start: 0,
            accept,
            transitions,
        }
    }

    /// Compile an arbitrary [`RegAst`] (including nested `Inter`, `Compl`, `Diff`)
    /// into a minterm-partitioned DFA capped at `max_states`.
    pub fn compile(ast: &RegAst, max_states: usize) -> Result<Self, UncheckedReason> {
        match ast {
            RegAst::Empty => Ok(Self::empty()),
            RegAst::Epsilon => Ok(Self::epsilon()),
            RegAst::Inter(a, b) => {
                let da = Self::compile(a, max_states)?;
                let db = Self::compile(b, max_states)?;
                da.intersect(&db, max_states)
            }
            RegAst::Compl(inner) => {
                let d = Self::compile(inner, max_states)?;
                d.complement(max_states)
            }
            RegAst::Diff(a, b) => {
                let da = Self::compile(a, max_states)?;
                let db = Self::compile(b, max_states)?;
                da.difference(&db, max_states)
            }
            _ => Self::compile_resolved(&resolve_boolean_nodes(ast, max_states)?, max_states),
        }
    }

    fn compile_resolved(
        resolved: &ResolvedAst,
        max_states: usize,
    ) -> Result<Self, UncheckedReason> {
        let mut preds = Vec::new();
        resolved.collect_predicates(&mut preds);
        let partition = MintermPartition::from_predicates(&preds);
        let mut nfa = Nfa::new();
        let (nfa_start, nfa_accept) = nfa.build_resolved(resolved, &partition, max_states)?;
        Self::determinize(&nfa, nfa_start, nfa_accept, partition, max_states)
    }

    /// The deterministic form of `nfa`, returned only when
    /// `kernel::accepts_the_words_of` confirms it.
    fn determinize(
        nfa: &Nfa,
        nfa_start: usize,
        nfa_accept: usize,
        partition: MintermPartition,
        max_states: usize,
    ) -> Result<Self, UncheckedReason> {
        let num_classes = partition.len();
        let mut eps_ws = EpsWorkspace::new(nfa.eps.len());
        let start_set = nfa.eps_closure_with(&[nfa_start], &mut eps_ws);

        let mut state_map: FxHashMap<Vec<usize>, usize> = FxHashMap::default();
        let mut worklist: VecDeque<(usize, Vec<usize>)> = VecDeque::new();
        let mut accept: Vec<bool> = Vec::new();
        let mut transitions: Vec<usize> = Vec::new();

        state_map.insert(start_set.clone(), 0);
        // What each state stands for, for the check at the end.
        let mut sets = vec![start_set.clone()];
        accept.push(start_set.binary_search(&nfa_accept).is_ok());
        transitions.resize(num_classes, 0);
        worklist.push_back((0, start_set));

        let mut moves: Vec<Vec<usize>> = vec![Vec::new(); num_classes];

        while let Some((dfa_id, nfa_set)) = worklist.pop_front() {
            for targets in &mut moves {
                targets.clear();
            }
            for &(class, target) in nfa_set.iter().filter_map(|&u| nfa.trans.get(u)).flatten() {
                if let Some(targets) = moves.get_mut(class) {
                    targets.push(target);
                }
            }
            for (cid, move_buf) in moves.iter().enumerate() {
                let next_set = if move_buf.is_empty() {
                    Vec::new()
                } else {
                    nfa.eps_closure_with(move_buf, &mut eps_ws)
                };

                let next_id = if let Some(&existing) = state_map.get(&next_set) {
                    existing
                } else {
                    let id = accept.len();
                    if id >= max_states {
                        return Err(UncheckedReason::AutomatonStateLimit { limit: max_states });
                    }
                    state_map.insert(next_set.clone(), id);
                    sets.push(next_set.clone());
                    accept.push(next_set.binary_search(&nfa_accept).is_ok());
                    transitions.resize((id + 1) * num_classes, 0);
                    worklist.push_back((id, next_set));
                    id
                };

                if let Some(slot) = transitions.get_mut(dfa_id * num_classes + cid) {
                    *slot = next_id;
                }
            }
        }

        let num_states = accept.len();
        let dfa = Self {
            partition,
            num_states,
            start: 0,
            accept,
            transitions,
        };
        let graph = Graph {
            start: nfa_start,
            accept: nfa_accept,
            free: &nfa.eps,
            moves: &nfa.trans,
        };
        if !kernel::accepts_the_words_of(dfa.table(), graph, &sets) {
            return Err(UncheckedReason::ResultNotConfirmed {
                what: "the automaton of a pattern",
            });
        }
        if dfa.num_states > 16 {
            Ok(dfa.minimize())
        } else {
            Ok(dfa)
        }
    }

    /// Number of states in this DFA.
    #[must_use]
    pub const fn state_count(&self) -> usize {
        self.num_states
    }

    /// Number of minterm equivalence classes in this DFA's alphabet.
    #[must_use]
    pub fn minterm_count(&self) -> usize {
        self.partition.len()
    }

    /// Whether `input` is in the language.
    #[must_use]
    pub fn accepts(&self, input: &str) -> bool {
        kernel::accepts(self.table(), input.as_bytes()).unwrap_or(false)
    }

    /// Exact emptiness check: returns `true` iff $L(\text{self}) = \emptyset$.
    ///
    /// Decided by a certificate, so a wrong search can only answer "not empty".
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.emptiness_certificate().is_some()
    }

    /// Languages over request targets: `path` or `path?query`, starting with `/`.
    ///
    /// Whitespace, control characters and `#` cannot occur in either part.
    pub fn valid_request_lines() -> Result<Self, UncheckedReason> {
        static LINES: OnceLock<Result<Sfa, UncheckedReason>> = OnceLock::new();
        LINES
            .get_or_init(|| {
                Self::compile(
                    &RegAst::Concat(vec![
                        request_path_ast(),
                        RegAst::Alt(vec![
                            RegAst::Epsilon,
                            RegAst::Concat(vec![
                                RegAst::literal("?"),
                                RegAst::Repeat {
                                    inner: Box::new(utf8_char_without(&line_excluded_bytes())),
                                    min: 0,
                                    max: None,
                                },
                            ]),
                        ]),
                    ]),
                    DEFAULT_MAX_DFA_STATES,
                )
            })
            .clone()
    }

    fn valid_request_paths() -> Result<Self, UncheckedReason> {
        static PATHS: OnceLock<Result<Sfa, UncheckedReason>> = OnceLock::new();
        PATHS
            .get_or_init(|| Self::compile(&request_path_ast(), DEFAULT_MAX_DFA_STATES))
            .clone()
    }

    /// Request lines matched by a URL pattern whose own language is `self`.
    ///
    /// The matcher tests a pattern against the bare path and, when there is a
    /// query, against `path?query` too, so a line matches when either does.
    /// `whole_line` is off for the patterns that only ever see the path.
    pub fn matching_request_lines(
        &self,
        whole_line: bool,
        max_states: usize,
    ) -> Result<Self, UncheckedReason> {
        let lines = Self::valid_request_lines()?;
        let whole = if whole_line {
            self.intersect(&lines, max_states)?
        } else {
            Self::empty()
        };
        let paths = self.intersect(&Self::valid_request_paths()?, max_states)?;
        if paths.is_empty() {
            return Ok(whole);
        }
        let any_query = paths.followed_by(
            &RegAst::Alt(vec![
                RegAst::Epsilon,
                RegAst::Concat(vec![RegAst::literal("?"), RegAst::any_utf8_star()]),
            ]),
            max_states,
        )?;
        whole.union(&any_query.intersect(&lines, max_states)?, max_states)
    }

    /// Concatenation of this language with the one `tail` denotes.
    pub fn followed_by(&self, tail: &RegAst, max_states: usize) -> Result<Self, UncheckedReason> {
        let resolved = ResolvedAst::Concat(vec![
            ResolvedAst::Compiled(Box::new(self.clone())),
            resolve_boolean_nodes(tail, max_states)?,
        ]);
        Self::compile_resolved(&resolved, max_states)
    }

    /// Up to `limit` accepted words, shortest first, one per path through the
    /// automaton's byte classes.
    #[must_use]
    pub fn sample_words(&self, limit: usize) -> Vec<String> {
        let classes = self.partition.len();
        let live = self.states_reaching_acceptance();
        let mut words = Vec::new();
        let mut queue: VecDeque<(usize, Vec<u8>)> = VecDeque::from([(self.start, Vec::new())]);
        let mut expansions = limit.saturating_mul(64);
        while let Some((state, word)) = queue.pop_front() {
            if live.get(state) != Some(&true) {
                continue;
            }
            if self.accept.get(state) == Some(&true)
                && let Ok(text) = String::from_utf8(word.clone())
            {
                words.push(text);
                if words.len() >= limit {
                    break;
                }
            }
            if expansions == 0 {
                continue;
            }
            expansions -= 1;
            for class in 0..classes {
                let Some(&next) = self.transitions.get(state * classes + class) else {
                    continue;
                };
                if live.get(next) == Some(&true)
                    && let Some(byte) = self
                        .partition
                        .classes
                        .get(class)
                        .and_then(|set| set.preferred_witness_byte(&ByteSet::EMPTY))
                {
                    let mut extended = word.clone();
                    extended.push(byte);
                    queue.push_back((next, extended));
                }
            }
        }
        words
    }

    /// Every word of a finite language with at most `limit` of them.
    #[must_use]
    pub fn finite_words(&self, limit: usize) -> Option<Vec<String>> {
        let classes = self.partition.len();
        let live = self.states_reaching_acceptance();
        let mut words = Vec::new();
        let mut stack: Vec<(usize, Vec<u8>)> = vec![(self.start, Vec::new())];
        while let Some((state, word)) = stack.pop() {
            if live.get(state) != Some(&true) {
                continue;
            }
            // A live path longer than the state count repeats a state, which
            // makes the language infinite.
            if word.len() > self.num_states {
                return None;
            }
            if self.accept.get(state) == Some(&true) {
                words.push(String::from_utf8(word.clone()).ok()?);
            }
            for class in 0..classes {
                let next = *self.transitions.get(state * classes + class)?;
                if live.get(next) != Some(&true) {
                    continue;
                }
                let set = self.partition.classes.get(class)?;
                for byte in (0..=u8::MAX).filter(|&b| set.contains(b)) {
                    let mut extended = word.clone();
                    extended.push(byte);
                    stack.push((next, extended));
                }
            }
            if words.len() + stack.len() > limit.saturating_mul(4) {
                return None;
            }
        }
        (words.len() <= limit).then_some(words)
    }

    fn states_reaching_acceptance(&self) -> Vec<bool> {
        let classes = self.partition.len();
        let mut incoming: Vec<Vec<usize>> = vec![Vec::new(); self.num_states];
        for state in 0..self.num_states {
            for &next in self
                .transitions
                .get(state * classes..(state + 1) * classes)
                .unwrap_or(&[])
            {
                if let Some(sources) = incoming.get_mut(next) {
                    sources.push(state);
                }
            }
        }
        let mut live = self.accept.clone();
        let mut stack: Vec<usize> = (0..self.num_states)
            .filter(|&state| live.get(state) == Some(&true))
            .collect();
        while let Some(state) = stack.pop() {
            for &source in incoming.get(state).map_or(&[][..], Vec::as_slice) {
                if let Some(slot) = live.get_mut(source)
                    && !*slot
                {
                    *slot = true;
                    stack.push(source);
                }
            }
        }
        live
    }

    /// Exact complement over valid UTF-8 strings: $\Sigma_{\text{UTF-8}}^* \setminus L(\text{self})$.
    pub fn complement(&self, max_states: usize) -> Result<Self, UncheckedReason> {
        // Words that are not UTF-8 belong to neither language.
        self.product(Self::all_utf8_ref(), Combine::OnlySecond, max_states)
    }

    /// Hopcroft DFA state minimization with minterm column compaction.
    ///
    /// Computes the unique minimal total DFA recognizing the exact same language
    /// $L(\text{self})$, and merges minterm classes with identical transition columns.
    ///
    /// Returned only when `kernel::accepts_the_same` confirms it, or this
    /// automaton is returned as it is.
    #[must_use]
    pub fn minimize(&self) -> Self {
        let (small, image) = self.merge_equal_states();
        let confirmed = kernel::accepts_the_same(self.table(), small.table(), &image);
        debug_assert!(confirmed, "a minimised automaton differs from its source");
        if confirmed { small } else { self.clone() }
    }

    /// The smallest automaton, and the state of it that each state here became.
    fn merge_equal_states(&self) -> (Self, Vec<usize>) {
        let num_classes = self.partition.len();
        if self.num_states <= 1 || num_classes == 0 {
            return (self.clone(), (0..self.num_states).collect());
        }

        // 1. Reachability pass from `self.start`.
        let mut old_to_reach: Vec<Option<usize>> = vec![None; self.num_states];
        let mut reachable: Vec<usize> = Vec::with_capacity(self.num_states);
        let mut bfs = VecDeque::new();
        if let Some(slot) = old_to_reach.get_mut(self.start) {
            *slot = Some(0);
        }
        reachable.push(self.start);
        bfs.push_back(self.start);

        while let Some(u) = bfs.pop_front() {
            for cid in 0..num_classes {
                if let Some(&v) = self.transitions.get(u * num_classes + cid)
                    && let Some(slot) = old_to_reach.get_mut(v)
                    && slot.is_none()
                {
                    let rid = reachable.len();
                    *slot = Some(rid);
                    reachable.push(v);
                    bfs.push_back(v);
                }
            }
        }

        let image_of = |new_state: &dyn Fn(usize) -> usize| -> Vec<usize> {
            old_to_reach
                .iter()
                .map(|reached| reached.map_or(usize::MAX, new_state))
                .collect()
        };

        let r_count = reachable.len();
        let mut accepting = Vec::new();
        let mut non_accepting = Vec::new();
        for (rid, &old_s) in reachable.iter().enumerate() {
            if self.accept.get(old_s).copied().unwrap_or(false) {
                accepting.push(rid);
            } else {
                non_accepting.push(rid);
            }
        }

        if accepting.is_empty() {
            return (Self::empty(), image_of(&|_| 0));
        }
        if non_accepting.is_empty() {
            let everything = Self {
                partition: MintermPartition::trivial(),
                num_states: 1,
                start: 0,
                accept: vec![true],
                transitions: vec![0],
            };
            return (everything, image_of(&|_| 0));
        }

        // 2. Build compact transition table + inverse adjacency over reachable states.
        let mut r_trans = vec![0usize; r_count * num_classes];
        let mut inv: Vec<Vec<usize>> = vec![Vec::new(); r_count * num_classes];
        for (u, &old_u) in reachable.iter().enumerate() {
            for cid in 0..num_classes {
                let old_v = self
                    .transitions
                    .get(old_u * num_classes + cid)
                    .copied()
                    .unwrap_or(self.start);
                let v = old_to_reach.get(old_v).copied().flatten().unwrap_or(0);
                if let Some(slot) = r_trans.get_mut(u * num_classes + cid) {
                    *slot = v;
                }
                if let Some(preds) = inv.get_mut(v * num_classes + cid) {
                    preds.push(u);
                }
            }
        }

        // 3. Hopcroft partition refinement.
        let mut state_block = vec![0usize; r_count];
        for &s in &non_accepting {
            if let Some(slot) = state_block.get_mut(s) {
                *slot = 1;
            }
        }
        let initial_smaller = usize::from(non_accepting.len() < accepting.len());
        let mut blocks: Vec<Vec<usize>> = vec![accepting, non_accepting];
        let mut worklist: Vec<usize> = vec![initial_smaller];
        let mut seen_stamp: Vec<u32> = vec![0; r_count];
        let mut stamp: u32 = 0;
        let mut block_hits: Vec<Vec<usize>> = vec![Vec::new(); 2];
        let mut touched_blocks: Vec<usize> = Vec::new();

        while let Some(splitter_id) = worklist.pop() {
            let splitter = blocks.get(splitter_id).cloned().unwrap_or_default();
            for cid in 0..num_classes {
                if stamp == u32::MAX {
                    seen_stamp.fill(0);
                    stamp = 1;
                } else {
                    stamp += 1;
                }
                touched_blocks.clear();

                for &target in &splitter {
                    if let Some(preds) = inv.get(target * num_classes + cid) {
                        for &pred in preds {
                            if let Some(st_slot) = seen_stamp.get_mut(pred)
                                && *st_slot != stamp
                            {
                                *st_slot = stamp;
                                let b = state_block.get(pred).copied().unwrap_or(0);
                                if let Some(hits) = block_hits.get_mut(b) {
                                    if hits.is_empty() {
                                        touched_blocks.push(b);
                                    }
                                    hits.push(pred);
                                }
                            }
                        }
                    }
                }

                for &b in &touched_blocks {
                    let Some(in_x) = block_hits.get_mut(b).map(std::mem::take) else {
                        continue;
                    };
                    let b_len = blocks.get(b).map_or(0, Vec::len);
                    if in_x.len() < b_len {
                        let out_x: Vec<usize> = blocks.get(b).map_or_default(|members| {
                            members
                                .iter()
                                .copied()
                                .filter(|&s| seen_stamp.get(s).copied().unwrap_or(0) != stamp)
                                .collect()
                        });

                        // Keep the larger half in `b` and move the smaller half to `new_b`.
                        // Pushing `new_b` satisfies Hopcroft's worklist invariant whether or
                        // not `b` was already queued.
                        let (keep, split_off) = if in_x.len() <= out_x.len() {
                            (out_x, in_x)
                        } else {
                            (in_x, out_x)
                        };
                        let new_b = blocks.len();
                        if let Some(slot) = blocks.get_mut(b) {
                            *slot = keep;
                        }
                        for &s in &split_off {
                            if let Some(sb) = state_block.get_mut(s) {
                                *sb = new_b;
                            }
                        }
                        blocks.push(split_off);
                        block_hits.push(Vec::new());
                        worklist.push(new_b);
                    }
                }
            }
        }

        // 4. Reconstruct minimized DFA with start block assigned state ID `0`.
        let num_blocks = blocks.len();
        let start_block = state_block.first().copied().unwrap_or(0);
        let mut block_to_new = vec![0usize; num_blocks];
        let mut next_id = 1usize;
        for (b, slot) in block_to_new.iter_mut().enumerate() {
            if b == start_block {
                *slot = 0;
            } else {
                *slot = next_id;
                next_id += 1;
            }
        }

        let mut new_accept = vec![false; num_blocks];
        let mut new_transitions = vec![0usize; num_blocks * num_classes];
        for (b, members) in blocks.iter().enumerate() {
            let Some(&rep) = members.first() else {
                continue;
            };
            let new_u = block_to_new.get(b).copied().unwrap_or(0);
            let old_rep = reachable.get(rep).copied().unwrap_or(self.start);
            if let Some(slot) = new_accept.get_mut(new_u) {
                *slot = self.accept.get(old_rep).copied().unwrap_or(false);
            }
            for cid in 0..num_classes {
                let target_r = r_trans.get(rep * num_classes + cid).copied().unwrap_or(0);
                let target_b = state_block.get(target_r).copied().unwrap_or(0);
                let new_v = block_to_new.get(target_b).copied().unwrap_or(0);
                if let Some(slot) = new_transitions.get_mut(new_u * num_classes + cid) {
                    *slot = new_v;
                }
            }
        }

        // 5. Compact minterm classes with identical transition columns.
        let mut col_map: FxHashMap<Vec<usize>, usize> = FxHashMap::default();
        let mut merged_classes: Vec<ByteSet> = Vec::new();
        let mut rep_cids: Vec<usize> = Vec::new();
        for cid in 0..num_classes {
            let mut col = Vec::with_capacity(num_blocks);
            for st in 0..num_blocks {
                col.push(
                    new_transitions
                        .get(st * num_classes + cid)
                        .copied()
                        .unwrap_or(0),
                );
            }
            let cls_bs = self
                .partition
                .classes
                .get(cid)
                .copied()
                .unwrap_or(ByteSet::EMPTY);
            if let Some(&merged_cid) = col_map.get(&col) {
                if let Some(slot) = merged_classes.get_mut(merged_cid) {
                    *slot = slot.union(cls_bs);
                }
            } else {
                let merged_cid = merged_classes.len();
                col_map.insert(col, merged_cid);
                merged_classes.push(cls_bs);
                rep_cids.push(cid);
            }
        }

        let compact_num_classes = merged_classes.len();
        let mut byte_to_class = [0u8; 256];
        for (mcid, cls) in merged_classes.iter().enumerate() {
            let mcid_u8 = u8::try_from(mcid).unwrap_or(0);
            for b in 0u8..=255u8 {
                if cls.contains(b)
                    && let Some(slot) = byte_to_class.get_mut(usize::from(b))
                {
                    *slot = mcid_u8;
                }
            }
        }
        let mut compact_transitions = vec![0usize; num_blocks * compact_num_classes];
        for st in 0..num_blocks {
            for (mcid, &orig_cid) in rep_cids.iter().enumerate() {
                let target = new_transitions
                    .get(st * num_classes + orig_cid)
                    .copied()
                    .unwrap_or(0);
                if let Some(slot) = compact_transitions.get_mut(st * compact_num_classes + mcid) {
                    *slot = target;
                }
            }
        }

        let image = image_of(&|reached| {
            state_block
                .get(reached)
                .and_then(|&block| block_to_new.get(block))
                .copied()
                .unwrap_or(usize::MAX)
        });
        let small = Self {
            partition: MintermPartition {
                classes: merged_classes,
                byte_to_class: Box::new(byte_to_class),
            },
            num_states: num_blocks,
            start: 0,
            accept: new_accept,
            transitions: compact_transitions,
        };
        (small, image)
    }

    /// Exact intersection: $L(\text{self}) \cap L(\text{other})$.
    pub fn intersect(&self, other: &Self, max_states: usize) -> Result<Self, UncheckedReason> {
        self.product(other, Combine::Both, max_states)
    }

    /// Exact union: $L(\text{self}) \cup L(\text{other})$.
    pub fn union(&self, other: &Self, max_states: usize) -> Result<Self, UncheckedReason> {
        self.product(other, Combine::Either, max_states)
    }

    /// Exact set difference: $L(\text{self}) \setminus L(\text{other})$.
    pub fn difference(&self, other: &Self, max_states: usize) -> Result<Self, UncheckedReason> {
        self.product(other, Combine::OnlyFirst, max_states)
    }

    /// Exact language inclusion: $L(\text{self}) \subseteq L(\text{other}) \iff L(\text{self}) \setminus L(\text{other}) = \emptyset$.
    pub fn is_subset_of(&self, other: &Self, max_states: usize) -> Result<bool, UncheckedReason> {
        Ok(self.difference(other, max_states)?.is_empty())
    }

    /// Check whether this DFA accepts every valid UTF-8 string.
    pub fn is_universal(&self, max_states: usize) -> Result<bool, UncheckedReason> {
        Ok(self.complement(max_states)?.is_empty())
    }

    /// The automaton for both languages together. What the search below builds is
    /// returned only when `kernel::combines` confirms it.
    fn product(
        &self,
        other: &Self,
        how: Combine,
        max_states: usize,
    ) -> Result<Self, UncheckedReason> {
        // Refine the combined minterm partition so every combined class maps to a unique
        // class in `self` and a unique class in `other`.
        let mut combined_preds = Vec::with_capacity(self.partition.len() + other.partition.len());
        combined_preds.extend_from_slice(&self.partition.classes);
        combined_preds.extend_from_slice(&other.partition.classes);
        let partition = MintermPartition::from_predicates(&combined_preds);
        let num_classes = partition.len();

        // Precompute class projection tables for O(1) lookup inside BFS.
        let mut proj_a = Vec::with_capacity(num_classes);
        let mut proj_b = Vec::with_capacity(num_classes);
        for cls in &partition.classes {
            let rep = cls.first_byte().unwrap_or(0);
            proj_a.push(self.partition.class_of(rep));
            proj_b.push(other.partition.class_of(rep));
        }

        let a_classes = self.partition.len();
        let b_classes = other.partition.len();

        let mut pair_to_id: FxHashMap<(usize, usize), usize> = FxHashMap::default();
        let mut worklist: VecDeque<(usize, usize, usize)> = VecDeque::new();
        let mut accept = Vec::new();
        let mut transitions = Vec::new();

        let start_pair = (self.start, other.start);
        let start_acc = kernel::combine(
            how,
            self.accept.get(self.start).copied().unwrap_or(false),
            other.accept.get(other.start).copied().unwrap_or(false),
        );
        pair_to_id.insert(start_pair, 0);
        let mut pairs = vec![start_pair];
        accept.push(start_acc);
        transitions.resize(num_classes, 0);
        worklist.push_back((0, start_pair.0, start_pair.1));

        while let Some((pid, sa, sb)) = worklist.pop_front() {
            for cid in 0..num_classes {
                let ca = proj_a.get(cid).copied().unwrap_or(0);
                let cb = proj_b.get(cid).copied().unwrap_or(0);
                let na = self
                    .transitions
                    .get(sa * a_classes + ca)
                    .copied()
                    .unwrap_or(0);
                let nb = other
                    .transitions
                    .get(sb * b_classes + cb)
                    .copied()
                    .unwrap_or(0);
                let next_pair = (na, nb);

                let next_id = if let Some(&existing) = pair_to_id.get(&next_pair) {
                    existing
                } else {
                    let id = accept.len();
                    if id >= max_states {
                        return Err(UncheckedReason::AutomatonStateLimit { limit: max_states });
                    }
                    let acc = kernel::combine(
                        how,
                        self.accept.get(na).copied().unwrap_or(false),
                        other.accept.get(nb).copied().unwrap_or(false),
                    );
                    pair_to_id.insert(next_pair, id);
                    pairs.push(next_pair);
                    accept.push(acc);
                    transitions.resize((id + 1) * num_classes, 0);
                    worklist.push_back((id, na, nb));
                    id
                };

                if let Some(slot) = transitions.get_mut(pid * num_classes + cid) {
                    *slot = next_id;
                }
            }
        }

        let num_states = accept.len();
        let dfa = Self {
            partition,
            num_states,
            start: 0,
            accept,
            transitions,
        };
        if !kernel::combines(dfa.table(), self.table(), other.table(), how, &pairs) {
            return Err(UncheckedReason::ResultNotConfirmed {
                what: "a combination of two automata",
            });
        }
        if dfa.num_states > 16 {
            Ok(dfa.minimize())
        } else {
            Ok(dfa)
        }
    }

    /// BFS shortest-witness extraction preferring printable ASCII bytes.
    #[must_use]
    pub fn shortest_witness(&self) -> Option<String> {
        self.shortest_witness_avoiding(ByteSet::EMPTY)
    }

    /// BFS shortest-witness extraction preferring printable ASCII bytes not in `avoid`.
    #[must_use]
    pub fn shortest_witness_avoiding(&self, avoid: ByteSet) -> Option<String> {
        let num_classes = self.partition.len();
        // Order classes so printable-ASCII classes (excluding avoided bytes) are visited first.
        let mut class_order: Vec<usize> = (0..num_classes).collect();
        class_order.sort_by_key(|&cid| {
            let cls = self
                .partition
                .classes
                .get(cid)
                .copied()
                .unwrap_or(ByteSet::EMPTY);
            let clean = cls.difference(avoid);
            if clean.has_printable_ascii() {
                0u8
            } else if cls.has_printable_ascii() {
                1u8
            } else if cls.has_ascii() {
                2u8
            } else {
                3u8
            }
        });

        let mut visited = vec![false; self.num_states];
        let mut parent: Vec<Option<(usize, u8)>> = vec![None; self.num_states];
        let mut queue = VecDeque::new();

        if let Some(v) = visited.get_mut(self.start) {
            *v = true;
        }
        queue.push_back(self.start);

        let mut found_accept: Option<usize> = None;

        while let Some(u) = queue.pop_front() {
            if self.accept.get(u).copied().unwrap_or(false) {
                found_accept = Some(u);
                break;
            }
            for &cid in &class_order {
                let Some(&next) = self.transitions.get(u * num_classes + cid) else {
                    continue;
                };
                if visited.get(next).copied().unwrap_or(true) {
                    continue;
                }
                let Some(byte) = self
                    .partition
                    .classes
                    .get(cid)
                    .and_then(|cls| cls.preferred_witness_byte(&avoid))
                else {
                    continue;
                };
                if let Some(v) = visited.get_mut(next) {
                    *v = true;
                }
                if let Some(p) = parent.get_mut(next) {
                    *p = Some((u, byte));
                }
                queue.push_back(next);
            }
        }

        let mut cur = found_accept?;
        let mut bytes = Vec::new();
        while let Some((prev, b)) = parent.get(cur).copied().flatten() {
            bytes.push(b);
            cur = prev;
        }
        bytes.reverse();
        String::from_utf8(bytes).ok()
    }

    // ------------------------------------------------------------------------
    // Ferrimock Pattern Lowering Constructors
    // ------------------------------------------------------------------------

    /// Compile a Rust regex pattern (unanchored semantics matching `regex::Regex::is_match`).
    pub fn from_regex(pattern: &str, max_states: usize) -> Result<Self, UncheckedReason> {
        let ast = RegAst::from_regex(pattern)?;
        Self::compile(&ast, max_states)
    }

    /// Compile an anchored Rust regex pattern (full-string semantics).
    pub fn from_anchored_regex(pattern: &str, max_states: usize) -> Result<Self, UncheckedReason> {
        let ast = RegAst::from_anchored_regex(pattern)?;
        Self::compile(&ast, max_states)
    }

    /// Compile a `globset` glob pattern (default `literal_separator = false` semantics).
    pub fn from_glob(pattern: &str, max_states: usize) -> Result<Self, UncheckedReason> {
        let ast = RegAst::from_glob(pattern)?;
        Self::compile(&ast, max_states)
    }

    /// Compile a [`UrlPattern`] into an exact path language SFA.
    ///
    /// Note: For `UrlPattern::Exact(s)` containing `?query`, this returns the
    /// exact full string `s`; callers separating path and query can inspect
    /// `s.split_once('?')` first.
    pub fn from_url_pattern(
        pattern: &UrlPattern,
        max_states: usize,
    ) -> Result<Self, UncheckedReason> {
        match pattern {
            UrlPattern::Exact(s) => Ok(Self::literal(s)),
            UrlPattern::Prefix(prefix) => {
                let ast = RegAst::Concat(vec![RegAst::literal(prefix), RegAst::any_utf8_star()]);
                Self::compile(&ast, max_states)
            }
            UrlPattern::Suffix(suffix) => {
                let ast = RegAst::Concat(vec![RegAst::any_utf8_star(), RegAst::literal(suffix)]);
                Self::compile(&ast, max_states)
            }
            UrlPattern::Regex(re) | UrlPattern::HrefRegex(re) => {
                Self::from_regex(re.as_str(), max_states)
            }
            UrlPattern::Glob(gm) => {
                Self::compile(&RegAst::from_compiled_glob(gm.glob())?, max_states)
            }
        }
    }

    /// Compile a [`UrlPattern`] into a path-only SFA (stripping embedded `?query` on `Exact`).
    pub fn from_url_path_pattern(
        pattern: &UrlPattern,
        max_states: usize,
    ) -> Result<Self, UncheckedReason> {
        match pattern {
            UrlPattern::Exact(s) => {
                let path = s.split('?').next().unwrap_or(s.as_str());
                Ok(Self::literal(path))
            }
            other => Self::from_url_pattern(other, max_states),
        }
    }

    /// Compile a [`HostMatcher`] into an exact normalized-host language SFA.
    pub fn from_host_matcher(
        matcher: &HostMatcher,
        max_states: usize,
    ) -> Result<Self, UncheckedReason> {
        let ast = host_matcher_to_ast(matcher)?;
        Self::compile(&ast, max_states)
    }

    /// Compile an [`McpPattern`] (exact, glob, regex, or RFC 6570 URI template).
    pub fn from_mcp_pattern(
        pattern: &McpPattern,
        max_states: usize,
    ) -> Result<Self, UncheckedReason> {
        match pattern {
            McpPattern::Exact(s) => Ok(Self::literal(s)),
            McpPattern::Glob(gm) => {
                Self::compile(&RegAst::from_compiled_glob(gm.glob())?, max_states)
            }
            McpPattern::Regex(re) | McpPattern::UriTemplate { regex: re, .. } => {
                Self::from_regex(re.as_str(), max_states)
            }
        }
    }

    /// Compile an [`AiStringPattern`] (exact, glob, or regex).
    pub fn from_ai_string_pattern(
        pattern: &AiStringPattern,
        max_states: usize,
    ) -> Result<Self, UncheckedReason> {
        match pattern {
            AiStringPattern::Exact(s) => Ok(Self::literal(s)),
            AiStringPattern::Glob(gm) => {
                Self::compile(&RegAst::from_compiled_glob(gm.glob())?, max_states)
            }
            AiStringPattern::Regex(re) => Self::from_regex(re.as_str(), max_states),
        }
    }

    /// Compile an [`AiTextPattern`] (case-insensitive contains, exact, or regex).
    pub fn from_ai_text_pattern(
        pattern: &AiTextPattern,
        max_states: usize,
    ) -> Result<Self, UncheckedReason> {
        match pattern {
            AiTextPattern::Exact(s) => Ok(Self::literal(s)),
            AiTextPattern::Regex(re) => Self::from_regex(re.as_str(), max_states),
            AiTextPattern::Contains(needle) => {
                let ast = RegAst::Concat(vec![
                    RegAst::any_utf8_star(),
                    RegAst::ci_ascii_literal(needle),
                    RegAst::any_utf8_star(),
                ]);
                Self::compile(&ast, max_states)
            }
        }
    }

    /// Compile a JSON Schema string length constraint (`minLength` / `maxLength`)
    /// over ASCII-safe UTF-8 characters.
    pub fn from_length_bounds(
        min_len: Option<usize>,
        max_len: Option<usize>,
        max_states: usize,
    ) -> Result<Self, UncheckedReason> {
        let min = u32::try_from(min_len.unwrap_or(0))
            .map_err(|_| UncheckedReason::AutomatonStateLimit { limit: max_states })?;
        let max = match max_len {
            Some(m) => Some(
                u32::try_from(m)
                    .map_err(|_| UncheckedReason::AutomatonStateLimit { limit: max_states })?,
            ),
            None => None,
        };
        let ast = RegAst::Repeat {
            inner: Box::new(RegAst::any_utf8_char()),
            min,
            max,
        };
        Self::compile(&ast, max_states)
    }
}

fn line_excluded_bytes() -> ByteSet {
    let mut set = ByteSet::range(0x00, 0x20);
    set.insert(0x7F);
    set.insert(b'#');
    set
}

/// One UTF-8 character that is not one of the ASCII bytes in `excluded`.
fn utf8_char_without(excluded: &ByteSet) -> RegAst {
    RegAst::Diff(
        Box::new(RegAst::any_utf8_char()),
        Box::new(RegAst::CharSet(*excluded)),
    )
}

fn request_path_ast() -> RegAst {
    let mut excluded = line_excluded_bytes();
    excluded.insert(b'?');
    RegAst::Concat(vec![
        RegAst::literal("/"),
        RegAst::Repeat {
            inner: Box::new(utf8_char_without(&excluded)),
            min: 0,
            max: None,
        },
    ])
}

fn has_explicit_port(host: &str) -> bool {
    if let Some(after_bracket) = host.strip_prefix('[') {
        after_bracket
            .split_once(']')
            .is_some_and(|(_, tail)| tail.starts_with(':'))
    } else {
        host.contains(':')
    }
}

fn default_port_suffix_ast() -> RegAst {
    RegAst::Alt(vec![
        RegAst::Epsilon,
        RegAst::literal(":80"),
        RegAst::literal(":443"),
    ])
}

fn host_matcher_to_ast(matcher: &HostMatcher) -> Result<RegAst, UncheckedReason> {
    match matcher {
        HostMatcher::Exact(h) => {
            // `HostMatcher::Exact` compares via `normalize_host(raw)`, which elides
            // default HTTP/HTTPS/WS/WSS ports (`:80`, `:443`). Include both bare and
            // default-port authorities so `Exact("api.example.com")` properly
            // intersects `ExactOrigin { scheme: Some("https"), authority: "api.example.com:443" }`
            // matching `ferrimock::types::HostMatcher::matches_request`.
            let norm = normalize_host(h.as_str());
            if has_explicit_port(norm.as_ref()) {
                Ok(RegAst::literal(norm.as_ref()))
            } else {
                Ok(RegAst::Concat(vec![
                    RegAst::literal(norm.as_ref()),
                    default_port_suffix_ast(),
                ]))
            }
        }
        HostMatcher::ExactOrigin { authority, .. } => {
            // `ExactOrigin` compares port-preserving normalized authority verbatim.
            let preserved = normalize_host_preserving_port(authority.as_str()).into_owned();
            Ok(RegAst::literal(&preserved))
        }
        HostMatcher::Wildcard { suffix } => {
            // Matches any non-empty subdomain prefix followed by `suffix` (e.g. `.stripe.com`),
            // allowing default `:80`/`:443` ports since runtime runs `normalize_host`.
            Ok(RegAst::Concat(vec![
                RegAst::any_utf8_plus(),
                RegAst::literal(suffix.as_str()),
                default_port_suffix_ast(),
            ]))
        }
        HostMatcher::Regex(re) => {
            // The regex only ever sees a host whose default port was elided.
            let default_port = RegAst::Concat(vec![
                RegAst::any_utf8_star(),
                RegAst::Alt(vec![RegAst::literal(":80"), RegAst::literal(":443")]),
            ]);
            Ok(RegAst::Concat(vec![
                RegAst::Diff(
                    Box::new(RegAst::from_regex(re.as_str())?),
                    Box::new(default_port),
                ),
                default_port_suffix_ast(),
            ]))
        }
        HostMatcher::AnyOf(list) => {
            let mut alts = Vec::with_capacity(list.len());
            for item in list {
                alts.push(host_matcher_to_ast(item)?);
            }
            Ok(RegAst::Alt(alts))
        }
    }
}

// ============================================================================
// OptionSfa: Exact Option-Lifted Domain {Absent} ∪ Reg(Σ*) for Headers & Query
// ============================================================================

/// Exact option-lifted regular language over `Option<String>` (`{Absent} ∪ Reg(Σ*)`).
///
/// Models HTTP headers and query parameters where a key may be absent or present
/// with a string value in a regular language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptionSfa {
    /// Whether absence of the header/query key is accepted.
    pub allows_absent: bool,
    /// Language of accepted present values.
    pub present_lang: Sfa,
}

impl OptionSfa {
    /// Unconstrained: matches both absent and any present value.
    #[must_use]
    pub fn any() -> Self {
        Self {
            allows_absent: true,
            present_lang: Sfa::all_utf8(),
        }
    }

    /// Empty (unsatisfiable): matches neither absent nor any present value.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            allows_absent: false,
            present_lang: Sfa::empty(),
        }
    }

    /// Matches only when the key is absent.
    #[must_use]
    pub fn absent() -> Self {
        Self {
            allows_absent: true,
            present_lang: Sfa::empty(),
        }
    }

    /// Matches when the key is present with any value.
    #[must_use]
    pub fn present() -> Self {
        Self {
            allows_absent: false,
            present_lang: Sfa::all_utf8(),
        }
    }

    /// Matches when the key is present with exact value `val`.
    #[must_use]
    pub fn exact(val: &str) -> Self {
        Self {
            allows_absent: false,
            present_lang: Sfa::literal(val),
        }
    }

    /// Lower a [`HeaderMatchPattern`].
    pub fn from_header_pattern(
        pat: &HeaderMatchPattern,
        max_states: usize,
    ) -> Result<Self, UncheckedReason> {
        match pat {
            HeaderMatchPattern::Absent => Ok(Self::absent()),
            HeaderMatchPattern::Present => Ok(Self::present()),
            HeaderMatchPattern::Exact(v) => Ok(Self::exact(v)),
            HeaderMatchPattern::Regex(re) => Ok(Self {
                allows_absent: false,
                present_lang: Sfa::from_regex(re.as_str(), max_states)?.intersect(
                    // `HeaderValue::to_str` fails on anything else, and a
                    // value that is not text matches no regex.
                    &Sfa::from_anchored_regex(r"[\t\x20-\x7e]*", max_states)?,
                    max_states,
                )?,
            }),
        }
    }

    /// Lower a [`QueryMatchPattern`].
    pub fn from_query_pattern(
        pat: &QueryMatchPattern,
        max_states: usize,
    ) -> Result<Self, UncheckedReason> {
        match pat {
            QueryMatchPattern::Absent => Ok(Self::absent()),
            QueryMatchPattern::Present => Ok(Self::present()),
            QueryMatchPattern::Exact(v) => Ok(Self::exact(v)),
            QueryMatchPattern::Regex(re) => Ok(Self {
                allows_absent: false,
                present_lang: Sfa::from_regex(re.as_str(), max_states)?,
            }),
        }
    }

    /// Exact emptiness check.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.allows_absent && self.present_lang.is_empty()
    }

    /// Exact intersection.
    pub fn intersect(&self, other: &Self, max_states: usize) -> Result<Self, UncheckedReason> {
        Ok(Self {
            allows_absent: self.allows_absent && other.allows_absent,
            present_lang: self
                .present_lang
                .intersect(&other.present_lang, max_states)?,
        })
    }

    /// Exact union.
    pub fn union(&self, other: &Self, max_states: usize) -> Result<Self, UncheckedReason> {
        Ok(Self {
            allows_absent: self.allows_absent || other.allows_absent,
            present_lang: self.present_lang.union(&other.present_lang, max_states)?,
        })
    }

    /// Exact complement over `{Absent} ∪ Σ*`.
    pub fn complement(&self, max_states: usize) -> Result<Self, UncheckedReason> {
        Ok(Self {
            allows_absent: !self.allows_absent,
            present_lang: self.present_lang.complement(max_states)?,
        })
    }

    /// Exact set difference (`self \ other`).
    pub fn difference(&self, other: &Self, max_states: usize) -> Result<Self, UncheckedReason> {
        Ok(Self {
            allows_absent: self.allows_absent && !other.allows_absent,
            present_lang: self
                .present_lang
                .difference(&other.present_lang, max_states)?,
        })
    }

    /// Exact inclusion (`self ⊆ other`).
    pub fn is_subset_of(&self, other: &Self, max_states: usize) -> Result<bool, UncheckedReason> {
        Ok(self.difference(other, max_states)?.is_empty())
    }

    /// Synthesize a concrete witness (`None` = absent, `Some(val)` = present),
    /// or `Err(())` if empty. Prefers `None` when absent is allowed so minimal
    /// requests omit unnecessary headers/query parameters.
    #[must_use]
    pub fn witness(&self) -> Option<Option<String>> {
        if self.allows_absent {
            return Some(None);
        }
        // Avoid control bytes and HTTP header-invalid chars (`\r`, `\n`) when possible.
        let mut avoid = ByteSet::range(0x00, 0x1F);
        avoid.insert(0x7F);
        self.present_lang.shortest_witness_avoiding(avoid).map(Some)
    }

    /// Synthesize a concrete witness preferring a present value over absence.
    #[must_use]
    pub fn witness_prefer_present(&self) -> Option<Option<String>> {
        let mut avoid = ByteSet::range(0x00, 0x1F);
        avoid.insert(0x7F);
        if let Some(s) = self.present_lang.shortest_witness_avoiding(avoid) {
            return Some(Some(s));
        }
        self.allows_absent.then_some(None)
    }
}

/// Extract named capture group regexes from an anchored route regex such as
/// `^/api/users/(?P<id>[^/]+)$` or `^/api/users/(?<id>[0-9]+)$`, mapping capture
/// name -> inner regex string.
///
/// Properly skips parentheses inside character classes (`[...]`) and handles
/// nested groups (including nested named captures).
#[must_use]
pub fn extract_named_capture_patterns(regex_str: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let bytes = regex_str.as_bytes();
    let mut i = 0usize;
    let mut in_class = false;

    while i < bytes.len() {
        if bytes.get(i) == Some(&b'\\') {
            i += 2;
            continue;
        }
        if in_class {
            if bytes.get(i) == Some(&b']') {
                in_class = false;
            }
            i += 1;
            continue;
        }
        if bytes.get(i) == Some(&b'[') {
            in_class = true;
            i += 1;
            if bytes.get(i) == Some(&b'^') {
                i += 1;
            }
            if bytes.get(i) == Some(&b']') {
                i += 1;
            }
            continue;
        }

        let name_start = if bytes.get(i..i + 4) == Some(b"(?P<") {
            Some(i + 4)
        } else if bytes.get(i..i + 3) == Some(b"(?<")
            && !matches!(bytes.get(i + 3), Some(b'=' | b'!'))
        {
            Some(i + 3)
        } else {
            None
        };

        if let Some(name_start) = name_start
            && let Some(rel_end) = regex_str.get(name_start..).and_then(|s| s.find('>'))
        {
            let name_end = name_start + rel_end;
            let name = regex_str.get(name_start..name_end).unwrap_or("");
            let body_start = name_end + 1;
            let mut depth = 1usize;
            let mut body_in_class = false;
            let mut j = body_start;
            while j < bytes.len() && depth > 0 {
                if bytes.get(j) == Some(&b'\\') {
                    j += 2;
                    continue;
                }
                if body_in_class {
                    if bytes.get(j) == Some(&b']') {
                        body_in_class = false;
                    }
                    j += 1;
                    continue;
                }
                match bytes.get(j) {
                    Some(b'[') => {
                        body_in_class = true;
                        j += 1;
                        if bytes.get(j) == Some(&b'^') {
                            j += 1;
                        }
                        if bytes.get(j) == Some(&b']') {
                            j += 1;
                        }
                        continue;
                    }
                    Some(b'(') => depth += 1,
                    Some(b')') => depth -= 1,
                    _ => {}
                }
                if depth > 0 {
                    j += 1;
                }
            }
            if depth == 0 && !name.is_empty() {
                let body = regex_str.get(body_start..j).unwrap_or("");
                out.insert(name.to_string(), format!("^(?:{body})$"));
                // Continue scanning from `body_start` so nested named captures are also extracted.
                i = body_start;
                continue;
            }
        }
        i += 1;
    }

    out
}

/// Bounded model checking of the pieces every routing proof rests on.
///
/// Run with `cargo kani -p ferrimock-verify`. Unlike a property test these
/// cover every input: all byte sets, and all automata up to the given size.
#[cfg(kani)]
mod kani_proofs {
    use super::*;

    fn any_set() -> ByteSet {
        ByteSet(kani::any())
    }

    #[kani::proof]
    fn byte_set_algebra_is_membership_logic() {
        let (a, b, x) = (any_set(), any_set(), kani::any::<u8>());
        let (in_a, in_b) = (a.contains(x), b.contains(x));
        assert_eq!(a.union(b).contains(x), in_a || in_b);
        assert_eq!(a.intersect(b).contains(x), in_a && in_b);
        assert_eq!(a.difference(b).contains(x), in_a && !in_b);
        assert_eq!(a.complement().contains(x), !in_a);
        assert!(!a.is_empty() || !in_a);
        let mut grown = a;
        let added: u8 = kani::any();
        grown.insert(added);
        assert_eq!(grown.contains(x), in_a || x == added);
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn first_byte_is_the_least_member() {
        let (a, x) = (any_set(), kani::any::<u8>());
        match a.first_byte() {
            Some(first) => assert!(a.contains(first) && (!a.contains(x) || first <= x)),
            None => assert!(!a.contains(x)),
        }
    }
}
