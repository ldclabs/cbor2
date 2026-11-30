//! Deterministic encoding support (RFC 8949 §4.2).

use alloc::{string::String, vec::Vec};
use core::ops::Range;

use serde::ser::{self, Error as _};

use super::{Error, Integer, Value};
use crate::core::{simple, tag, Decoder, Encoder, Header};
use crate::ser::{key_for_field_cursor, parse_struct_marker, KeyCursor, StructShape, VecWriter};

/// The map key ordering used by deterministic encoding.
///
/// RFC 8949 defines two deterministic key orderings. They agree whenever
/// all keys encode to the same length, but differ otherwise: for example,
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

impl Value {
    /// Rewrites this value so that encoding it satisfies the *core
    /// deterministic encoding requirements* (RFC 8949 §4.2.1).
    ///
    /// This is [`canonicalize_with`](Self::canonicalize_with) using
    /// [`KeyOrder::Bytewise`].
    ///
    /// ```rust
    /// use cbor2::{cbor, Value};
    ///
    /// let mut value = cbor!({ "z": 1, "aa": 2 }).unwrap();
    /// value.canonicalize().unwrap();
    ///
    /// // "z" (0x617a) sorts before "aa" (0x626161).
    /// let keys: Vec<_> = value.as_map().unwrap().iter().map(|(k, _)| k).collect();
    /// assert_eq!(keys, [&Value::from("z"), &Value::from("aa")]);
    /// ```
    #[inline]
    pub fn canonicalize(&mut self) -> Result<(), Error> {
        self.canonicalize_with(KeyOrder::Bytewise)
    }

    /// Rewrites this value so that encoding it is deterministic, sorting
    /// map keys in the given [`KeyOrder`].
    ///
    /// The encoder already emits preferred (smallest lossless)
    /// serializations and never produces indefinite-length items, so the
    /// work left to this method is normalizing the data model:
    ///
    /// * The entries of every map are sorted in `order`. Duplicate keys
    ///   are rejected with an error, since CBOR maps holding them are
    ///   invalid (RFC 8949 §5.6) and have no unique encoding.
    /// * Bignums (tags 2 and 3) are reduced to their preferred form:
    ///   leading zeros are stripped and values that fit in major type 0
    ///   or 1 become plain integers (RFC 8949 §3.4.3).
    /// * Every NaN is replaced by the canonical quiet NaN, so a single
    ///   floating-point value cannot have multiple encodings (RFC 8949
    ///   §4.2.2).
    ///
    /// ```rust
    /// use cbor2::{cbor, KeyOrder, Value};
    ///
    /// let mut value = cbor!({ "aa": 2, 100: 1, -1: 0 }).unwrap();
    /// value.canonicalize_with(KeyOrder::LengthFirst).unwrap();
    ///
    /// // -1 (0x20, one byte) sorts before 100 (0x1864, two bytes).
    /// let keys: Vec<_> = value.as_map().unwrap().iter().map(|(k, _)| k).collect();
    /// assert_eq!(keys, [&Value::from(-1), &Value::from(100), &Value::from("aa")]);
    /// ```
    /// On error, this value is left unchanged.
    pub fn canonicalize_with(&mut self, order: KeyOrder) -> Result<(), Error> {
        let mut plans = Vec::new();
        prepare(self, order, &mut plans, crate::de::DEFAULT_RECURSION_LIMIT)
            .map_err(Error::custom)?;
        normalize(self, &mut plans.into_iter());
        Ok(())
    }
}

struct Entry<'a> {
    encoded: core::ops::Range<usize>,
    equivalent: core::ops::Range<usize>,
    value: &'a Value,
    original: usize,
}

// One byte arena per map, instead of a separate allocation for every key.
fn ordered<'a>(
    pairs: &'a [(Value, Value)],
    order: KeyOrder,
    zero: bool,
    depth: usize,
) -> Result<(Vec<u8>, Vec<Entry<'a>>), crate::ser::Error> {
    let mut arena = Vec::new();
    let mut entries = Vec::with_capacity(pairs.len());
    let mut same_order = true;
    for (original, (key, value)) in pairs.iter().enumerate() {
        let start = arena.len();
        encode(
            key,
            &mut crate::core::Encoder::from(&mut arena),
            order,
            zero,
            depth,
        )?;
        let encoded = start..arena.len();
        let equivalent = if !zero && has_negative_zero(key) {
            same_order = false;
            let start = arena.len();
            encode(
                key,
                &mut crate::core::Encoder::from(&mut arena),
                order,
                true,
                depth,
            )?;
            start..arena.len()
        } else {
            encoded.clone()
        };
        entries.push(Entry {
            encoded,
            equivalent,
            value,
            original,
        });
    }
    let sort_wire = |entries: &mut [Entry<'a>]| match order {
        KeyOrder::Bytewise => {
            entries.sort_unstable_by(|a, b| arena[a.encoded.clone()].cmp(&arena[b.encoded.clone()]))
        }
        KeyOrder::LengthFirst => entries.sort_unstable_by(|a, b| {
            a.encoded
                .len()
                .cmp(&b.encoded.len())
                .then_with(|| arena[a.encoded.clone()].cmp(&arena[b.encoded.clone()]))
        }),
    };
    if same_order {
        sort_wire(&mut entries);
    } else {
        // Signed-zero equivalence can put duplicates apart in wire order.
        entries
            .sort_unstable_by(|a, b| arena[a.equivalent.clone()].cmp(&arena[b.equivalent.clone()]));
    }
    if entries
        .windows(2)
        .any(|w| arena[w[0].equivalent.clone()] == arena[w[1].equivalent.clone()])
    {
        return Err(crate::ser::Error::msg("duplicate map key"));
    }
    if !same_order {
        sort_wire(&mut entries);
    }
    Ok((arena, entries))
}

fn has_negative_zero(value: &Value) -> bool {
    match value {
        Value::Float(x) => x.to_bits() == (-0.0f64).to_bits(),
        Value::Array(items) => items.iter().any(has_negative_zero),
        Value::Map(items) => items
            .iter()
            .any(|(k, v)| has_negative_zero(k) || has_negative_zero(v)),
        Value::Tag(_, inner) => has_negative_zero(inner),
        _ => false,
    }
}

