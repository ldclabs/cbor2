//! Zero-allocation deterministic and profile-constrained CBOR validation.
//!
//! While [`validate_slice`](crate::validate_slice) checks RFC 8949 §5.3.1
//! well-formedness, cryptographic and storage protocols frequently require a
//! stricter wire subset before allocating memory or deserializing typed values:
//!
//! * [`validate_canonical_slice`] checks that a byte slice contains one
//!   deterministic CBOR item satisfying RFC 8949 §4.2.1 (definite lengths,
//!   preferred shortest integer/length/tag/simple/float encodings, canonical
//!   quiet `NaN`, reduced bignum tags 2 and 3, valid UTF-8 text, and strictly
//!   ascending bytewise map keys).
//! * [`validate_slice_with`] applies caller-configured [`ValidateOptions`]
//!   (byte/depth/node/container limits, key ordering, tag/simple-value policies,
//!   `i64` negative integer bounds, or non-canonical unique-key mode) and
//!   reports a structured, allocation-free [`ValidateError`].
//! * [`canonical_superset`] and [`canonical_superset_with_order`] check without
//!   heap allocation whether one canonical CBOR item preserves every map entry,
//!   array element, and scalar of another canonical CBOR item while allowing
//!   maps in the superset to carry additional entries (such as newly added
//!   default fields).

#[cfg(feature = "alloc")]
use alloc::collections::BTreeSet;
use core::cmp::Ordering;

use crate::core::{f32_to_f64, f64_to_f16, f64_to_f32, tag};
use crate::de::DEFAULT_RECURSION_LIMIT;

/// The map key ordering used by deterministic CBOR encoding and validation.
///
/// RFC 8949 defines two deterministic key orderings. They agree whenever
/// all keys encode to the same length, and differ otherwise: for example,
/// `100` (`0x1864`) sorts before `-1` (`0x20`) bytewise, but after it
/// length-first.
#[derive(Copy, Clone, Debug, Default, Eq, Hash, PartialEq)]
#[non_exhaustive]
pub enum KeyOrder {
    /// Bytewise lexicographic order of the keys' deterministic encodings.
    ///
    /// This is the order required by the *core deterministic encoding
    /// requirements* (RFC 8949 §4.2.1) and is the recommended choice for
    /// new protocols; COSE (RFC 9052) and friends use it.
    #[default]
    Bytewise,

    /// Length-first order: keys with shorter encodings sort earlier, and
    /// keys of equal length sort bytewise.
    ///
    /// This is the "Canonical CBOR" ordering of RFC 7049 §3.9, kept in
    /// RFC 8949 §4.2.3 for backwards compatibility. Use it to interoperate
    /// with protocols and implementations built on the older rule (for
    /// example, `ciborium`'s canonical module).
    LengthFirst,
}

impl KeyOrder {
    /// Compares two encoded CBOR map keys according to this key ordering.
    #[inline]
    pub fn cmp_key_bytes(self, left: &[u8], right: &[u8]) -> Ordering {
        match self {
            Self::Bytewise => left.cmp(right),
            Self::LengthFirst => left.len().cmp(&right.len()).then_with(|| left.cmp(right)),
        }
    }
}

/// Policy governing semantic tags (major type 6) during [`validate_slice_with`].
#[derive(Copy, Clone, Debug, Default, Eq, Hash, PartialEq)]
#[non_exhaustive]
pub enum TagPolicy {
    /// Accept any semantic tag.
    ///
    /// When canonical validation is enabled, bignum tags (`2` and `3`) wrapping
    /// a byte string must use their reduced RFC 8949 §3.4.3 representation (no
    /// leading zero byte, and at least 9 bytes so integers fitting in major
    /// types 0 or 1 are not encoded as bignums).
    #[default]
    AllowAll,

    /// Reject every semantic tag (major type 6) with
    /// [`ValidateErrorKind::UnsupportedTag`].
    Forbid,

    /// Accept only tag `2` (unsigned bignum) wrapping a canonical byte string
    /// of `9..=16` bytes with a non-zero leading byte (`2^64..2^128`).
    ///
    /// Other tag numbers fail with [`ValidateErrorKind::UnsupportedTag`], and
    /// any other tag `2` payload fails with
    /// [`ValidateErrorKind::InvalidBignum`].
    PositiveBignum128,
}

/// Policy governing simple values and floating-point numbers (major type 7)
/// during [`validate_slice_with`].
#[derive(Copy, Clone, Debug, Default, Eq, Hash, PartialEq)]
#[non_exhaustive]
pub enum SimplePolicy {
    /// Accept all well-formed simple values and floating-point numbers.
    ///
    /// When canonical validation is enabled, simple values must use their
    /// shortest form, floating-point values must use their narrowest lossless
    /// IEEE 754 width (`f16`, `f32`, or `f64`), and `NaN` must use the
    /// canonical quiet half-width encoding `0xf97e00` (RFC 8949 §4.2.1–4.2.2).
    #[default]
    AllowAll,

    /// Accept only `false` (`20`), `true` (`21`), and `null` (`22`).
    ///
    /// Floating-point numbers, `undefined`, and all other simple values fail
    /// with [`ValidateErrorKind::UnsupportedSimple`].
    BoolAndNull,

    /// Accept only `false` (`20`) and `true` (`21`).
    ///
    /// `null`, `undefined`, floating-point numbers, and all other simple values
    /// fail with [`ValidateErrorKind::UnsupportedSimple`].
    BoolOnly,
}

/// Configuration for [`validate_slice_with`].
///
/// [`ValidateOptions::canonical`] returns the strict RFC 8949 §4.2.1 Core
/// Deterministic CBOR preset; [`ValidateOptions::well_formed`] returns a
/// lenient well-formedness preset matching [`validate_slice`](crate::validate_slice).
/// Every builder method is `const fn`, so protocol profiles can define fixed
/// `const` configurations.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ValidateOptions {
    max_bytes: usize,
    max_depth: usize,
    max_nodes: usize,
    max_container_len: u64,
    canonical: bool,
    key_order: KeyOrder,
    allow_indefinite: bool,
    unique_map_keys: bool,
    check_utf8: bool,
    i64_negative_range: bool,
    tags: TagPolicy,
    simples: SimplePolicy,
}

impl Default for ValidateOptions {
    #[inline]
    fn default() -> Self {
        Self::canonical()
    }
}

impl ValidateOptions {
    /// Strict RFC 8949 §4.2.1 Core Deterministic CBOR options.
    ///
    /// Enforces definite lengths, shortest encodings, canonical floats and
    /// bignums, valid UTF-8, strictly ascending [`KeyOrder::Bytewise`] map
    /// keys, and nesting up to [`DEFAULT_RECURSION_LIMIT`].
    #[inline]
    pub const fn canonical() -> Self {
        Self {
            max_bytes: usize::MAX,
            max_depth: DEFAULT_RECURSION_LIMIT - 1,
            max_nodes: usize::MAX,
            max_container_len: u64::MAX,
            canonical: true,
            key_order: KeyOrder::Bytewise,
            allow_indefinite: false,
            unique_map_keys: true,
            check_utf8: true,
            i64_negative_range: false,
            tags: TagPolicy::AllowAll,
            simples: SimplePolicy::AllowAll,
        }
    }

