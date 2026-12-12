//! Deterministic encoding support (RFC 8949 §4.2).

use alloc::vec::Vec;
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
        let mut scratch = Scratch::default();
        prepare(
            self,
            order,
            &mut plans,
            &mut scratch,
            crate::de::DEFAULT_RECURSION_LIMIT,
        )
        .map_err(Error::custom)?;
        normalize(self, &mut plans.into_iter());
        Ok(())
    }
}

fn prepare(
    value: &Value,
    order: KeyOrder,
    plans: &mut Vec<Vec<usize>>,
    scratch: &mut Scratch,
    depth: usize,
) -> Result<(), crate::ser::Error> {
    if depth == 0 {
        return Err(crate::ser::Error::msg("recursion limit exceeded"));
    }
    match value {
        Value::Array(items) => {
            for item in items {
                prepare(item, order, plans, scratch, depth - 1)?;
            }
        }
        Value::Tag(_, inner) => prepare(inner, order, plans, scratch, depth - 1)?,
        Value::Map(pairs) => {
            for (key, value) in pairs {
                prepare(key, order, plans, scratch, depth - 1)?;
                prepare(value, order, plans, scratch, depth - 1)?;
            }
            // Reuse canonical key encoding and sorting. Plan the swaps before
            // touching the value so even a nested duplicate is transactional.
            let mut arena = scratch.take_arena();
            let mut entries = scratch.take_entries(pairs.len());
            let mut has_neg_zero = false;
            for (index, (key, _)) in pairs.iter().enumerate() {
                let key = CanonicalSerializer {
                    out: &mut arena,
                    scratch,
                    order,
                    depth: depth - 1,
                    saw_neg_zero: &mut has_neg_zero,
                }
                .key(|ser| ser::Serialize::serialize(key, ser))?;
                entries.push(MapEntry {
                    key,
                    value_start: arena.len(),
                    payload: index,
                });
            }
            let sorted = sort_entries(&arena, &mut entries, order, has_neg_zero)?;
            if sorted {
                plans.push(Vec::new());
            } else {
                let mut permutation = alloc::vec![0; entries.len()];
                for (destination, entry) in entries.iter().enumerate() {
                    permutation[entry.payload] = destination;
                }
                plans.push(permutation);
            }
            scratch.put_arena(arena);
            scratch.put_entries(entries);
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

// Store each boundary once. Only a key containing -0 has an extra
// equivalence encoding between the wire key and the start of its value.
struct MapEntry {
    key: Range<usize>,
    value_start: usize,
    // End of the value in a byte arena, or the original index when planning
    // a permutation for Value::canonicalize.
    payload: usize,
}

impl MapEntry {
    fn equivalent(&self) -> Range<usize> {
        if self.key.end == self.value_start {
            self.key.clone()
        } else {
            self.key.end..self.value_start
        }
    }
}

// Returns true when the original arena is already in wire order.
fn sort_entries(
    arena: &[u8],
    entries: &mut [MapEntry],
    order: KeyOrder,
    has_neg_zero: bool,
) -> Result<bool, crate::ser::Error> {
    let cmp_wire = |a: &MapEntry, b: &MapEntry| match order {
        KeyOrder::Bytewise => arena[a.key.clone()].cmp(&arena[b.key.clone()]),
        KeyOrder::LengthFirst => a
            .key
            .len()
            .cmp(&b.key.len())
            .then_with(|| arena[a.key.clone()].cmp(&arena[b.key.clone()])),
    };

    if has_neg_zero {
        let cmp = |a: &MapEntry, b: &MapEntry| arena[a.equivalent()].cmp(&arena[b.equivalent()]);
        entries.sort_unstable_by(cmp);
        if entries.windows(2).any(|w| cmp(&w[0], &w[1]).is_eq()) {
            return Err(crate::ser::Error::msg("duplicate map key"));
        }
        entries.sort_unstable_by(cmp_wire);
        return Ok(false);
    }
    if entries.windows(2).all(|w| cmp_wire(&w[0], &w[1]).is_lt()) {
        return Ok(true);
    }
    entries.sort_unstable_by(cmp_wire);
    if entries
        .windows(2)
        .any(|w| arena[w[0].key.clone()] == arena[w[1].key.clone()])
    {
        return Err(crate::ser::Error::msg("duplicate map key"));
    }
    Ok(false)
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

    // Signed zero changes key equality but must not change the transmitted
    // bytes. Only keys containing -0 need a second encoding. Derive it from
    // the bytes so a custom Serialize implementation is called exactly once.
    #[inline]
    fn key(
        self,
        encode: impl FnOnce(CanonicalSerializer<'_>) -> Result<(), crate::ser::Error>,
    ) -> Result<Range<usize>, crate::ser::Error> {
        let start = self.out.len();
        let mut negative = false;
        encode(CanonicalSerializer {
            out: self.out,
            scratch: self.scratch,
            order: self.order,
            depth: self.depth,
            saw_neg_zero: &mut negative,
        })?;
        let key = start..self.out.len();
        if negative {
            self.normalize_zero(&key)?;
        }
        Ok(key)
    }

    #[cold]
    fn normalize_zero(self, key: &Range<usize>) -> Result<(), crate::ser::Error> {
        *self.saw_neg_zero = true;
        let mut normalized = self.scratch.take_arena();
        CanonicalSerializer {
            out: &mut normalized,
            scratch: self.scratch,
            order: self.order,
            depth: self.depth,
            saw_neg_zero: &mut false,
        }
        .wire(&self.out[key.clone()], true)?;
        self.out.extend_from_slice(&normalized);
        self.scratch.put_arena(normalized);
        Ok(())
    }

    fn wire(self, bytes: &[u8], zero: bool) -> Result<(), crate::ser::Error> {
        let mut decoder = Decoder::from(bytes);
        let header = decoder.pull_slice().map_err(crate::ser::Error::custom)?;
        self.wire_header(&mut decoder, header, zero)?;
        if !decoder.is_exhausted() {
            return Err(crate::ser::Error::msg("trailing data after raw CBOR item"));
        }
        Ok(())
    }

    // Walk wire headers directly so RawValue retains simple values such as
    // undefined. Reuse the same map buffers as the serde path.
    fn wire_header(
        mut self,
        decoder: &mut Decoder<&[u8]>,
        header: Header,
        zero: bool,
    ) -> Result<(), crate::ser::Error> {
        let next = self.check_depth()?;
        let pos = self.out.len();
        let mut enc = Encoder::from(VecWriter(&mut *self.out));
        match header {
            Header::Positive(x) => enc.positive(x)?,
            Header::Negative(x) => enc.negative(x)?,
            Header::Simple(x) => enc.simple(x)?,
            Header::Float(x) => emit_canonical_float(self.out, x, zero, self.saw_neg_zero)?,
            Header::Break => return Err(crate::ser::Error::msg("unexpected break")),
            Header::Bytes(Some(len)) => enc.bytes(decoder.borrow_body(len)?)?,
            Header::Text(Some(len)) => {
                let text = core::str::from_utf8(decoder.borrow_body(len)?)
                    .map_err(|_| crate::ser::Error::msg("invalid UTF-8"))?;
                enc.text(text)?;
            }
            Header::Text(None) | Header::Bytes(None) => {
                let text = matches!(header, Header::Text(_));
                self.out.push(0);
                loop {
                    let len = match decoder.pull_slice().map_err(crate::ser::Error::custom)? {
                        Header::Break => break,
                        Header::Text(Some(n)) if text => n,
                        Header::Bytes(Some(n)) if !text => n,
                        _ => return Err(crate::ser::Error::msg("invalid string segment")),
                    };
                    let body = decoder.borrow_body(len)?;
                    if text {
                        core::str::from_utf8(body)
                            .map_err(|_| crate::ser::Error::msg("invalid UTF-8"))?;
                    }
                    self.out.extend_from_slice(body);
                }
                let len = self.out.len() - pos - 1;
                patch_definite_header(self.out, pos, if text { 3 } else { 2 }, len);
            }
            Header::Tag(t) => {
                let bignum = matches!(t, tag::BIGPOS | tag::BIGNEG);
                if !bignum {
                    enc.tag(t)?;
                }
                let start = self.out.len();
                let inner = decoder.pull_slice().map_err(crate::ser::Error::custom)?;
                self.sub(next).wire_header(decoder, inner, zero)?;
                if bignum {
                    finalize_bignum_tag(self.out, start, t)?;
                }
            }
            Header::Array(len) => {
                enc.array(Some(len.unwrap_or(0)))?;
                let mut count = 0;
                while len != Some(count) {
                    let item = decoder.pull_slice().map_err(crate::ser::Error::custom)?;
                    if len.is_none() && item == Header::Break {
                        break;
                    }
                    self.sub(next).wire_header(decoder, item, zero)?;
                    count += 1;
                }
                if len.is_none() {
                    patch_definite_header(self.out, pos, 4, count);
                }
            }
            Header::Map(len) => {
                let mut map = self.into_map(len, next);
                while len != Some(map.entries.len()) {
                    let header = decoder.pull_slice().map_err(crate::ser::Error::custom)?;
                    if len.is_none() && header == Header::Break {
                        break;
                    }
                    let key = map.key(|ser| ser.wire_header(decoder, header, zero))?;
                    let header = decoder.pull_slice().map_err(crate::ser::Error::custom)?;
                    let start = map.arena.len();
                    map.nested().wire_header(decoder, header, zero)?;
                    map.entries.push(MapEntry {
                        key,
                        value_start: start,
                        payload: map.arena.len(),
                    });
                }
                map.finish()?;
            }
        }
        Ok(())
    }

    #[inline]
    fn into_map(self, len: Option<usize>, depth: usize) -> CanonicalMap<'a> {
        let arena = self.scratch.take_arena();
        let entries = self.scratch.take_entries(len.unwrap_or(0));
        CanonicalMap {
            out: self.out,
            scratch: self.scratch,
            order: self.order,
            depth,
            saw_neg_zero: self.saw_neg_zero,
            arena,
            entries,
            expected: len,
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
                Encoder::from(VecWriter(self.out))
                    .array(Some(len))
                    .expect("Vec writes are infallible");
                CanonicalStruct::Array(CanonicalSeq {
                    ser: self.with_depth(depth),
                    header: ArrayHeader::Known(len),
                    count: 0,
                })
            }
            StructShape::Map => CanonicalStruct::Map {
                map: self.into_map(Some(len), depth),
                keys,
                key_cursor: KeyCursor::default(),
            },
        }
    }
}

// Preferred scalar encodings already satisfy deterministic encoding. Only
// floats need extra work (NaN normalization and signed-zero tracking).
macro_rules! preferred_scalars {
    ($($method:ident($ty:ty)),+ $(,)?) => {$(
        #[inline]
        fn $method(self, v: $ty) -> Result<(), Self::Error> {
            self.check_depth()?;
            ser::Serializer::$method(&mut crate::ser::Serializer::from(VecWriter(self.out)), v)
        }
    )+};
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

    preferred_scalars! {
        serialize_bool(bool), serialize_char(char), serialize_str(&str), serialize_bytes(&[u8]),
        serialize_i8(i8), serialize_i16(i16), serialize_i32(i32), serialize_i64(i64), serialize_i128(i128),
        serialize_u8(u8), serialize_u16(u16), serialize_u32(u32), serialize_u64(u64), serialize_u128(u128),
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
                write: |bytes: &[u8]| self.wire(bytes, false),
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
            if len != 2 {
                return Err(crate::ser::Error::msg("invalid tag input"));
            }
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
        Ok(self.into_map(len, next))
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
        if matches!(self.header, ArrayHeader::Known(len) if self.count == len) {
            return Err(crate::ser::Error::msg(crate::ser::BAD_LENGTH));
        }
        let depth = self.ser.depth;
        value.serialize(self.ser.sub(depth))?;
        self.count += 1;
        Ok(())
    }

    #[inline]
    fn finish(self) -> Result<(), crate::ser::Error> {
        match self.header {
            ArrayHeader::Known(len) if len != self.count => {
                return Err(crate::ser::Error::msg(crate::ser::BAD_LENGTH));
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
    expected: Option<usize>,
    pending_key: Option<Range<usize>>,
    has_neg_zero: bool,
}

impl CanonicalMap<'_> {
    #[inline]
    fn nested(&mut self) -> CanonicalSerializer<'_> {
        CanonicalSerializer {
            out: &mut self.arena,
            scratch: self.scratch,
            order: self.order,
            depth: self.depth,
            saw_neg_zero: self.saw_neg_zero,
        }
    }

    #[inline]
    fn key(
        &mut self,
        encode: impl FnOnce(CanonicalSerializer<'_>) -> Result<(), crate::ser::Error>,
    ) -> Result<Range<usize>, crate::ser::Error> {
        let key = self.nested().key(encode)?;
        self.has_neg_zero |= key.end != self.arena.len();
        Ok(key)
    }

    fn finish(mut self) -> Result<(), crate::ser::Error> {
        if self.pending_key.is_some() {
            return Err(crate::ser::Error::msg(crate::ser::MISSING_MAP_VALUE));
        }
        if self.expected.is_some_and(|len| len != self.entries.len()) {
            return Err(crate::ser::Error::msg(crate::ser::BAD_LENGTH));
        }
        let sorted = sort_entries(
            &self.arena,
            &mut self.entries,
            self.order,
            self.has_neg_zero,
        )?;
        Encoder::from(VecWriter(self.out)).map(Some(self.entries.len()))?;
        if sorted {
            self.out.extend_from_slice(&self.arena);
        } else {
            self.out.reserve(self.arena.len());
            for entry in &self.entries {
                if entry.key.end == entry.value_start {
                    self.out
                        .extend_from_slice(&self.arena[entry.key.start..entry.payload]);
                } else {
                    self.out.extend_from_slice(&self.arena[entry.key.clone()]);
                    self.out
                        .extend_from_slice(&self.arena[entry.value_start..entry.payload]);
                }
            }
        }
        self.scratch.put_arena(self.arena);
        self.scratch.put_entries(self.entries);
        Ok(())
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
        if self.pending_key.is_some() {
            return Err(crate::ser::Error::msg(crate::ser::MISSING_MAP_VALUE));
        }
        if self.expected.is_some_and(|len| self.entries.len() == len) {
            return Err(crate::ser::Error::msg(crate::ser::BAD_LENGTH));
        }
        self.pending_key = Some(self.key(|ser| key.serialize(ser))?);
        Ok(())
    }

    #[inline]
    fn serialize_value<T: ?Sized + ser::Serialize>(
        &mut self,
        value: &T,
    ) -> Result<(), crate::ser::Error> {
        let key = self
            .pending_key
            .take()
            .ok_or_else(|| crate::ser::Error::msg(crate::ser::MISSING_MAP_KEY))?;
        let val_start = self.arena.len();
        value.serialize(self.nested())?;
        self.entries.push(MapEntry {
            key,
            value_start: val_start,
            payload: self.arena.len(),
        });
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
                if map.expected.is_some_and(|len| map.entries.len() == len) {
                    return Err(crate::ser::Error::msg(crate::ser::BAD_LENGTH));
                }
                let key_start = map.arena.len();
                let (mapped, next) = key_for_field_cursor(keys, *key_cursor, key);
                *key_cursor = next;
                match mapped {
                    Some(n) => emit_int(&mut map.arena, n)?,
                    None => Encoder::from(VecWriter(&mut map.arena)).text(key)?,
                }
                let key_range = key_start..map.arena.len();
                let val_start = map.arena.len();
                value.serialize(map.nested())?;
                map.entries.push(MapEntry {
                    key: key_range,
                    value_start: val_start,
                    payload: map.arena.len(),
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