// Validate before changing the value; retain only map permutations, not
// cloned payloads. Plans are consumed in the same postorder by normalize.
fn prepare(
    value: &Value,
    order: KeyOrder,
    plans: &mut Vec<Vec<usize>>,
    depth: usize,
) -> Result<(), crate::ser::Error> {
    if depth == 0 {
        return Err(crate::ser::Error::msg("recursion limit exceeded"));
    }
    match value {
        Value::Array(items) => {
            for item in items {
                prepare(item, order, plans, depth - 1)?;
            }
        }
        Value::Tag(_, inner) => prepare(inner, order, plans, depth - 1)?,
        Value::Map(pairs) => {
            for (key, value) in pairs {
                prepare(key, order, plans, depth - 1)?;
                prepare(value, order, plans, depth - 1)?;
            }
            let (_, entries) = ordered(pairs, order, false, depth - 1)?;
            let mut permutation = alloc::vec![0; entries.len()];
            for (destination, entry) in entries.iter().enumerate() {
                permutation[entry.original] = destination;
            }
            plans.push(permutation);
        }
        _ => {}
    }
    Ok(())
}

fn normalize(value: &mut Value, plans: &mut alloc::vec::IntoIter<Vec<usize>>) {
    match value {
        Value::Float(x) if x.is_nan() => *x = f64::NAN,
        Value::Array(items) => {
            for item in items {
                normalize(item, plans);
            }
        }
        Value::Tag(tag, inner) => {
            normalize(inner, plans);
            if matches!(*tag, 2 | 3) {
                if let Value::Bytes(bytes) = inner.as_mut() {
                    let first = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len());
                    bytes.drain(..first);
                    if let Some(integer) = small_bignum(*tag, bytes) {
                        *value = Value::Integer(integer);
                    }
                }
            }
        }
        Value::Map(pairs) => {
            for (key, value) in pairs.iter_mut() {
                normalize(key, plans);
                normalize(value, plans);
            }
            let mut permutation = plans.next().expect("validated map has a permutation");
            for i in 0..permutation.len() {
                while permutation[i] != i {
                    let destination = permutation[i];
                    pairs.swap(i, destination);
                    permutation.swap(i, destination);
                }
            }
        }
        _ => {}
    }
}

fn small_bignum(tag: u64, bytes: &[u8]) -> Option<Integer> {
    if bytes.len() > 8 {
        return None;
    }
    let mut raw = [0u8; 8];
    raw[8 - bytes.len()..].copy_from_slice(bytes);
    let raw = u64::from_be_bytes(raw);
    Some(if tag == 2 {
        Integer::from(raw)
    } else {
        Integer::try_from(-1 - i128::from(raw)).expect("CBOR negative range")
    })
}

#[derive(Default)]
struct Scratch {
    arena: Vec<u8>,
    entries: Vec<MapEntry>,
}

impl Scratch {
    #[inline]
    fn take_arena(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.arena)
    }

    #[inline]
    fn put_arena(&mut self, mut arena: Vec<u8>) {
        arena.clear();
        if arena.capacity() > self.arena.capacity() {
            self.arena = arena;
        }
    }

    #[inline]
    fn take_entries(&mut self, hint: usize) -> Vec<MapEntry> {
        let mut entries = core::mem::take(&mut self.entries);
        entries.clear();
        entries.reserve(hint.min(1024));
        entries
    }

    #[inline]
    fn put_entries(&mut self, mut entries: Vec<MapEntry>) {
        entries.clear();
        if entries.capacity() > self.entries.capacity() {
            self.entries = entries;
        }
    }
}

pub(crate) fn serialize_to_vec<T: ?Sized + ser::Serialize>(
    value: &T,
    order: KeyOrder,
) -> Result<Vec<u8>, crate::ser::Error> {
    let mut out = Vec::new();
    let mut scratch = Scratch::default();
    let mut saw_neg_zero = false;
    value.serialize(CanonicalSerializer {
        out: &mut out,
        scratch: &mut scratch,
        order,
        depth: crate::de::DEFAULT_RECURSION_LIMIT,
        saw_neg_zero: &mut saw_neg_zero,
    })?;
    Ok(out)
}

#[inline]
fn emit_canonical_float(
    out: &mut Vec<u8>,
    value: f64,
    zero: bool,
    saw_neg_zero: &mut bool,
) -> Result<(), crate::ser::Error> {
    let value = if value.is_nan() {
        f64::NAN
    } else if value.to_bits() == (-0.0f64).to_bits() {
        if zero {
            0.0
        } else {
            *saw_neg_zero = true;
            value
        }
    } else {
        value
    };
    Encoder::from(VecWriter(out))
        .float(value)
        .map_err(Into::into)
}

#[inline]
fn emit_int(out: &mut Vec<u8>, value: i128) -> Result<(), crate::ser::Error> {
    let mut enc = Encoder::from(VecWriter(out));
    if value < 0 {
        enc.negative((-1 - value) as u64)?;
    } else {
        enc.positive(value as u64)?;
    }
    Ok(())
}

// Replaces the single placeholder byte at `header_pos` with the definite
// header `(major, count)`, shifting the following body only when `count > 23`.
fn patch_definite_header(out: &mut Vec<u8>, header_pos: usize, major: u8, count: usize) {
    let count = count as u64;
    if count <= 23 {
        out[header_pos] = (major << 5) | count as u8;
        return;
    }
    let mut header = [0u8; 9];
    let mut slot = header.as_mut_slice();
    Encoder::from(&mut slot)
        .push_uint(major, count)
        .expect("9-byte header buffer is always large enough");
    let header_len = 9 - slot.len();
    let body_start = header_pos + 1;
    let body_end = out.len();
    out.resize(body_end + header_len - 1, 0);
    out.copy_within(body_start..body_end, header_pos + header_len);
    out[header_pos..header_pos + header_len].copy_from_slice(&header[..header_len]);
}