    /// Lenient RFC 8949 §5.3.1 well-formedness options (indefinite lengths,
    /// non-preferred widths, and unsorted/duplicate map keys permitted).
    #[inline]
    pub const fn well_formed() -> Self {
        Self {
            max_bytes: usize::MAX,
            max_depth: DEFAULT_RECURSION_LIMIT - 1,
            max_nodes: usize::MAX,
            max_container_len: u64::MAX,
            canonical: false,
            key_order: KeyOrder::Bytewise,
            allow_indefinite: true,
            unique_map_keys: false,
            check_utf8: true,
            i64_negative_range: false,
            tags: TagPolicy::AllowAll,
            simples: SimplePolicy::AllowAll,
        }
    }

    /// Sets the maximum total input length in bytes.
    #[inline]
    pub const fn with_max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    /// Sets the maximum container/tag nesting depth.
    ///
    /// The root item is at depth 0 and the contents of an array, map or tag
    /// are one level deeper, so `0` accepts only scalars and empty
    /// containers. Validation recurses once per level; see
    /// [`DEFAULT_RECURSION_LIMIT`] before raising the limit.
    #[inline]
    pub const fn with_max_depth(mut self, max_depth: usize) -> Self {
        self.max_depth = max_depth;
        self
    }

    /// Sets the maximum number of CBOR items visited across the buffer.
    #[inline]
    pub const fn with_max_nodes(mut self, max_nodes: usize) -> Self {
        self.max_nodes = max_nodes;
        self
    }

    /// Sets the maximum number of elements in one array or key/value pairs in
    /// one map.
    #[inline]
    pub const fn with_max_container_len(mut self, max_container_len: u64) -> Self {
        self.max_container_len = max_container_len;
        self
    }

    /// Enables or disables canonical/deterministic header and map-key sorting
    /// checks.
    ///
    /// Enabling canonical mode also disables indefinite-length items and
    /// requires unique map keys.
    #[inline]
    pub const fn with_canonical(mut self, canonical: bool) -> Self {
        self.canonical = canonical;
        if canonical {
            self.allow_indefinite = false;
            self.unique_map_keys = true;
        }
        self
    }

    /// Sets the map key ordering enforced when canonical validation is enabled.
    #[inline]
    pub const fn with_key_order(mut self, key_order: KeyOrder) -> Self {
        self.key_order = key_order;
        self
    }

    /// Permits or forbids indefinite-length strings, arrays, and maps when
    /// canonical validation is disabled.
    #[inline]
    pub const fn with_indefinite(mut self, allow_indefinite: bool) -> Self {
        self.allow_indefinite = allow_indefinite && !self.canonical;
        self
    }

    /// Requires or relaxes duplicate raw map-key rejection when canonical
    /// validation is disabled.
    ///
    /// Keys are compared by their encoded bytes, so `1` written once as
    /// `0x01` and once as `0x1801` is not reported. If untrusted input must
    /// not hold duplicates, use canonical validation, which rejects the
    /// second spelling.
    #[inline]
    pub const fn with_unique_map_keys(mut self, unique_map_keys: bool) -> Self {
        self.unique_map_keys = unique_map_keys || self.canonical;
        self
    }

    /// Enables or disables UTF-8 validation on text strings (major type 3).
    #[inline]
    pub const fn with_utf8(mut self, check_utf8: bool) -> Self {
        self.check_utf8 = check_utf8;
        self
    }

    /// Restricts negative integers (major type 1) to `i64::MIN..=-1`
    /// (`argument < 2^63`).
    #[inline]
    pub const fn with_i64_negative_range(mut self, i64_negative_range: bool) -> Self {
        self.i64_negative_range = i64_negative_range;
        self
    }

    /// Sets the semantic tag policy (major type 6).
    #[inline]
    pub const fn with_tags(mut self, tags: TagPolicy) -> Self {
        self.tags = tags;
        self
    }

    /// Sets the simple-value and floating-point policy (major type 7).
    #[inline]
    pub const fn with_simples(mut self, simples: SimplePolicy) -> Self {
        self.simples = simples;
        self
    }
}

/// Classification of a [`ValidateError`].
#[derive(Copy, Clone, Debug, Eq, Hash, PartialEq)]
#[non_exhaustive]
pub enum ValidateErrorKind {
    /// The input slice was empty (`0` bytes).
    EmptyInput,
    /// The input slice exceeded [`ValidateOptions::with_max_bytes`].
    InputTooLarge,
    /// The input ended before the CBOR item was complete.
    UnexpectedEof,
    /// Unconsumed bytes remained after the root CBOR item.
    TrailingBytes,
    /// An ill-formed CBOR header byte, reserved additional-information value,
    /// or misplaced `break` code was encountered.
    InvalidHeader,
    /// An indefinite-length string, array, or map was encountered when
    /// indefinite-length encodings are disallowed.
    IndefiniteLength,
    /// An integer, length, tag, simple value, float, or bignum was not in
    /// canonical/preferred form.
    NonCanonical,
    /// Container or tag nesting exceeded [`ValidateOptions::with_max_depth`].
    DepthLimitExceeded,
    /// Total visited CBOR items exceeded [`ValidateOptions::with_max_nodes`].
    NodeLimitExceeded,
    /// An array length or map pair count exceeded
    /// [`ValidateOptions::with_max_container_len`].
    ContainerTooLong,
    /// A negative integer fell below `i64::MIN` (`< -2^63`) while
    /// [`ValidateOptions::with_i64_negative_range`] was enabled.
    IntegerRange,
    /// A text string contained invalid UTF-8 bytes.
    InvalidUtf8,
    /// Map keys were not in strictly ascending canonical [`KeyOrder`].
    UnsortedMapKeys,
    /// A map contained two identical encoded keys.
    DuplicateMapKey,
    /// A semantic tag rejected by [`TagPolicy`] was encountered.
    UnsupportedTag(u64),
    /// A tag `2` bignum violated [`TagPolicy::PositiveBignum128`].
    InvalidBignum,
    /// A simple value or floating-point item rejected by [`SimplePolicy`] was
    /// encountered.
    UnsupportedSimple,
}

/// An allocation-free error returned by [`validate_slice_with`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ValidateError {
    kind: ValidateErrorKind,
    offset: usize,
}

impl ValidateError {
    #[inline]
    const fn new(kind: ValidateErrorKind, offset: usize) -> Self {
        Self { kind, offset }
    }

    /// Returns the specific failure reason.
    #[inline]
    pub const fn kind(&self) -> ValidateErrorKind {
        self.kind
    }

    /// Returns the byte offset in the input slice where validation failed.
    #[inline]
    pub const fn offset(&self) -> usize {
        self.offset
    }
}