// Finalizes a tag 2 or 3 whose inner canonical CBOR item was just written at
// `body_start..out.len()`: byte-string payloads are reduced to minimal form
// (collapsing to plain integers when they fit in 64 bits), while non-bytes
// payloads simply receive the 1-byte tag prefix.
fn finalize_bignum_tag(
    out: &mut Vec<u8>,
    body_start: usize,
    tag_number: u64,
) -> Result<(), crate::ser::Error> {
    debug_assert!(matches!(tag_number, tag::BIGPOS | tag::BIGNEG));
    if out.get(body_start).is_some_and(|&b| (b >> 5) == 2) {
        let mut decoder = Decoder::from(&out[body_start..]);
        if let Ok(Header::Bytes(Some(len))) = decoder.pull_slice() {
            let payload_start = body_start + decoder.offset();
            let payload_end = payload_start + len;
            if payload_end == out.len() {
                let first = out[payload_start..payload_end]
                    .iter()
                    .position(|&b| b != 0)
                    .map_or(payload_end, |i| payload_start + i);
                let stripped_len = payload_end - first;
                if stripped_len <= 8 {
                    let mut raw = [0u8; 8];
                    raw[8 - stripped_len..].copy_from_slice(&out[first..payload_end]);
                    let raw = u64::from_be_bytes(raw);
                    out.truncate(body_start);
                    let mut enc = Encoder::from(VecWriter(out));
                    if tag_number == tag::BIGPOS {
                        enc.positive(raw)?;
                    } else {
                        enc.negative(raw)?;
                    }
                    return Ok(());
                }
                let mut prefix = [0u8; 10];
                prefix[0] = 0xc0 | tag_number as u8;
                let mut slot = &mut prefix[1..];
                Encoder::from(&mut slot)
                    .push_uint(2, stripped_len as u64)
                    .expect("9-byte header buffer is always large enough");
                let prefix_len = 10 - slot.len();
                let new_end = body_start + prefix_len + stripped_len;
                if new_end > out.len() {
                    out.resize(new_end, 0);
                }
                out.copy_within(first..payload_end, body_start + prefix_len);
                out[body_start..body_start + prefix_len].copy_from_slice(&prefix[..prefix_len]);
                out.truncate(new_end);
                return Ok(());
            }
        }
    }

    let end = out.len();
    out.push(0);
    out.copy_within(body_start..end, body_start + 1);
    out[body_start] = 0xc0 | tag_number as u8;
    Ok(())
}

struct MapEntry {
    key: Range<usize>,
    equiv: Range<usize>,
    val: Range<usize>,
}

fn finish_canonical_map(
    out: &mut Vec<u8>,
    arena: &[u8],
    entries: &mut [MapEntry],
    order: KeyOrder,
    has_neg_zero: bool,
) -> Result<(), crate::ser::Error> {
    let cmp_wire = |a: &MapEntry, b: &MapEntry| match order {
        KeyOrder::Bytewise => arena[a.key.clone()].cmp(&arena[b.key.clone()]),
        KeyOrder::LengthFirst => a
            .key
            .len()
            .cmp(&b.key.len())
            .then_with(|| arena[a.key.clone()].cmp(&arena[b.key.clone()])),
    };

    if !has_neg_zero {
        let mut sorted = true;
        for w in entries.windows(2) {
            match cmp_wire(&w[0], &w[1]) {
                core::cmp::Ordering::Less => {}
                core::cmp::Ordering::Equal => {
                    return Err(crate::ser::Error::msg("duplicate map key"));
                }
                core::cmp::Ordering::Greater => {
                    sorted = false;
                    break;
                }
            }
        }
        if !sorted {
            entries.sort_unstable_by(cmp_wire);
            if entries
                .windows(2)
                .any(|w| arena[w[0].key.clone()] == arena[w[1].key.clone()])
            {
                return Err(crate::ser::Error::msg("duplicate map key"));
            }
        }
    } else {
        entries.sort_unstable_by(|a, b| arena[a.equiv.clone()].cmp(&arena[b.equiv.clone()]));
        if entries
            .windows(2)
            .any(|w| arena[w[0].equiv.clone()] == arena[w[1].equiv.clone()])
        {
            return Err(crate::ser::Error::msg("duplicate map key"));
        }
        entries.sort_unstable_by(cmp_wire);
    }

    Encoder::from(VecWriter(out)).map(Some(entries.len()))?;
    out.reserve(arena.len());
    for entry in entries.iter() {
        if entry.key.end == entry.val.start {
            out.extend_from_slice(&arena[entry.key.start..entry.val.end]);
        } else {
            out.extend_from_slice(&arena[entry.key.clone()]);
            out.extend_from_slice(&arena[entry.val.clone()]);
        }
    }
    Ok(())
}

// Re-encodes one complete CBOR item from wire bytes directly into canonical
// CBOR. Used for `RawValue` (preserving `undefined` and simple values) and
// for computing signed-zero equivalence keys (`zero = true`).
fn canonicalize_wire_bytes(
    bytes: &[u8],
    out: &mut Vec<u8>,
    order: KeyOrder,
    zero: bool,
    depth: usize,
    saw_neg_zero: &mut bool,
) -> Result<(), crate::ser::Error> {
    let mut decoder = Decoder::from(bytes);
    let header = decoder.pull_slice().map_err(crate::ser::Error::custom)?;
    canonicalize_wire_header(&mut decoder, header, out, order, zero, depth, saw_neg_zero)?;
    if !decoder.is_exhausted() {
        return Err(crate::ser::Error::msg("trailing data after raw CBOR item"));
    }
    Ok(())
}