impl core::fmt::Display for ValidateError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let offset = self.offset;
        match self.kind {
            ValidateErrorKind::EmptyInput => write!(f, "empty CBOR input"),
            ValidateErrorKind::InputTooLarge => {
                write!(
                    f,
                    "CBOR input exceeds maximum byte limit at offset {offset}"
                )
            }
            ValidateErrorKind::UnexpectedEof => {
                write!(f, "unexpected end of CBOR input at offset {offset}")
            }
            ValidateErrorKind::TrailingBytes => {
                write!(f, "trailing data after CBOR item at offset {offset}")
            }
            ValidateErrorKind::InvalidHeader => {
                write!(f, "invalid CBOR header at offset {offset}")
            }
            ValidateErrorKind::IndefiniteLength => {
                write!(
                    f,
                    "indefinite-length CBOR item forbidden at offset {offset}"
                )
            }
            ValidateErrorKind::NonCanonical => {
                write!(f, "non-canonical CBOR encoding at offset {offset}")
            }
            ValidateErrorKind::DepthLimitExceeded => {
                write!(f, "CBOR nesting depth limit exceeded at offset {offset}")
            }
            ValidateErrorKind::NodeLimitExceeded => {
                write!(f, "CBOR node count limit exceeded at offset {offset}")
            }
            ValidateErrorKind::ContainerTooLong => {
                write!(f, "CBOR container length limit exceeded at offset {offset}")
            }
            ValidateErrorKind::IntegerRange => {
                write!(
                    f,
                    "CBOR negative integer out of i64 range at offset {offset}"
                )
            }
            ValidateErrorKind::InvalidUtf8 => {
                write!(f, "invalid UTF-8 in CBOR text string at offset {offset}")
            }
            ValidateErrorKind::UnsortedMapKeys => {
                write!(f, "non-canonical CBOR map key order at offset {offset}")
            }
            ValidateErrorKind::DuplicateMapKey => {
                write!(f, "duplicate CBOR map key at offset {offset}")
            }
            ValidateErrorKind::UnsupportedTag(t) => {
                write!(f, "unsupported CBOR tag {t} at offset {offset}")
            }
            ValidateErrorKind::InvalidBignum => {
                write!(f, "invalid CBOR bignum payload at offset {offset}")
            }
            ValidateErrorKind::UnsupportedSimple => {
                write!(
                    f,
                    "unsupported CBOR simple or float value at offset {offset}"
                )
            }
        }
    }
}

impl serde::ser::StdError for ValidateError {}

impl From<ValidateError> for crate::de::Error {
    fn from(err: ValidateError) -> Self {
        match err.kind {
            ValidateErrorKind::EmptyInput | ValidateErrorKind::UnexpectedEof => {
                crate::de::Error::Io(crate::io::ErrorKind::UnexpectedEof.into())
            }
            ValidateErrorKind::InvalidHeader | ValidateErrorKind::InvalidUtf8 => {
                crate::de::Error::Syntax(err.offset)
            }
            ValidateErrorKind::DepthLimitExceeded => crate::de::Error::RecursionLimitExceeded,
            ValidateErrorKind::TrailingBytes => {
                crate::de::Error::semantic(err.offset, "trailing data after the item")
            }
            ValidateErrorKind::InputTooLarge => {
                crate::de::Error::semantic(err.offset, "input exceeds maximum byte limit")
            }
            ValidateErrorKind::IndefiniteLength => {
                crate::de::Error::semantic(err.offset, "indefinite-length CBOR item forbidden")
            }
            ValidateErrorKind::NonCanonical => {
                crate::de::Error::semantic(err.offset, "non-canonical CBOR encoding")
            }
            ValidateErrorKind::NodeLimitExceeded => {
                crate::de::Error::semantic(err.offset, "CBOR node count limit exceeded")
            }
            ValidateErrorKind::ContainerTooLong => {
                crate::de::Error::semantic(err.offset, "CBOR container length limit exceeded")
            }
            ValidateErrorKind::IntegerRange => {
                crate::de::Error::semantic(err.offset, "CBOR negative integer out of range")
            }
            ValidateErrorKind::UnsortedMapKeys => {
                crate::de::Error::semantic(err.offset, "non-canonical CBOR map key order")
            }
            ValidateErrorKind::DuplicateMapKey => {
                crate::de::Error::semantic(err.offset, "duplicate CBOR map key")
            }
            ValidateErrorKind::UnsupportedTag(_) => {
                crate::de::Error::semantic(err.offset, "unsupported CBOR tag")
            }
            ValidateErrorKind::InvalidBignum => {
                crate::de::Error::semantic(err.offset, "invalid CBOR bignum payload")
            }
            ValidateErrorKind::UnsupportedSimple => {
                crate::de::Error::semantic(err.offset, "unsupported CBOR simple or float value")
            }
        }
    }
}

/// Checks that a byte slice contains one deterministic CBOR item satisfying
/// RFC 8949 §4.2.1, without allocating heap memory.
///
/// Use [`validate_slice_with`] when custom size/depth/node limits, key
/// ordering, or tag/simple-value profile restrictions are required. Its
/// [`ValidateError`] never allocates either, whereas with `alloc` the message
/// of an [`Error::Semantic`](crate::de::Error::Semantic) returned here does.
///
/// Map keys are compared by their encoded bytes. A map with both `0.0` and
/// `-0.0` as keys passes, although the canonical encoders reject the two as
/// duplicates.
///
/// ```rust
/// assert!(cbor2::validate_canonical_slice(b"\xa2\x61a\x01\x61b\x02").is_ok());
/// // Non-shortest integer (0x18 0x01) and unsorted keys are rejected:
/// assert!(cbor2::validate_canonical_slice(b"\x18\x01").is_err());
/// assert!(cbor2::validate_canonical_slice(b"\xa2\x61b\x02\x61a\x01").is_err());
/// ```
#[inline]
pub fn validate_canonical_slice(slice: &[u8]) -> Result<(), crate::de::Error> {
    validate_slice_with(slice, &ValidateOptions::canonical()).map_err(Into::into)
}