fn canonicalize_wire_header(
    decoder: &mut Decoder<&[u8]>,
    header: Header,
    out: &mut Vec<u8>,
    order: KeyOrder,
    zero: bool,
    depth: usize,
    saw_neg_zero: &mut bool,
) -> Result<(), crate::ser::Error> {
    if depth == 0 {
        return Err(crate::ser::Error::msg("recursion limit exceeded"));
    }

    match header {
        Header::Positive(x) => Encoder::from(VecWriter(out)).positive(x)?,
        Header::Negative(x) => Encoder::from(VecWriter(out)).negative(x)?,
        Header::Simple(x) => Encoder::from(VecWriter(out)).simple(x)?,
        Header::Float(x) => emit_canonical_float(out, x, zero, saw_neg_zero)?,
        Header::Break => return Err(crate::ser::Error::msg("unexpected break")),

        Header::Bytes(Some(len)) => {
            let body = decoder.borrow_body(len)?;
            Encoder::from(VecWriter(out)).bytes(body)?;
        }
        Header::Bytes(None) => {
            let mut body = Vec::new();
            decoder
                .bytes_body(None, &mut body)
                .map_err(crate::ser::Error::custom)?;
            Encoder::from(VecWriter(out)).bytes(&body)?;
        }

        Header::Text(Some(len)) => {
            let body = decoder.borrow_body(len)?;
            let text =
                core::str::from_utf8(body).map_err(|_| crate::ser::Error::msg("invalid UTF-8"))?;
            Encoder::from(VecWriter(out)).text(text)?;
        }
        Header::Text(None) => {
            let mut body = String::new();
            decoder
                .text_body(None, &mut body)
                .map_err(crate::ser::Error::custom)?;
            Encoder::from(VecWriter(out)).text(&body)?;
        }

        Header::Tag(t @ (tag::BIGPOS | tag::BIGNEG)) => {
            let body_start = out.len();
            let inner = decoder.pull_slice().map_err(crate::ser::Error::custom)?;
            canonicalize_wire_header(decoder, inner, out, order, zero, depth - 1, saw_neg_zero)?;
            finalize_bignum_tag(out, body_start, t)?;
        }
        Header::Tag(t) => {
            Encoder::from(VecWriter(out)).tag(t)?;
            let inner = decoder.pull_slice().map_err(crate::ser::Error::custom)?;
            canonicalize_wire_header(decoder, inner, out, order, zero, depth - 1, saw_neg_zero)?;
        }

        Header::Array(Some(len)) => {
            Encoder::from(VecWriter(out)).array(Some(len))?;
            for _ in 0..len {
                let elem = decoder.pull_slice().map_err(crate::ser::Error::custom)?;
                canonicalize_wire_header(decoder, elem, out, order, zero, depth - 1, saw_neg_zero)?;
            }
        }
        Header::Array(None) => {
            let header_pos = out.len();
            out.push(0);
            let mut count = 0usize;
            loop {
                match decoder.pull_slice().map_err(crate::ser::Error::custom)? {
                    Header::Break => break,
                    elem => {
                        canonicalize_wire_header(
                            decoder,
                            elem,
                            out,
                            order,
                            zero,
                            depth - 1,
                            saw_neg_zero,
                        )?;
                        count += 1;
                    }
                }
            }
            patch_definite_header(out, header_pos, 4, count);
        }

        Header::Map(len) => {
            let mut arena = Vec::new();
            let mut entries = Vec::with_capacity(len.unwrap_or(0).min(1024));
            let mut has_neg_zero = false;
            let mut remaining = len;

            loop {
                if remaining == Some(0) {
                    break;
                }
                let key_header = decoder.pull_slice().map_err(crate::ser::Error::custom)?;
                if remaining.is_none() && key_header == Header::Break {
                    break;
                }
                let key_start = arena.len();
                let mut key_neg_zero = false;
                canonicalize_wire_header(
                    decoder,
                    key_header,
                    &mut arena,
                    order,
                    zero,
                    depth - 1,
                    &mut key_neg_zero,
                )?;
                let key_range = key_start..arena.len();
                let equiv = if !zero && key_neg_zero {
                    has_neg_zero = true;
                    *saw_neg_zero = true;
                    let equiv_start = arena.len();
                    let key_copy = arena[key_range.clone()].to_vec();
                    let mut ignored = false;
                    canonicalize_wire_bytes(
                        &key_copy,
                        &mut arena,
                        order,
                        true,
                        depth - 1,
                        &mut ignored,
                    )?;
                    equiv_start..arena.len()
                } else {
                    key_range.clone()
                };

                let val_header = decoder.pull_slice().map_err(crate::ser::Error::custom)?;
                let val_start = arena.len();
                canonicalize_wire_header(
                    decoder,
                    val_header,
                    &mut arena,
                    order,
                    zero,
                    depth - 1,
                    saw_neg_zero,
                )?;
                let val_range = val_start..arena.len();
                entries.push(MapEntry {
                    key: key_range,
                    equiv,
                    val: val_range,
                });
                if let Some(n) = &mut remaining {
                    *n -= 1;
                }
            }
            finish_canonical_map(out, &arena, &mut entries, order, has_neg_zero)?;
        }
    }
    Ok(())
}

struct CanonicalSerializer<'a> {
    out: &'a mut Vec<u8>,
    scratch: &'a mut Scratch,
    order: KeyOrder,
    depth: usize,
    saw_neg_zero: &'a mut bool,
}

impl<'a> CanonicalSerializer<'a> {
    #[inline]
    fn check_depth(&self) -> Result<usize, crate::ser::Error> {
        self.depth
            .checked_sub(1)
            .ok_or_else(|| crate::ser::Error::msg("recursion limit exceeded"))
    }

    #[inline]
    fn sub(&mut self, depth: usize) -> CanonicalSerializer<'_> {
        CanonicalSerializer {
            out: self.out,
            scratch: self.scratch,
            order: self.order,
            depth,
            saw_neg_zero: self.saw_neg_zero,
        }
    }

    #[inline]
    fn with_depth(mut self, depth: usize) -> Self {
        self.depth = depth;
        self
    }

    #[inline]
    fn into_map(self, len: usize, depth: usize) -> CanonicalMap<'a> {
        let arena = self.scratch.take_arena();
        let entries = self.scratch.take_entries(len);
        CanonicalMap {
            out: self.out,
            scratch: self.scratch,
            order: self.order,
            depth,
            saw_neg_zero: self.saw_neg_zero,
            arena,
            entries,
            pending_key: None,
            has_neg_zero: false,
        }
    }

    #[inline]
    fn into_struct(
        self,
        shape: StructShape,
        keys: &'static str,
        len: usize,
        depth: usize,
    ) -> CanonicalStruct<'a> {
        match shape {
            StructShape::Array => {
                let header_pos = self.out.len();
                self.out.push(0);
                CanonicalStruct::Array(CanonicalSeq {
                    ser: self.with_depth(depth),
                    header: ArrayHeader::Deferred(header_pos),
                    count: 0,
                })
            }
            StructShape::Map => CanonicalStruct::Map {
                map: self.into_map(len, depth),
                keys,
                key_cursor: KeyCursor::default(),
            },
        }
    }
}

impl<'a> ser::Serializer for CanonicalSerializer<'a> {
    type Ok = ();
    type Error = crate::ser::Error;

    type SerializeSeq = CanonicalSeq<'a>;
    type SerializeTuple = CanonicalSeq<'a>;
    type SerializeTupleStruct = CanonicalSeq<'a>;
    type SerializeTupleVariant = CanonicalTupleVariant<'a>;
    type SerializeMap = CanonicalMap<'a>;
    type SerializeStruct = CanonicalStruct<'a>;
    type SerializeStructVariant = CanonicalStruct<'a>;

    #[inline]
    fn serialize_bool(self, v: bool) -> Result<(), crate::ser::Error> {
        self.check_depth()?;
        Encoder::from(VecWriter(self.out)).simple(if v { simple::TRUE } else { simple::FALSE })?;
        Ok(())
    }

    #[inline]
    fn serialize_i8(self, v: i8) -> Result<(), crate::ser::Error> {
        self.check_depth()?;
        if v >= 0 {
            if v <= 23 {
                self.out.push(v as u8);
            } else {
                self.out.extend_from_slice(&[24, v as u8]);
            }
        } else {
            let n = (v ^ !0) as u8;
            if n <= 23 {
                self.out.push(0x20 | n);
            } else {
                self.out.extend_from_slice(&[0x38, n]);
            }
        }
        Ok(())
    }

    #[inline]
    fn serialize_i16(self, v: i16) -> Result<(), crate::ser::Error> {
        self.check_depth()?;
        let mut enc = Encoder::from(VecWriter(self.out));
        if v >= 0 {
            enc.push_u16(0, v as u16)?;
        } else {
            enc.push_u16(1, (v ^ !0) as u16)?;
        }
        Ok(())
    }

    #[inline]
    fn serialize_i32(self, v: i32) -> Result<(), crate::ser::Error> {
        self.check_depth()?;
        let mut enc = Encoder::from(VecWriter(self.out));
        if v >= 0 {
            enc.push_u32(0, v as u32)?;
        } else {
            enc.push_u32(1, (v ^ !0) as u32)?;
        }
        Ok(())
    }

    #[inline]
    fn serialize_i64(self, v: i64) -> Result<(), crate::ser::Error> {
        self.check_depth()?;
        let mut enc = Encoder::from(VecWriter(self.out));
        if v < 0 {
            enc.negative((v ^ !0) as u64)?;
        } else {
            enc.positive(v as u64)?;
        }
        Ok(())
    }