/// Validates that `slice` contains exactly one CBOR item satisfying `options`.
///
/// Canonical validation never allocates heap memory. Non-canonical unique-key
/// mode stays on the stack for maps up to 16 entries and falls back to
/// `BTreeSet` when `alloc` is enabled. Without `alloc` it rescans the earlier
/// entries for each further key, which takes quadratic time: limit untrusted
/// maps with [`ValidateOptions::with_max_container_len`].
///
/// ```rust
/// use cbor2::{SimplePolicy, TagPolicy, ValidateErrorKind, ValidateOptions};
///
/// const PROFILE: ValidateOptions = ValidateOptions::canonical()
///     .with_max_bytes(1024)
///     .with_max_depth(16)
///     .with_tags(TagPolicy::Forbid)
///     .with_simples(SimplePolicy::BoolAndNull);
///
/// assert!(cbor2::validate_slice_with(b"\xa1\x62ok\xf5", &PROFILE).is_ok());
/// assert_eq!(
///     cbor2::validate_slice_with(b"\xf9\x00\x00", &PROFILE).unwrap_err().kind(),
///     ValidateErrorKind::UnsupportedSimple
/// );
/// ```
pub fn validate_slice_with(slice: &[u8], options: &ValidateOptions) -> Result<(), ValidateError> {
    if slice.len() > options.max_bytes {
        return Err(ValidateError::new(
            ValidateErrorKind::InputTooLarge,
            options.max_bytes,
        ));
    }
    if slice.is_empty() {
        return Err(ValidateError::new(ValidateErrorKind::EmptyInput, 0));
    }
    let mut scanner = Scanner {
        data: slice,
        offset: 0,
        nodes: 0,
        options,
    };
    scanner.item(0)?;
    if scanner.offset != slice.len() {
        return Err(ValidateError::new(
            ValidateErrorKind::TrailingBytes,
            scanner.offset,
        ));
    }
    Ok(())
}

/// Checks without heap allocation whether canonical CBOR `superset` preserves
/// every entry of canonical CBOR `subset` unchanged under
/// [`KeyOrder::Bytewise`], allowing maps in `superset` to carry extra entries.
///
/// Both slices must use RFC 8949 §4.2.1 deterministic encoding (for example,
/// verified via [`validate_canonical_slice`] or [`validate_slice_with`], or
/// produced by `to_canonical_vec`, which needs `alloc`).
///
/// `max_depth` counts levels like [`ValidateOptions::with_max_depth`]. Input
/// nested deeper returns `false`, just like a missing or changed entry.
///
/// ```rust
/// // {"a": 1, "b": false} holds {"a": 1}
/// assert!(cbor2::canonical_superset(
///     b"\xa2\x61a\x01\x61b\xf4",
///     b"\xa1\x61a\x01",
///     16,
/// ));
/// // {"a": 2, "b": false} does not hold {"a": 1}
/// assert!(!cbor2::canonical_superset(
///     b"\xa2\x61a\x02\x61b\xf4",
///     b"\xa1\x61a\x01",
///     16,
/// ));
/// ```
#[inline]
pub fn canonical_superset(superset: &[u8], subset: &[u8], max_depth: usize) -> bool {
    canonical_superset_with_order(superset, subset, max_depth, KeyOrder::Bytewise)
}

/// Checks without heap allocation whether deterministic CBOR `superset`
/// preserves every entry of deterministic CBOR `subset` unchanged under `order`,
/// allowing maps in `superset` to carry extra entries.
///
/// See [`canonical_superset`] for the input requirements and `max_depth`.
pub fn canonical_superset_with_order(
    superset: &[u8],
    subset: &[u8],
    max_depth: usize,
    order: KeyOrder,
) -> bool {
    canonical_superset_inner(superset, subset, 0, max_depth, order)
}

fn canonical_superset_inner(
    superset: &[u8],
    subset: &[u8],
    depth: usize,
    max_depth: usize,
    order: KeyOrder,
) -> bool {
    if depth > max_depth {
        return false;
    }
    if superset == subset {
        let mut cursor = superset;
        return take_canonical_item(&mut cursor, depth, max_depth).is_some() && cursor.is_empty();
    }
    let (Some((km, klen, kh)), Some((im, ilen, ih))) =
        (read_canonical_head(superset), read_canonical_head(subset))
    else {
        return false;
    };
    match (km, im) {
        (5, 5) if klen >= ilen => {
            if depth == max_depth && klen > 0 {
                return false;
            }
            let mut kc = &superset[kh..];
            let mut ic = &subset[ih..];
            let mut k_used = 0u64;
            for _ in 0..ilen {
                let (Some(ik), Some(iv)) = (
                    take_canonical_item(&mut ic, depth + 1, max_depth),
                    take_canonical_item(&mut ic, depth + 1, max_depth),
                ) else {
                    return false;
                };
                loop {
                    if k_used >= klen {
                        return false;
                    }
                    let (Some(kk), Some(kv)) = (
                        take_canonical_item(&mut kc, depth + 1, max_depth),
                        take_canonical_item(&mut kc, depth + 1, max_depth),
                    ) else {
                        return false;
                    };
                    k_used += 1;
                    match order.cmp_key_bytes(kk, ik) {
                        Ordering::Less => continue,
                        Ordering::Equal => {
                            if !canonical_superset_inner(kv, iv, depth + 1, max_depth, order) {
                                return false;
                            }
                            break;
                        }
                        Ordering::Greater => return false,
                    }
                }
            }
            while k_used < klen {
                if take_canonical_item(&mut kc, depth + 1, max_depth).is_none()
                    || take_canonical_item(&mut kc, depth + 1, max_depth).is_none()
                {
                    return false;
                }
                k_used += 1;
            }
            kc.is_empty() && ic.is_empty()
        }
        (4, 4) if klen == ilen => {
            if depth == max_depth && klen > 0 {
                return false;
            }
            let mut kc = &superset[kh..];
            let mut ic = &subset[ih..];
            for _ in 0..ilen {
                let (Some(kv), Some(iv)) = (
                    take_canonical_item(&mut kc, depth + 1, max_depth),
                    take_canonical_item(&mut ic, depth + 1, max_depth),
                ) else {
                    return false;
                };
                if !canonical_superset_inner(kv, iv, depth + 1, max_depth, order) {
                    return false;
                }
            }
            kc.is_empty() && ic.is_empty()
        }
        (6, 6) if klen == ilen && depth < max_depth => {
            canonical_superset_inner(&superset[kh..], &subset[ih..], depth + 1, max_depth, order)
        }
        _ => false,
    }
}

#[inline]
fn read_canonical_head(data: &[u8]) -> Option<(u8, u64, usize)> {
    let first = *data.first()?;
    let (major, info) = (first >> 5, first & 31);
    let (arg, head_len) = match info {
        0..=23 => (u64::from(info), 1),
        24 => {
            let n = u64::from(*data.get(1)?);
            if major < 7 && n < 24 || major == 7 && n < 32 {
                return None;
            }
            (n, 2)
        }
        25 => {
            let n = u64::from(u16::from_be_bytes(data.get(1..3)?.try_into().ok()?));
            if major < 7 && n <= u8::MAX as u64 {
                return None;
            }
            (n, 3)
        }
        26 => {
            let n = u64::from(u32::from_be_bytes(data.get(1..5)?.try_into().ok()?));
            if major < 7 && n <= u16::MAX as u64 {
                return None;
            }
            (n, 5)
        }
        27 => {
            let n = u64::from_be_bytes(data.get(1..9)?.try_into().ok()?);
            if major < 7 && n <= u32::MAX as u64 {
                return None;
            }
            (n, 9)
        }
        _ => return None,
    };
    Some((major, arg, head_len))
}