    #[inline]
    fn serialize_i128(self, v: i128) -> Result<(), crate::ser::Error> {
        self.check_depth()?;
        let mut enc = Encoder::from(VecWriter(self.out));
        if v >= 0 {
            if let Ok(n) = u64::try_from(v) {
                enc.positive(n)?;
                return Ok(());
            }
            let bytes = (v as u128).to_be_bytes();
            let first = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len());
            enc.tag(tag::BIGPOS)?;
            enc.bytes(&bytes[first..])?;
        } else {
            let inv = (v as u128) ^ !0;
            if let Ok(n) = u64::try_from(inv) {
                enc.negative(n)?;
                return Ok(());
            }
            let bytes = inv.to_be_bytes();
            let first = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len());
            enc.tag(tag::BIGNEG)?;
            enc.bytes(&bytes[first..])?;
        }
        Ok(())
    }

    #[inline]
    fn serialize_u8(self, v: u8) -> Result<(), crate::ser::Error> {
        self.check_depth()?;
        if v <= 23 {
            self.out.push(v);
        } else {
            self.out.extend_from_slice(&[24, v]);
        }
        Ok(())
    }

    #[inline]
    fn serialize_u16(self, v: u16) -> Result<(), crate::ser::Error> {
        self.check_depth()?;
        Encoder::from(VecWriter(self.out)).push_u16(0, v)?;
        Ok(())
    }

    #[inline]
    fn serialize_u32(self, v: u32) -> Result<(), crate::ser::Error> {
        self.check_depth()?;
        Encoder::from(VecWriter(self.out)).push_u32(0, v)?;
        Ok(())
    }

    #[inline]
    fn serialize_u64(self, v: u64) -> Result<(), crate::ser::Error> {
        self.check_depth()?;
        Encoder::from(VecWriter(self.out)).positive(v)?;
        Ok(())
    }

    #[inline]
    fn serialize_u128(self, v: u128) -> Result<(), crate::ser::Error> {
        self.check_depth()?;
        let mut enc = Encoder::from(VecWriter(self.out));
        if let Ok(n) = u64::try_from(v) {
            enc.positive(n)?;
            return Ok(());
        }
        let bytes = v.to_be_bytes();
        let first = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len());
        enc.tag(tag::BIGPOS)?;
        enc.bytes(&bytes[first..])?;
        Ok(())
    }

    #[inline]
    fn serialize_f32(self, v: f32) -> Result<(), crate::ser::Error> {
        self.check_depth()?;
        emit_canonical_float(self.out, f64::from(v), false, self.saw_neg_zero)
    }

    #[inline]
    fn serialize_f64(self, v: f64) -> Result<(), crate::ser::Error> {
        self.check_depth()?;
        emit_canonical_float(self.out, v, false, self.saw_neg_zero)
    }

    #[inline]
    fn serialize_char(self, v: char) -> Result<(), crate::ser::Error> {
        let mut buf = [0u8; 4];
        self.serialize_str(v.encode_utf8(&mut buf))
    }

    #[inline]
    fn serialize_str(self, v: &str) -> Result<(), crate::ser::Error> {
        self.check_depth()?;
        Encoder::from(VecWriter(self.out)).text(v)?;
        Ok(())
    }

    #[inline]
    fn serialize_bytes(self, v: &[u8]) -> Result<(), crate::ser::Error> {
        self.check_depth()?;
        Encoder::from(VecWriter(self.out)).bytes(v)?;
        Ok(())
    }

    #[inline]
    fn serialize_none(self) -> Result<(), crate::ser::Error> {
        self.serialize_unit()
    }

    #[inline]
    fn serialize_some<T: ?Sized + ser::Serialize>(
        self,
        value: &T,
    ) -> Result<(), crate::ser::Error> {
        value.serialize(self)
    }

    #[inline]
    fn serialize_unit(self) -> Result<(), crate::ser::Error> {
        self.check_depth()?;
        Encoder::from(VecWriter(self.out)).simple(simple::NULL)?;
        Ok(())
    }

    #[inline]
    fn serialize_unit_struct(self, name: &'static str) -> Result<(), crate::ser::Error> {
        let next = self.check_depth()?;
        if let Some(t) = parse_struct_marker(name).and_then(|m| m.tag) {
            if next == 0 {
                return Err(crate::ser::Error::msg("recursion limit exceeded"));
            }
            Encoder::from(VecWriter(&mut *self.out)).tag(t)?;
        }
        Encoder::from(VecWriter(self.out)).simple(simple::NULL)?;
        Ok(())
    }

    #[inline]
    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
    ) -> Result<(), crate::ser::Error> {
        self.serialize_str(variant)
    }

    #[inline]
    fn serialize_newtype_struct<T: ?Sized + ser::Serialize>(
        self,
        name: &'static str,
        value: &T,
    ) -> Result<(), crate::ser::Error> {
        if name == crate::raw::NAME {
            return value.serialize(crate::raw::RawBytesSerializer {
                write: |bytes: &[u8]| {
                    canonicalize_wire_bytes(
                        bytes,
                        self.out,
                        self.order,
                        false,
                        self.depth,
                        self.saw_neg_zero,
                    )
                },
            });
        }

        if let Some(t) = parse_struct_marker(name).and_then(|m| m.tag) {
            let next = self.check_depth()?;
            if matches!(t, tag::BIGPOS | tag::BIGNEG) {
                let body_start = self.out.len();
                let mut ser = self.with_depth(next);
                value.serialize(ser.sub(next))?;
                return finalize_bignum_tag(ser.out, body_start, t);
            }
            Encoder::from(VecWriter(&mut *self.out)).tag(t)?;
            return value.serialize(self.with_depth(next));
        }

        value.serialize(self)
    }

    #[inline]
    fn serialize_newtype_variant<T: ?Sized + ser::Serialize>(
        self,
        name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<(), crate::ser::Error> {
        match (name, variant) {
            (crate::simple::NAME, crate::simple::VALUE) => {
                self.check_depth()?;
                let simple = value
                    .serialize(crate::simple::SimpleValueSerializer)
                    .map_err(|_| crate::ser::Error::msg("expected CBOR simple value"))?;
                Encoder::from(VecWriter(self.out)).simple(simple.value())?;
                Ok(())
            }
            (crate::tag::NAME, crate::tag::UNTAGGED) => value.serialize(self),
            _ => {
                let next = self.check_depth()?;
                let mut enc = Encoder::from(VecWriter(&mut *self.out));
                enc.map(Some(1))?;
                enc.text(variant)?;
                value.serialize(self.with_depth(next))
            }
        }
    }

    #[inline]
    fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, crate::ser::Error> {
        let next = self.check_depth()?;
        let header = match len {
            Some(len) => {
                Encoder::from(VecWriter(&mut *self.out)).array(Some(len))?;
                ArrayHeader::Known(len)
            }
            None => {
                let pos = self.out.len();
                self.out.push(0);
                ArrayHeader::Deferred(pos)
            }
        };
        Ok(CanonicalSeq {
            ser: self.with_depth(next),
            header,
            count: 0,
        })
    }

    #[inline]
    fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple, crate::ser::Error> {
        self.serialize_seq(Some(len))
    }

    #[inline]
    fn serialize_tuple_struct(
        self,
        name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleStruct, crate::ser::Error> {
        let mut depth = self.check_depth()?;
        if let Some(t) = parse_struct_marker(name).and_then(|m| m.tag) {
            depth = depth
                .checked_sub(1)
                .ok_or_else(|| crate::ser::Error::msg("recursion limit exceeded"))?;
            Encoder::from(VecWriter(&mut *self.out)).tag(t)?;
        }
        Encoder::from(VecWriter(&mut *self.out)).array(Some(len))?;
        Ok(CanonicalSeq {
            ser: self.with_depth(depth),
            header: ArrayHeader::Known(len),
            count: 0,
        })
    }

    #[inline]
    fn serialize_tuple_variant(
        self,
        name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleVariant, crate::ser::Error> {
        let next = self.check_depth()?;
        if (name, variant) == (crate::tag::NAME, crate::tag::TAGGED) {
            return Ok(CanonicalTupleVariant::Tag {
                ser: self.with_depth(next),
                tag: None,
                done: false,
            });
        }
        let inner_depth = next
            .checked_sub(1)
            .ok_or_else(|| crate::ser::Error::msg("recursion limit exceeded"))?;
        let mut enc = Encoder::from(VecWriter(&mut *self.out));
        enc.map(Some(1))?;
        enc.text(variant)?;
        enc.array(Some(len))?;
        Ok(CanonicalTupleVariant::Tuple(CanonicalSeq {
            ser: self.with_depth(inner_depth),
            header: ArrayHeader::Known(len),
            count: 0,
        }))
    }

    #[inline]
    fn serialize_map(self, len: Option<usize>) -> Result<Self::SerializeMap, crate::ser::Error> {
        let next = self.check_depth()?;
        Ok(self.into_map(len.unwrap_or(0), next))
    }

    #[inline]
    fn serialize_struct(
        self,
        name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStruct, crate::ser::Error> {
        let marker = parse_struct_marker(name);
        let tag = marker.as_ref().and_then(|m| m.tag);
        let keys = marker.as_ref().map_or("", |m| m.keys);
        let shape = marker.as_ref().map_or(StructShape::Map, |m| m.shape);
        let mut depth = self.check_depth()?;
        if let Some(t) = tag {
            depth = depth
                .checked_sub(1)
                .ok_or_else(|| crate::ser::Error::msg("recursion limit exceeded"))?;
            Encoder::from(VecWriter(&mut *self.out)).tag(t)?;
        }
        Ok(self.into_struct(shape, keys, len, depth))
    }

    #[inline]
    fn serialize_struct_variant(
        self,
        name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStructVariant, crate::ser::Error> {
        let marker = parse_struct_marker(name);
        let keys = marker.as_ref().map_or("", |m| m.keys);
        let shape = marker.as_ref().map_or(StructShape::Map, |m| m.shape);
        let next = self.check_depth()?;
        let inner_depth = next
            .checked_sub(1)
            .ok_or_else(|| crate::ser::Error::msg("recursion limit exceeded"))?;
        let mut enc = Encoder::from(VecWriter(&mut *self.out));
        enc.map(Some(1))?;
        enc.text(variant)?;
        Ok(self.into_struct(shape, keys, len, inner_depth))
    }

    #[inline]
    fn is_human_readable(&self) -> bool {
        false
    }
}

enum ArrayHeader {
    Known(usize),
    Deferred(usize),
}

struct CanonicalSeq<'a> {
    ser: CanonicalSerializer<'a>,
    header: ArrayHeader,
    count: usize,
}

impl CanonicalSeq<'_> {
    #[inline]
    fn push<T: ?Sized + ser::Serialize>(&mut self, value: &T) -> Result<(), crate::ser::Error> {
        let depth = self.ser.depth;
        value.serialize(self.ser.sub(depth))?;
        self.count += 1;
        Ok(())
    }

    #[inline]
    fn finish(self) -> Result<(), crate::ser::Error> {
        match self.header {
            ArrayHeader::Known(len) if len != self.count => {
                return Err(crate::ser::Error::msg(
                    "array length does not match the number of elements",
                ));
            }
            ArrayHeader::Known(_) => {}
            ArrayHeader::Deferred(pos) => patch_definite_header(self.ser.out, pos, 4, self.count),
        }
        Ok(())
    }
}

impl ser::SerializeSeq for CanonicalSeq<'_> {
    type Ok = ();
    type Error = crate::ser::Error;

    #[inline]
    fn serialize_element<T: ?Sized + ser::Serialize>(
        &mut self,
        value: &T,
    ) -> Result<(), crate::ser::Error> {
        self.push(value)
    }

    #[inline]
    fn end(self) -> Result<(), crate::ser::Error> {
        self.finish()
    }
}

impl ser::SerializeTuple for CanonicalSeq<'_> {
    type Ok = ();
    type Error = crate::ser::Error;

    #[inline]
    fn serialize_element<T: ?Sized + ser::Serialize>(
        &mut self,
        value: &T,
    ) -> Result<(), crate::ser::Error> {
        self.push(value)
    }

    #[inline]
    fn end(self) -> Result<(), crate::ser::Error> {
        self.finish()
    }
}