fn take_canonical_item<'a>(
    cursor: &mut &'a [u8],
    depth: usize,
    max_depth: usize,
) -> Option<&'a [u8]> {
    if depth > max_depth {
        return None;
    }
    let start = *cursor;
    let (major, arg, head_len) = read_canonical_head(start)?;
    *cursor = &start[head_len..];
    match major {
        0 | 1 | 7 => {}
        2 | 3 => {
            let len = usize::try_from(arg).ok()?;
            if cursor.len() < len {
                return None;
            }
            *cursor = &cursor[len..];
        }
        4 => {
            for _ in 0..arg {
                take_canonical_item(cursor, depth + 1, max_depth)?;
            }
        }
        5 => {
            for _ in 0..arg {
                take_canonical_item(cursor, depth + 1, max_depth)?;
                take_canonical_item(cursor, depth + 1, max_depth)?;
            }
        }
        6 => {
            take_canonical_item(cursor, depth + 1, max_depth)?;
        }
        _ => return None,
    }
    Some(&start[..start.len() - cursor.len()])
}

const INLINE_UNIQUE_KEYS: usize = 16;

struct Scanner<'a> {
    data: &'a [u8],
    offset: usize,
    nodes: usize,
    options: &'a ValidateOptions,
}

impl<'a> Scanner<'a> {
    #[inline]
    fn take(&mut self, size: u64) -> Result<&'a [u8], ValidateError> {
        let remaining = self.data.len() - self.offset;
        if size > remaining as u64 {
            return Err(ValidateError::new(
                ValidateErrorKind::UnexpectedEof,
                self.data.len(),
            ));
        }
        let start = self.offset;
        self.offset += size as usize;
        Ok(&self.data[start..self.offset])
    }

    #[inline]
    fn bump_node(&mut self, start: usize) -> Result<(), ValidateError> {
        self.nodes = self
            .nodes
            .checked_add(1)
            .ok_or_else(|| ValidateError::new(ValidateErrorKind::NodeLimitExceeded, start))?;
        if self.nodes > self.options.max_nodes {
            return Err(ValidateError::new(
                ValidateErrorKind::NodeLimitExceeded,
                start,
            ));
        }
        Ok(())
    }

    #[inline]
    fn read_arg(&mut self, major: u8, info: u8, start: usize) -> Result<u64, ValidateError> {
        if info < 24 {
            return Ok(u64::from(info));
        }
        let width = 1usize << (info - 24);
        let bytes = self.take(width as u64)?;
        let argument = bytes.iter().fold(0u64, |n, &b| (n << 8) | u64::from(b));
        if self.options.canonical && major < 7 {
            let minimal = match info {
                24 => argument >= 24,
                25 => argument > u8::MAX as u64,
                26 => argument > u16::MAX as u64,
                27 => argument > u32::MAX as u64,
                _ => false,
            };
            if !minimal {
                return Err(ValidateError::new(ValidateErrorKind::NonCanonical, start));
            }
        }
        Ok(argument)
    }

    fn item(&mut self, depth: usize) -> Result<(), ValidateError> {
        let start = self.offset;
        self.bump_node(start)?;
        if depth > self.options.max_depth {
            return Err(ValidateError::new(
                ValidateErrorKind::DepthLimitExceeded,
                start,
            ));
        }
        let first = *self
            .data
            .get(self.offset)
            .ok_or_else(|| ValidateError::new(ValidateErrorKind::UnexpectedEof, self.offset))?;
        self.offset += 1;
        let (major, info) = (first >> 5, first & 31);

        if info == 31 {
            if matches!(major, 2..=5) {
                if !self.options.allow_indefinite || self.options.canonical {
                    return Err(ValidateError::new(
                        ValidateErrorKind::IndefiniteLength,
                        start,
                    ));
                }
                return self.indefinite_item(major, depth);
            }
            return Err(ValidateError::new(ValidateErrorKind::InvalidHeader, start));
        }
        if info >= 28 {
            return Err(ValidateError::new(ValidateErrorKind::InvalidHeader, start));
        }

        let argument = self.read_arg(major, info, start)?;
        match major {
            0 => Ok(()),
            1 => {
                if self.options.i64_negative_range && argument >= (1u64 << 63) {
                    return Err(ValidateError::new(ValidateErrorKind::IntegerRange, start));
                }
                Ok(())
            }
            2 => self.take(argument).map(|_| ()),
            3 => {
                let body_offset = self.offset;
                let bytes = self.take(argument)?;
                if self.options.check_utf8 && core::str::from_utf8(bytes).is_err() {
                    return Err(ValidateError::new(
                        ValidateErrorKind::InvalidUtf8,
                        body_offset,
                    ));
                }
                Ok(())
            }
            4 => {
                if argument > self.options.max_container_len {
                    return Err(ValidateError::new(
                        ValidateErrorKind::ContainerTooLong,
                        start,
                    ));
                }
                for _ in 0..argument {
                    self.item(depth + 1)?;
                }
                Ok(())
            }
            5 => {
                if argument > self.options.max_container_len {
                    return Err(ValidateError::new(
                        ValidateErrorKind::ContainerTooLong,
                        start,
                    ));
                }
                self.definite_map(argument, depth)
            }
            6 => self.tag_item(argument, start, depth),
            _ => self.simple_or_float(info, argument, start),
        }
    }

    fn tag_item(&mut self, tag_num: u64, start: usize, depth: usize) -> Result<(), ValidateError> {
        match self.options.tags {
            TagPolicy::Forbid => Err(ValidateError::new(
                ValidateErrorKind::UnsupportedTag(tag_num),
                start,
            )),
            TagPolicy::PositiveBignum128 => {
                if tag_num != tag::BIGPOS {
                    return Err(ValidateError::new(
                        ValidateErrorKind::UnsupportedTag(tag_num),
                        start,
                    ));
                }
                let inner_start = self.offset;
                self.item(depth + 1)?;
                let inner = &self.data[inner_start..self.offset];
                if !((0x49..=0x50).contains(&inner[0]) && inner[1] != 0) {
                    return Err(ValidateError::new(
                        ValidateErrorKind::InvalidBignum,
                        inner_start,
                    ));
                }
                Ok(())
            }
            TagPolicy::AllowAll => {
                let inner_start = self.offset;
                self.item(depth + 1)?;
                if self.options.canonical && matches!(tag_num, tag::BIGPOS | tag::BIGNEG) {
                    let inner = &self.data[inner_start..self.offset];
                    if (inner[0] >> 5) == 2 {
                        let (_, len, head_len) =
                            read_canonical_head(inner).expect("validated canonical byte string");
                        let body = &inner[head_len..];
                        if len <= 8 || body.first().copied().unwrap_or(0) == 0 {
                            return Err(ValidateError::new(ValidateErrorKind::NonCanonical, start));
                        }
                    }
                }
                Ok(())
            }
        }
    }

    fn simple_or_float(
        &mut self,
        info: u8,
        argument: u64,
        start: usize,
    ) -> Result<(), ValidateError> {
        // RFC 8949 §3.3: 0xf8 followed by a byte < 32 is never well-formed CBOR.
        if info == 24 && argument < 32 {
            return Err(ValidateError::new(ValidateErrorKind::InvalidHeader, start));
        }
        match self.options.simples {
            SimplePolicy::BoolOnly => {
                if matches!(info, 20 | 21) {
                    Ok(())
                } else {
                    Err(ValidateError::new(
                        ValidateErrorKind::UnsupportedSimple,
                        start,
                    ))
                }
            }
            SimplePolicy::BoolAndNull => {
                if matches!(info, 20..=22) {
                    Ok(())
                } else {
                    Err(ValidateError::new(
                        ValidateErrorKind::UnsupportedSimple,
                        start,
                    ))
                }
            }
            SimplePolicy::AllowAll => {
                if !self.options.canonical {
                    return Ok(());
                }
                match info {
                    0..=24 => Ok(()),
                    25 => {
                        let bits = argument as u16;
                        let is_nan = (bits & 0x7c00) == 0x7c00 && (bits & 0x03ff) != 0;
                        if is_nan && bits != 0x7e00 {
                            return Err(ValidateError::new(ValidateErrorKind::NonCanonical, start));
                        }
                        Ok(())
                    }
                    26 => {
                        let bits = argument as u32;
                        let is_nan =
                            (bits & 0x7f80_0000) == 0x7f80_0000 && (bits & 0x007f_ffff) != 0;
                        if is_nan || f64_to_f16(f32_to_f64(bits)).is_some() {
                            return Err(ValidateError::new(ValidateErrorKind::NonCanonical, start));
                        }
                        Ok(())
                    }
                    27 => {
                        let is_nan = (argument & 0x7ff0_0000_0000_0000) == 0x7ff0_0000_0000_0000
                            && (argument & 0x000f_ffff_ffff_ffff) != 0;
                        if is_nan || f64_to_f32(f64::from_bits(argument)).is_some() {
                            return Err(ValidateError::new(ValidateErrorKind::NonCanonical, start));
                        }
                        Ok(())
                    }
                    _ => unreachable!(),
                }
            }
        }
    }

    fn definite_map(&mut self, pairs: u64, depth: usize) -> Result<(), ValidateError> {
        if self.options.canonical {
            let mut previous: Option<&'a [u8]> = None;
            for _ in 0..pairs {
                let key_start = self.offset;
                self.item(depth + 1)?;
                let key = &self.data[key_start..self.offset];
                if let Some(prev) = previous {
                    match self.options.key_order.cmp_key_bytes(prev, key) {
                        Ordering::Less => {}
                        Ordering::Equal => {
                            return Err(ValidateError::new(
                                ValidateErrorKind::DuplicateMapKey,
                                key_start,
                            ));
                        }
                        Ordering::Greater => {
                            return Err(ValidateError::new(
                                ValidateErrorKind::UnsortedMapKeys,
                                key_start,
                            ));
                        }
                    }
                }
                previous = Some(key);
                self.item(depth + 1)?;
            }
            return Ok(());
        }

        if !self.options.unique_map_keys {
            for _ in 0..pairs {
                self.item(depth + 1)?;
                self.item(depth + 1)?;
            }
            return Ok(());
        }

        self.map_entries_with_unique_keys(Some(pairs), depth)
    }

    fn indefinite_item(&mut self, major: u8, depth: usize) -> Result<(), ValidateError> {
        match major {
            2 | 3 => loop {
                let seg_start = self.offset;
                let first = *self.data.get(self.offset).ok_or_else(|| {
                    ValidateError::new(ValidateErrorKind::UnexpectedEof, self.offset)
                })?;
                self.offset += 1;
                if first == 0xff {
                    return Ok(());
                }
                self.bump_node(seg_start)?;
                let (seg_major, seg_info) = (first >> 5, first & 31);
                if seg_major != major || seg_info >= 28 {
                    return Err(ValidateError::new(
                        ValidateErrorKind::InvalidHeader,
                        seg_start,
                    ));
                }
                let len = self.read_arg(seg_major, seg_info, seg_start)?;
                let body_offset = self.offset;
                let bytes = self.take(len)?;
                if major == 3 && self.options.check_utf8 && core::str::from_utf8(bytes).is_err() {
                    return Err(ValidateError::new(
                        ValidateErrorKind::InvalidUtf8,
                        body_offset,
                    ));
                }
            },
            4 => {
                let mut count = 0u64;
                loop {
                    if self.data.get(self.offset) == Some(&0xff) {
                        self.offset += 1;
                        return Ok(());
                    }
                    count = count.saturating_add(1);
                    if count > self.options.max_container_len {
                        return Err(ValidateError::new(
                            ValidateErrorKind::ContainerTooLong,
                            self.offset,
                        ));
                    }
                    self.item(depth + 1)?;
                }
            }
            5 => {
                if self.options.unique_map_keys {
                    self.map_entries_with_unique_keys(None, depth)
                } else {
                    let mut count = 0u64;
                    loop {
                        if self.data.get(self.offset) == Some(&0xff) {
                            self.offset += 1;
                            return Ok(());
                        }
                        count = count.saturating_add(1);
                        if count > self.options.max_container_len {
                            return Err(ValidateError::new(
                                ValidateErrorKind::ContainerTooLong,
                                self.offset,
                            ));
                        }
                        self.item(depth + 1)?;
                        self.item(depth + 1)?;
                    }
                }
            }
            _ => unreachable!(),
        }
    }

    fn map_entries_with_unique_keys(
        &mut self,
        definite_pairs: Option<u64>,
        depth: usize,
    ) -> Result<(), ValidateError> {
        #[cfg(not(feature = "alloc"))]
        let entries_start = self.offset;
        let mut inline: [&'a [u8]; INLINE_UNIQUE_KEYS] = [&[]; INLINE_UNIQUE_KEYS];
        let mut inline_len = 0usize;
        #[cfg(feature = "alloc")]
        let mut heap: Option<BTreeSet<&'a [u8]>> = None;

        let mut count = 0u64;
        loop {
            match definite_pairs {
                Some(total) if count == total => return Ok(()),
                None if self.data.get(self.offset) == Some(&0xff) => {
                    self.offset += 1;
                    return Ok(());
                }
                None => {
                    if count >= self.options.max_container_len {
                        return Err(ValidateError::new(
                            ValidateErrorKind::ContainerTooLong,
                            self.offset,
                        ));
                    }
                }
                Some(_) => {}
            }
            let key_start = self.offset;
            self.item(depth + 1)?;
            let key = &self.data[key_start..self.offset];

            #[cfg(feature = "alloc")]
            {
                if let Some(set) = heap.as_mut() {
                    if !set.insert(key) {
                        return Err(ValidateError::new(
                            ValidateErrorKind::DuplicateMapKey,
                            key_start,
                        ));
                    }
                } else {
                    if inline[..inline_len].contains(&key) {
                        return Err(ValidateError::new(
                            ValidateErrorKind::DuplicateMapKey,
                            key_start,
                        ));
                    }
                    if inline_len < INLINE_UNIQUE_KEYS {
                        inline[inline_len] = key;
                        inline_len += 1;
                    } else {
                        let mut set = BTreeSet::new();
                        for existing in inline {
                            set.insert(existing);
                        }
                        set.insert(key);
                        heap = Some(set);
                    }
                }
            }

            #[cfg(not(feature = "alloc"))]
            {
                if inline[..inline_len].contains(&key) {
                    return Err(ValidateError::new(
                        ValidateErrorKind::DuplicateMapKey,
                        key_start,
                    ));
                }
                if inline_len < INLINE_UNIQUE_KEYS {
                    inline[inline_len] = key;
                    inline_len += 1;
                } else if prior_entries_contain_key(&self.data[entries_start..key_start], key) {
                    return Err(ValidateError::new(
                        ValidateErrorKind::DuplicateMapKey,
                        key_start,
                    ));
                }
            }

            self.item(depth + 1)?;
            count += 1;
        }
    }
}