impl ser::SerializeTupleStruct for CanonicalSeq<'_> {
    type Ok = ();
    type Error = crate::ser::Error;

    #[inline]
    fn serialize_field<T: ?Sized + ser::Serialize>(
        &mut self,
        value: &T,
    ) -> Result<(), crate::ser::Error> {
        self.push(value)
    }

    #[inline]
    fn end(self) -> Result<(), crate::ser::Error> {
        self.finish()
    }
}

enum CanonicalTupleVariant<'a> {
    Tag {
        ser: CanonicalSerializer<'a>,
        tag: Option<u64>,
        done: bool,
    },
    Tuple(CanonicalSeq<'a>),
}

impl ser::SerializeTupleVariant for CanonicalTupleVariant<'_> {
    type Ok = ();
    type Error = crate::ser::Error;

    #[inline]
    fn serialize_field<T: ?Sized + ser::Serialize>(
        &mut self,
        value: &T,
    ) -> Result<(), crate::ser::Error> {
        match self {
            Self::Tag { ser, tag, done } => {
                if tag.is_none() {
                    let t = value
                        .serialize(crate::tag::TagNumberSerializer)
                        .map_err(|_| crate::ser::Error::msg("expected tag"))?;
                    *tag = Some(t);
                    return Ok(());
                }
                if *done {
                    return Err(crate::ser::Error::msg("invalid tag input"));
                }
                let t = tag.expect("tag number was recorded");
                let depth = ser.depth;
                if matches!(t, tag::BIGPOS | tag::BIGNEG) {
                    let body_start = ser.out.len();
                    value.serialize(ser.sub(depth))?;
                    finalize_bignum_tag(ser.out, body_start, t)?;
                } else {
                    Encoder::from(VecWriter(&mut *ser.out)).tag(t)?;
                    value.serialize(ser.sub(depth))?;
                }
                *done = true;
                Ok(())
            }
            Self::Tuple(seq) => seq.push(value),
        }
    }

    #[inline]
    fn end(self) -> Result<(), crate::ser::Error> {
        match self {
            Self::Tag {
                tag: Some(_),
                done: true,
                ..
            } => Ok(()),
            Self::Tag { .. } => Err(crate::ser::Error::msg("invalid tag input")),
            Self::Tuple(seq) => seq.finish(),
        }
    }
}

struct CanonicalMap<'a> {
    out: &'a mut Vec<u8>,
    scratch: &'a mut Scratch,
    order: KeyOrder,
    depth: usize,
    saw_neg_zero: &'a mut bool,
    arena: Vec<u8>,
    entries: Vec<MapEntry>,
    pending_key: Option<(Range<usize>, Range<usize>)>,
    has_neg_zero: bool,
}

impl CanonicalMap<'_> {
    #[inline]
    fn finish(mut self) -> Result<(), crate::ser::Error> {
        let res = finish_canonical_map(
            self.out,
            &self.arena,
            &mut self.entries,
            self.order,
            self.has_neg_zero,
        );
        self.scratch.put_arena(self.arena);
        self.scratch.put_entries(self.entries);
        res
    }
}

impl ser::SerializeMap for CanonicalMap<'_> {
    type Ok = ();
    type Error = crate::ser::Error;

    #[inline]
    fn serialize_key<T: ?Sized + ser::Serialize>(
        &mut self,
        key: &T,
    ) -> Result<(), crate::ser::Error> {
        let start = self.arena.len();
        let mut key_neg_zero = false;
        key.serialize(CanonicalSerializer {
            out: &mut self.arena,
            scratch: self.scratch,
            order: self.order,
            depth: self.depth,
            saw_neg_zero: &mut key_neg_zero,
        })?;
        let key_range = start..self.arena.len();
        let equiv = if key_neg_zero {
            self.has_neg_zero = true;
            *self.saw_neg_zero = true;
            let equiv_start = self.arena.len();
            let key_copy = self.arena[key_range.clone()].to_vec();
            let mut ignored = false;
            canonicalize_wire_bytes(
                &key_copy,
                &mut self.arena,
                self.order,
                true,
                self.depth,
                &mut ignored,
            )?;
            equiv_start..self.arena.len()
        } else {
            key_range.clone()
        };
        self.pending_key = Some((key_range, equiv));
        Ok(())
    }

    #[inline]
    fn serialize_value<T: ?Sized + ser::Serialize>(
        &mut self,
        value: &T,
    ) -> Result<(), crate::ser::Error> {
        let (key, equiv) = self
            .pending_key
            .take()
            .ok_or_else(|| crate::ser::Error::msg("serialize_value called before serialize_key"))?;
        let val_start = self.arena.len();
        value.serialize(CanonicalSerializer {
            out: &mut self.arena,
            scratch: self.scratch,
            order: self.order,
            depth: self.depth,
            saw_neg_zero: self.saw_neg_zero,
        })?;
        let val = val_start..self.arena.len();
        self.entries.push(MapEntry { key, equiv, val });
        Ok(())
    }

    #[inline]
    fn end(self) -> Result<(), crate::ser::Error> {
        self.finish()
    }
}

enum CanonicalStruct<'a> {
    Array(CanonicalSeq<'a>),
    Map {
        map: CanonicalMap<'a>,
        keys: &'static str,
        key_cursor: KeyCursor,
    },
}

impl CanonicalStruct<'_> {
    #[inline]
    fn field<T: ?Sized + ser::Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), crate::ser::Error> {
        match self {
            Self::Array(seq) => seq.push(value),
            Self::Map {
                map,
                keys,
                key_cursor,
            } => {
                let key_start = map.arena.len();
                let (mapped, next) = key_for_field_cursor(keys, *key_cursor, key);
                *key_cursor = next;
                match mapped {
                    Some(n) => emit_int(&mut map.arena, n)?,
                    None => Encoder::from(VecWriter(&mut map.arena)).text(key)?,
                }
                let key_range = key_start..map.arena.len();
                let val_start = map.arena.len();
                value.serialize(CanonicalSerializer {
                    out: &mut map.arena,
                    scratch: map.scratch,
                    order: map.order,
                    depth: map.depth,
                    saw_neg_zero: map.saw_neg_zero,
                })?;
                let val_range = val_start..map.arena.len();
                map.entries.push(MapEntry {
                    equiv: key_range.clone(),
                    key: key_range,
                    val: val_range,
                });
                Ok(())
            }
        }
    }

    #[inline]
    fn finish(self) -> Result<(), crate::ser::Error> {
        match self {
            Self::Array(seq) => seq.finish(),
            Self::Map { map, .. } => map.finish(),
        }
    }
}

impl ser::SerializeStruct for CanonicalStruct<'_> {
    type Ok = ();
    type Error = crate::ser::Error;

    #[inline]
    fn serialize_field<T: ?Sized + ser::Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), crate::ser::Error> {
        self.field(key, value)
    }

    #[inline]
    fn end(self) -> Result<(), crate::ser::Error> {
        self.finish()
    }
}

impl ser::SerializeStructVariant for CanonicalStruct<'_> {
    type Ok = ();
    type Error = crate::ser::Error;

    #[inline]
    fn serialize_field<T: ?Sized + ser::Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), crate::ser::Error> {
        self.field(key, value)
    }

    #[inline]
    fn end(self) -> Result<(), crate::ser::Error> {
        self.finish()
    }
}

fn encode<W: crate::io::Write>(
    value: &Value,
    enc: &mut crate::core::Encoder<W>,
    order: KeyOrder,
    zero: bool,
    depth: usize,
) -> Result<(), crate::ser::Error> {
    if depth == 0 {
        return Err(crate::ser::Error::msg("recursion limit exceeded"));
    }
    match value {
        Value::Integer(integer) => {
            let integer = i128::from(*integer);
            if integer < 0 {
                enc.negative((-1 - integer) as u64)?;
            } else {
                enc.positive(integer as u64)?;
            }
        }
        Value::Bytes(bytes) => enc.bytes(bytes)?,
        Value::Text(text) => enc.text(text)?,
        Value::Bool(value) => enc.simple(if *value { 21 } else { 20 })?,
        Value::Null => enc.simple(22)?,
        Value::Simple(value) => enc.simple(value.value())?,
        Value::Float(value) => enc.float(if value.is_nan() {
            f64::NAN
        } else if zero && *value == 0.0 {
            0.0
        } else {
            *value
        })?,
        Value::Tag(tag @ (2 | 3), inner) if matches!(inner.as_ref(), Value::Bytes(_)) => {
            let Value::Bytes(bytes) = inner.as_ref() else {
                unreachable!()
            };
            let first = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len());
            let bytes = &bytes[first..];
            if let Some(integer) = small_bignum(*tag, bytes) {
                encode(&Value::Integer(integer), enc, order, zero, depth)?;
            } else {
                enc.tag(*tag)?;
                enc.bytes(bytes)?;
            }
        }
        Value::Tag(tag, inner) => {
            enc.tag(*tag)?;
            encode(inner, enc, order, zero, depth - 1)?;
        }
        Value::Array(items) => {
            enc.array(Some(items.len()))?;
            for item in items {
                encode(item, enc, order, zero, depth - 1)?;
            }
        }
        Value::Map(pairs) => {
            let (arena, entries) = ordered(pairs, order, zero, depth - 1)?;
            enc.map(Some(entries.len()))?;
            for entry in entries {
                enc.write_all(&arena[entry.encoded])?;
                encode(entry.value, enc, order, zero, depth - 1)?;
            }
        }
    }
    Ok(())
}