#[cfg(not(feature = "alloc"))]
fn prior_entries_contain_key(mut prior: &[u8], target: &[u8]) -> bool {
    while !prior.is_empty() {
        let Some(k) = skip_validated_item(&mut prior) else {
            return false;
        };
        if k == target {
            return true;
        }
        if skip_validated_item(&mut prior).is_none() {
            return false;
        }
    }
    false
}

#[cfg(not(feature = "alloc"))]
fn skip_validated_item<'a>(cursor: &mut &'a [u8]) -> Option<&'a [u8]> {
    let start = *cursor;
    let first = *start.first()?;
    *cursor = &start[1..];
    let (major, info) = (first >> 5, first & 31);
    if info == 31 {
        match major {
            2 | 3 => loop {
                if cursor.first().copied()? == 0xff {
                    *cursor = &cursor[1..];
                    break;
                }
                skip_validated_item(cursor)?;
            },
            4 => loop {
                if cursor.first().copied()? == 0xff {
                    *cursor = &cursor[1..];
                    break;
                }
                skip_validated_item(cursor)?;
            },
            5 => loop {
                if cursor.first().copied()? == 0xff {
                    *cursor = &cursor[1..];
                    break;
                }
                skip_validated_item(cursor)?;
                skip_validated_item(cursor)?;
            },
            _ => return None,
        }
        return Some(&start[..start.len() - cursor.len()]);
    }
    let arg = if info < 24 {
        u64::from(info)
    } else {
        let width = 1usize << (info - 24);
        let bytes = cursor.get(..width)?;
        *cursor = &cursor[width..];
        bytes.iter().fold(0u64, |n, &b| (n << 8) | u64::from(b))
    };
    match major {
        0 | 1 | 7 => {}
        2 | 3 => {
            let len = arg as usize;
            *cursor = cursor.get(len..)?;
        }
        4 => {
            for _ in 0..arg {
                skip_validated_item(cursor)?;
            }
        }
        5 => {
            for _ in 0..arg {
                skip_validated_item(cursor)?;
                skip_validated_item(cursor)?;
            }
        }
        6 => {
            skip_validated_item(cursor)?;
        }
        _ => return None,
    }
    Some(&start[..start.len() - cursor.len()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_validation_checks_minimality_sorting_floats_and_bignums() {
        assert!(validate_canonical_slice(b"\xa2\x61a\x01\x61b\xf5").is_ok());
        // Empty and trailing bytes.
        assert_eq!(
            validate_slice_with(b"", &ValidateOptions::canonical())
                .unwrap_err()
                .kind(),
            ValidateErrorKind::EmptyInput
        );
        assert_eq!(
            validate_slice_with(b"\x01\x02", &ValidateOptions::canonical())
                .unwrap_err()
                .kind(),
            ValidateErrorKind::TrailingBytes
        );
        // Non-minimal integer / length.
        assert_eq!(
            validate_slice_with(b"\x18\x01", &ValidateOptions::canonical())
                .unwrap_err()
                .kind(),
            ValidateErrorKind::NonCanonical
        );
        assert_eq!(
            validate_slice_with(b"\x58\x01\xaa", &ValidateOptions::canonical())
                .unwrap_err()
                .kind(),
            ValidateErrorKind::NonCanonical
        );
        // Indefinite array.
        assert_eq!(
            validate_slice_with(b"\x9f\x01\xff", &ValidateOptions::canonical())
                .unwrap_err()
                .kind(),
            ValidateErrorKind::IndefiniteLength
        );
        // Unsorted vs duplicate map keys.
        assert_eq!(
            validate_slice_with(b"\xa2\x61b\x01\x61a\x02", &ValidateOptions::canonical())
                .unwrap_err()
                .kind(),
            ValidateErrorKind::UnsortedMapKeys
        );
        assert_eq!(
            validate_slice_with(b"\xa2\x61a\x01\x61a\x02", &ValidateOptions::canonical())
                .unwrap_err()
                .kind(),
            ValidateErrorKind::DuplicateMapKey
        );
        // Length-first key ordering (-1 = 0x20 before 100 = 0x1864).
        let length_first = ValidateOptions::canonical().with_key_order(KeyOrder::LengthFirst);
        assert!(validate_slice_with(b"\xa2\x20\xf4\x18\x64\xf5", &length_first).is_ok());
        assert_eq!(
            validate_slice_with(b"\xa2\x18\x64\xf5\x20\xf4", &length_first)
                .unwrap_err()
                .kind(),
            ValidateErrorKind::UnsortedMapKeys
        );
        // Canonical NaN (0xf97e00) accepted; non-canonical NaN and wide 0.0 rejected.
        assert!(validate_canonical_slice(b"\xf9\x7e\x00").is_ok());
        assert!(validate_canonical_slice(b"\xf9\x7e\x01").is_err());
        assert!(validate_canonical_slice(b"\xfa\x00\x00\x00\x00").is_err());
        // Reduced 9-byte bignum accepted; 8-byte or leading-zero bignum rejected.
        assert!(validate_canonical_slice(b"\xc2\x49\x01\x00\x00\x00\x00\x00\x00\x00\x00").is_ok());
        assert!(validate_canonical_slice(b"\xc2\x48\x01\x02\x03\x04\x05\x06\x07\x08").is_err());
        assert!(validate_canonical_slice(b"\xc2\x49\x00\x01\x02\x03\x04\x05\x06\x07\x08").is_err());
    }

    #[test]
    fn profile_restrictions_and_non_canonical_unique_keys() {
        const DMSG_LIKE: ValidateOptions = ValidateOptions::canonical()
            .with_max_bytes(64)
            .with_max_depth(4)
            .with_max_nodes(32)
            .with_max_container_len(8)
            .with_i64_negative_range(true)
            .with_tags(TagPolicy::PositiveBignum128)
            .with_simples(SimplePolicy::BoolAndNull);

        assert!(validate_slice_with(b"\xa2\x61a\xf6\x61b\xf5", &DMSG_LIKE).is_ok());
        // -2^63 fits in i64 (0x3b 0x7fff_ffff_ffff_ffff); -2^63 - 1 fails IntegerRange.
        assert!(validate_slice_with(b"\x3b\x7f\xff\xff\xff\xff\xff\xff\xff", &DMSG_LIKE).is_ok());
        assert_eq!(
            validate_slice_with(b"\x3b\x80\x00\x00\x00\x00\x00\x00\x00", &DMSG_LIKE)
                .unwrap_err()
                .kind(),
            ValidateErrorKind::IntegerRange
        );
        // Tag 2 9..=16 bytes ok; 17 bytes or tag 3 rejected.
        let mut big16 = [0u8; 18];
        big16[0] = 0xc2;
        big16[1] = 0x50;
        big16[2] = 1;
        assert!(validate_slice_with(&big16, &DMSG_LIKE).is_ok());
        let mut big17 = [0u8; 19];
        big17[0] = 0xc2;
        big17[1] = 0x51;
        big17[2] = 1;
        assert_eq!(
            validate_slice_with(&big17, &DMSG_LIKE).unwrap_err().kind(),
            ValidateErrorKind::InvalidBignum
        );
        assert_eq!(
            validate_slice_with(b"\xc3\x49\x01\x00\x00\x00\x00\x00\x00\x00\x00", &DMSG_LIKE)
                .unwrap_err()
                .kind(),
            ValidateErrorKind::UnsupportedTag(3)
        );
        // Non-canonical unique-key mode (> 16 keys exercises both inline and fallback paths).
        let legacy = ValidateOptions::well_formed()
            .with_indefinite(false)
            .with_unique_map_keys(true)
            .with_tags(TagPolicy::Forbid)
            .with_simples(SimplePolicy::BoolAndNull);
        let mut map = [0u8; 1 + 20 * 2];
        map[0] = 0xb4; // map(20)
        let mut i = 0usize;
        while i < 20 {
            // Descending keys: unsorted, yet unique.
            map[1 + i * 2] = (19 - i) as u8;
            map[2 + i * 2] = 0xf5;
            i += 1;
        }
        assert!(validate_slice_with(&map, &legacy).is_ok());
        // Duplicate the first key at the final slot, then one past the 16
        // inline slots, which only the fallback finds.
        for key in [19, 2] {
            map[1 + 19 * 2] = key;
            assert_eq!(
                validate_slice_with(&map, &legacy).unwrap_err().kind(),
                ValidateErrorKind::DuplicateMapKey
            );
        }
    }

    #[test]
    fn unique_key_fallback_steps_over_nested_values() {
        // The first value holds every shape the rescan without `alloc` skips.
        const VALUE: &[u8] = b"\x9f\x82\x01\x19\x01\x00\xa1\x03\x04\xc1\x05\x5f\x41\x00\xff\
            \x7f\x61a\xff\xbf\x06\xf9\x00\x00\xff\xff";
        // {0: VALUE, 1: true, ..., 17: true}
        let mut map = [0xf5u8; 2 + VALUE.len() + 17 * 2];
        map[0] = 0xb2; // map(18)
        map[1] = 0;
        map[2..2 + VALUE.len()].copy_from_slice(VALUE);
        for key in 1..=17u8 {
            map[VALUE.len() + 2 * usize::from(key)] = key;
        }
        let options = ValidateOptions::well_formed().with_unique_map_keys(true);
        assert_eq!(validate_slice_with(&map, &options), Ok(()));
        let last = map.len() - 2;
        map[last] = 16;
        assert_eq!(
            validate_slice_with(&map, &options),
            Err(ValidateError::new(ValidateErrorKind::DuplicateMapKey, last))
        );
    }

    #[test]
    fn limits_apply_exactly_at_their_boundaries() {
        use ValidateErrorKind::*;

        // [[1], 100]: 5 bytes, 4 items, at most 2 entries, nested 2 deep.
        let input = b"\x82\x81\x01\x18\x64";
        let options = ValidateOptions::canonical();
        for (fits, exceeds, kind, offset) in [
            (
                options.with_max_bytes(5),
                options.with_max_bytes(4),
                InputTooLarge,
                4,
            ),
            (
                options.with_max_depth(2),
                options.with_max_depth(1),
                DepthLimitExceeded,
                2,
            ),
            (
                options.with_max_nodes(4),
                options.with_max_nodes(3),
                NodeLimitExceeded,
                3,
            ),
            (
                options.with_max_container_len(2),
                options.with_max_container_len(1),
                ContainerTooLong,
                0,
            ),
        ] {
            assert_eq!(validate_slice_with(input, &fits), Ok(()));
            assert_eq!(
                validate_slice_with(input, &exceeds),
                Err(ValidateError::new(kind, offset))
            );
        }
        // An empty container has no contents one level deeper.
        let flat = options.with_max_depth(0);
        assert_eq!(validate_slice_with(b"\xa0", &flat), Ok(()));
        assert!(validate_slice_with(b"\x81\x01", &flat).is_err());

        // Indefinite-length containers are counted as they are read.
        for input in [&b"\x9f\x01\x02\xff"[..], b"\xbf\x01\x02\x03\x04\xff"] {
            for unique in [false, true] {
                let options = ValidateOptions::well_formed().with_unique_map_keys(unique);
                let check = |len| validate_slice_with(input, &options.with_max_container_len(len));
                assert_eq!(check(2), Ok(()));
                assert_eq!(check(1).unwrap_err().kind(), ContainerTooLong);
            }
        }
    }

    #[test]
    fn canonical_superset_handles_nested_maps_and_arrays() {
        // {"aa": 0, "b": "ok", "m": [], "y": 9, "zz": false}
        let kept = b"\xa5\x61b\x62ok\x61m\x80\x61y\x09\x62aa\x00\x62zz\xf4";
        // {"b": "ok", "y": 9}
        let item = b"\xa2\x61b\x62ok\x61y\x09";
        assert!(canonical_superset(kept, item, 16));
        assert!(!canonical_superset(item, kept, 16));
        // Nested array of maps: [{"a": 1, "b": false}] holds [{"a": 1}]
        assert!(canonical_superset(
            b"\x81\xa2\x61a\x01\x61b\xf4",
            b"\x81\xa1\x61a\x01",
            16
        ));
        // Trailing bytes rejected even when equal.
        assert!(!canonical_superset(b"\x01\x02", b"\x01\x02", 16));
        // Length-first input needs the matching order: -1 (0x20) before 100.
        let (kept, item) = (b"\xa2\x20\xf4\x18\x64\xf5", b"\xa1\x18\x64\xf5");
        assert!(canonical_superset_with_order(
            kept,
            item,
            16,
            KeyOrder::LengthFirst
        ));
        assert!(!canonical_superset(kept, item, 16));
        // The depth limit covers extra entries too: {1: [2]} holds {}.
        assert!(canonical_superset(b"\xa1\x01\x81\x02", b"\xa0", 2));
        assert!(!canonical_superset(b"\xa1\x01\x81\x02", b"\xa0", 1));
    }
}
