//! Serde serialization support for CBOR.

#[cfg(feature = "alloc")]
use alloc::{
    string::{String, ToString},
    vec::Vec,
};

use serde::ser;

use crate::core::{simple, tag, Encoder, Header};
use crate::io::Write;
#[cfg(feature = "alloc")]
use crate::value::KeyOrder;

/// An error that occurred during serialization.
#[derive(Debug)]
pub enum Error {
    /// An error from the underlying writer.
    Io(crate::io::Error),

    /// A value cannot be represented in CBOR.
    ///
    /// Contains a description of the problem. Without the `alloc` feature
    /// only a static description can be carried, so the messages that serde
    /// composes at runtime are reduced to a generic one.
    #[cfg(feature = "alloc")]
    Value(String),

    /// A value cannot be represented in CBOR.
    ///
    /// Contains a description of the problem. Without the `alloc` feature
    /// only a static description can be carried, so the messages that serde
    /// composes at runtime are reduced to a generic one.
    #[cfg(not(feature = "alloc"))]
    Value(&'static str),
}

impl Error {
    // Composes a `Value` error from a static message in any configuration.
    #[inline]
    pub(crate) fn msg(msg: &'static str) -> Self {
        #[cfg(feature = "alloc")]
        return Self::Value(String::from(msg));
        #[cfg(not(feature = "alloc"))]
        return Self::Value(msg);
    }
}

impl From<crate::io::Error> for Error {
    #[inline]
    fn from(value: crate::io::Error) -> Self {
        Self::Io(value)
    }
}

#[cfg(feature = "alloc")]
impl From<crate::value::Error> for Error {
    fn from(value: crate::value::Error) -> Self {
        Self::Value(value.to_string())
    }
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::Io(err) => write!(f, "i/o error: {err}"),
            Error::Value(msg) => write!(f, "value error: {msg}"),
        }
    }
}

// `serde::ser::StdError` is `std::error::Error` whenever it is available,
// and an identical substitute otherwise.
impl serde::ser::StdError for Error {
    fn source(&self) -> Option<&(dyn serde::ser::StdError + 'static)> {
        match self {
            Error::Io(err) => Some(err),
            Error::Value(..) => None,
        }
    }
}

impl ser::Error for Error {
    #[cfg(feature = "alloc")]
    fn custom<U: core::fmt::Display>(msg: U) -> Self {
        Error::Value(msg.to_string())
    }

    #[cfg(not(feature = "alloc"))]
    fn custom<U: core::fmt::Display>(_msg: U) -> Self {
        Error::Value("serialization error (message lost without alloc)")
    }
}

// Completes the `Serializer` impl of an internal extractor (a tag number, a
// simple value, raw bytes): every compound form, `collect_str` and the listed
// scalar methods fail with `$err`. The impl defines the accepted methods.
macro_rules! reject_serializer {
    ($err:expr; $($method:ident($ty:ty)),* $(,)?) => {
        type SerializeSeq = serde::ser::Impossible<Self::Ok, Self::Error>;
        type SerializeTuple = serde::ser::Impossible<Self::Ok, Self::Error>;
        type SerializeTupleStruct = serde::ser::Impossible<Self::Ok, Self::Error>;
        type SerializeTupleVariant = serde::ser::Impossible<Self::Ok, Self::Error>;
        type SerializeMap = serde::ser::Impossible<Self::Ok, Self::Error>;
        type SerializeStruct = serde::ser::Impossible<Self::Ok, Self::Error>;
        type SerializeStructVariant = serde::ser::Impossible<Self::Ok, Self::Error>;

        $(fn $method(self, _: $ty) -> Result<Self::Ok, Self::Error> {
            Err($err)
        })*

        // Without alloc, serde provides no default for `collect_str`; a
        // formatted string is never accepted either way.
        fn collect_str<U: ?Sized + core::fmt::Display>(
            self,
            _: &U,
        ) -> Result<Self::Ok, Self::Error> {
            Err($err)
        }

        fn serialize_none(self) -> Result<Self::Ok, Self::Error> {
            Err($err)
        }

        fn serialize_some<U: ?Sized + serde::Serialize>(
            self,
            _: &U,
        ) -> Result<Self::Ok, Self::Error> {
            Err($err)
        }

        fn serialize_unit(self) -> Result<Self::Ok, Self::Error> {
            Err($err)
        }

        fn serialize_unit_struct(self, _: &'static str) -> Result<Self::Ok, Self::Error> {
            Err($err)
        }

        fn serialize_unit_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
        ) -> Result<Self::Ok, Self::Error> {
            Err($err)
        }

        fn serialize_newtype_struct<U: ?Sized + serde::Serialize>(
            self,
            _: &'static str,
            _: &U,
        ) -> Result<Self::Ok, Self::Error> {
            Err($err)
        }

        fn serialize_newtype_variant<U: ?Sized + serde::Serialize>(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: &U,
        ) -> Result<Self::Ok, Self::Error> {
            Err($err)
        }

        fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
            Err($err)
        }

        fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, Self::Error> {
            Err($err)
        }

        fn serialize_tuple_struct(
            self,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeTupleStruct, Self::Error> {
            Err($err)
        }

        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeTupleVariant, Self::Error> {
            Err($err)
        }

        fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
            Err($err)
        }

        fn serialize_struct(
            self,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeStruct, Self::Error> {
            Err($err)
        }

        fn serialize_struct_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeStructVariant, Self::Error> {
            Err($err)
        }

        fn is_human_readable(&self) -> bool {
            false
        }
    };
}

macro_rules! define_protocol_error {
    ($name:ident, $msg:literal) => {
        #[derive(Debug)]
        pub(crate) struct $name;

        impl core::fmt::Display for $name {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str($msg)
            }
        }

        impl serde::ser::StdError for $name {}

        impl serde::ser::Error for $name {
            fn custom<U: core::fmt::Display>(_msg: U) -> Self {
                $name
            }
        }
    };
}

pub(crate) use define_protocol_error;
pub(crate) use reject_serializer;

pub(crate) enum NewtypeVariantKind {
    Simple,
    Untagged,
    Normal,
}

#[inline]
pub(crate) fn classify_newtype_variant(
    name: &'static str,
    variant: &'static str,
) -> NewtypeVariantKind {
    match (name, variant) {
        (crate::simple::NAME, crate::simple::VALUE) => NewtypeVariantKind::Simple,
        (crate::tag::NAME, crate::tag::UNTAGGED) => NewtypeVariantKind::Untagged,
        _ => NewtypeVariantKind::Normal,
    }
}

#[inline]
pub(crate) fn extract_simple<U: ?Sized + ser::Serialize, E: ser::Error>(
    value: &U,
) -> Result<crate::Simple, E> {
    value
        .serialize(crate::simple::SimpleValueSerializer)
        .map_err(|_| E::custom("expected CBOR simple value"))
}

#[inline]
pub(crate) fn extract_tag_number<U: ?Sized + ser::Serialize, E: ser::Error>(
    value: &U,
) -> Result<u64, E> {
    value
        .serialize(crate::tag::TagNumberSerializer)
        .map_err(|_| E::custom("expected tag"))
}

#[inline]
pub(crate) fn check_tag_tuple_variant<E: ser::Error>(
    name: &'static str,
    variant: &'static str,
    length: usize,
) -> Result<bool, E> {
    if (name, variant) == (crate::tag::NAME, crate::tag::TAGGED) {
        if length != 2 {
            return Err(E::custom("invalid tag input"));
        }
        return Ok(true);
    }
    Ok(false)
}

#[cfg(feature = "alloc")]
pub(crate) struct TagPairState<V> {
    tag: Option<u64>,
    value: Option<V>,
}

#[cfg(feature = "alloc")]
impl<V> Default for TagPairState<V> {
    #[inline]
    fn default() -> Self {
        Self {
            tag: None,
            value: None,
        }
    }
}

#[cfg(feature = "alloc")]
impl<V> TagPairState<V> {
    #[inline]
    pub(crate) fn step<U: ?Sized + ser::Serialize, E: ser::Error>(
        &mut self,
        item: &U,
        encode: impl FnOnce(u64, &U) -> Result<V, E>,
    ) -> Result<(), E> {
        if self.tag.is_none() {
            self.tag = Some(extract_tag_number(item)?);
            return Ok(());
        }
        if self.value.is_some() {
            return Err(E::custom("invalid tag input"));
        }
        let tag = self.tag.expect("tag recorded");
        self.value = Some(encode(tag, item)?);
        Ok(())
    }

    #[inline]
    pub(crate) fn finish<E: ser::Error>(self) -> Result<(u64, V), E> {
        match (self.tag, self.value) {
            (Some(tag), Some(val)) => Ok((tag, val)),
            _ => Err(E::custom("invalid tag input")),
        }
    }
}

/// The marker prefix that carries a struct's CBOR protocol details.
///
/// CBOR protocols like COSE (RFC 9052) key their maps with integers and
/// wrap their messages in tags, which serde's data model cannot express.
/// This crate's serializers read both from a marked *container* name —
/// most conveniently produced by the `#[derive(cbor2::Cbor)]` macro —
/// of the form:
///
/// ```text
/// @@CBOR@@<tag>@@<field>=<key>;<field>=<key>@@<OriginalName>
/// @@CBOR@@<tag>@@<field>=<key>;<field>=<key>@@array@@<OriginalName>
/// ```
///
/// `<tag>` is an optional CBOR tag number and each `<field>=<key>` entry
/// maps a serde field name to an integer map key; both segments may be
/// empty. The optional `array` segment switches named structs from map
/// encoding to field-order array encoding. Because the marker renames
/// only the *container* — which formats like JSON ignore — field names
/// stay untouched and the same type serializes naturally everywhere else.
///
/// Only canonical decimals count: no leading zeros, no `-0`, no `+`,
/// within the CBOR integer range (the tag within `0..=2^64-1`). A name
/// that does not parse is an ordinary container name with no effect.
pub const STRUCT_MARKER: &str = "@@CBOR@@";

/// The container wire shape carried by a parsed [`STRUCT_MARKER`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum StructShape {
    /// A struct encoded as a CBOR map.
    Map,
    /// A struct encoded as a CBOR array in serde field order.
    Array,
}

// A parsed `STRUCT_MARKER` container name.
pub(crate) struct StructMarker<'a> {
    pub tag: Option<u64>,
    pub keys: &'a str,
    pub shape: StructShape,
}

// Splits a marked container name into its tag number and its field key
// table. Returns `None` — no special handling — unless the marker frame
// and the tag segment are well-formed.
#[inline(always)]
pub(crate) fn parse_struct_marker(name: &str) -> Option<StructMarker<'_>> {
    if name.as_bytes().first() != Some(&b'@') {
        return None;
    }
    let rest = name.strip_prefix(STRUCT_MARKER)?;
    let (tag, rest) = rest.split_once("@@")?;
    let (keys, original) = rest.split_once("@@")?;

    let tag = match tag {
        "" => None,
        _ => Some(canonical_u64(tag)?),
    };

    let shape = match original.strip_prefix("array@@") {
        Some(..) => StructShape::Array,
        None => StructShape::Map,
    };

    Some(StructMarker { tag, keys, shape })
}

// A cursor over the declaration-order key table. Each bit records that a
// label with that fingerprint precedes the cursor. A possible repeat starts
// the search at the beginning so hand-written tables keep their first match.
#[derive(Clone, Copy, Default)]
pub(crate) struct KeyCursor {
    offset: usize,
    seen: u64,
}

impl KeyCursor {
    #[inline]
    fn bit(label: &[u8]) -> u64 {
        let last = label.last().copied().unwrap_or(0);
        let bucket = last.wrapping_add((label.len() as u8) << 4);
        1u64 << (bucket & 63)
    }

    // Derived tables are in declaration order. For the next field we know
    // exactly where '=' should be, so only the short number needs scanning.
    #[inline(always)]
    fn advance(&mut self, bit: u64, consumed: usize) {
        self.seen |= bit;
        self.offset += consumed;
    }

    #[inline(never)]
    fn search<'a, const BY_NUMBER: bool, T>(
        &mut self,
        table: &'a str,
        bit: u64,
        match_entry: impl Fn(&'a str) -> Option<T>,
    ) -> Option<T> {
        let mut seen = 0;
        let mut rest = table;
        while !rest.is_empty() {
            let (entry, next) = rest.split_once(';').unwrap_or((rest, ""));
            rest = next;
            if let Some(mapped) = match_entry(entry) {
                self.seen = seen | bit;
                self.offset = table.len() - rest.len();
                return Some(mapped);
            }
            if let Some((name, number)) = entry.split_once('=') {
                let label = if BY_NUMBER { number } else { name };
                seen |= Self::bit(label.as_bytes());
            }
        }
        None
    }
}

#[inline(always)]
pub(crate) fn key_for_field_cursor(
    keys: &str,
    mut cursor: KeyCursor,
    field: &str,
) -> (Option<i128>, KeyCursor) {
    if keys.is_empty() || field.bytes().any(|b| matches!(b, b'=' | b';')) {
        return (None, cursor);
    }
    let bit = KeyCursor::bit(field.as_bytes());
    if cursor.seen & bit == 0 {
        let rest = &keys[cursor.offset..];
        if let Some(number) = rest.strip_prefix(field).and_then(|s| s.strip_prefix('=')) {
            let len = number
                .bytes()
                .position(|b| b == b';')
                .unwrap_or(number.len());
            if let Some(key) = canonical_int(&number[..len]) {
                cursor.advance(bit, field.len() + 1 + len + usize::from(len < number.len()));
                return (Some(key), cursor);
            }
        }
    }
    let key = cursor.search::<false, _>(keys, bit, |entry| {
        canonical_int(entry.strip_prefix(field)?.strip_prefix('=')?)
    });
    (key, cursor)
}

// Only canonical decimal spellings match an integer label.
#[cfg(feature = "alloc")]
#[inline]
pub(crate) fn field_for_key_cursor<'a>(
    keys: &'a str,
    cursor: &mut KeyCursor,
    key: i128,
) -> Option<&'a str> {
    let mut buf = [0u8; 40];
    let target = decimal(key, &mut buf);
    let bit = KeyCursor::bit(target);
    if cursor.seen & bit == 0 {
        let rest = &keys[cursor.offset..];
        if let Some(i) = rest.bytes().position(|b| b == b'=' || b == b';') {
            let bytes = rest.as_bytes();
            let end = i + 1 + target.len();
            if bytes[i] == b'='
                && bytes.get(i + 1..end) == Some(target)
                && matches!(bytes.get(end), None | Some(b';'))
            {
                cursor.advance(bit, end + usize::from(end < bytes.len()));
                return Some(&rest[..i]);
            }
        }
    }
    cursor.search::<true, _>(keys, bit, |entry| {
        let (name, number) = entry.split_once('=')?;
        (number.as_bytes() == target).then_some(name)
    })
}

// Formats the unknown-integer-key placeholder on the stack without allocating.
#[cfg(feature = "alloc")]
#[inline]
pub(crate) fn format_int_key(key: i128, buf: &mut [u8; 32]) -> &str {
    let prefix = crate::de::INT_KEY_PLACEHOLDER.as_bytes();
    buf[..prefix.len()].copy_from_slice(prefix);
    let mut tmp = [0u8; 40];
    let dec = decimal(key, &mut tmp);
    let end = prefix.len() + dec.len();
    buf[prefix.len()..end].copy_from_slice(dec);
    core::str::from_utf8(&buf[..end]).expect("ASCII placeholder and digits")
}

// Writes the canonical decimal form of `value` to the end of `buffer`.
#[cfg(feature = "alloc")]
#[inline]
fn decimal(value: i128, buffer: &mut [u8; 40]) -> &[u8] {
    if (0..=9).contains(&value) {
        buffer[39] = b'0' + value as u8;
        return &buffer[39..];
    }
    if (10..=99).contains(&value) {
        let v = value as u8;
        buffer[38] = b'0' + v / 10;
        buffer[39] = b'0' + v % 10;
        return &buffer[38..];
    }
    let mut start = buffer.len();
    let mut wide = value.unsigned_abs();
    // Only -2^64 exceeds u64 among CBOR integers; keep the digits in u64.
    while wide > u128::from(u64::MAX) {
        start -= 1;
        buffer[start] = b'0' + (wide % 10) as u8;
        wide /= 10;
    }
    let mut rest = wide as u64;
    loop {
        start -= 1;
        buffer[start] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    if value < 0 {
        start -= 1;
        buffer[start] = b'-';
    }
    &buffer[start..]
}

// Parses a canonical decimal in the CBOR integer range: no leading
// zeros, no "-0", no sign prefix other than `-`.
#[inline]
fn canonical_int(decimal: &str) -> Option<i128> {
    let bytes = decimal.as_bytes();
    match bytes {
        [n @ b'0'..=b'9'] => return Some(i128::from(n - b'0')),
        [b'-', n @ b'1'..=b'9'] => return Some(-i128::from(n - b'0')),
        [a @ b'1'..=b'9', b @ b'0'..=b'9'] => return Some(i128::from((a - b'0') * 10 + b - b'0')),
        _ => {}
    }
    let (&first, rest) = bytes.split_first()?;
    let (negative, digits) = match first {
        b'-' => (true, rest),
        b'0'..=b'9' => (false, bytes),
        _ => return None,
    };

    let (&d0, tail) = digits.split_first()?;
    if d0 == b'0' && (negative || !tail.is_empty()) {
        return None;
    }

    let mut acc = 0u64;
    for &b in digits {
        let d = b.wrapping_sub(b'0');
        if d > 9 {
            return None;
        }
        acc = match acc
            .checked_mul(10)
            .and_then(|v| v.checked_add(u64::from(d)))
        {
            Some(v) => v,
            None => {
                // Only -2^64 exceeds u64 among CBOR integers.
                return (negative && digits == b"18446744073709551616")
                    .then_some(-(u64::MAX as i128) - 1);
            }
        };
    }

    Some(if negative {
        -i128::from(acc)
    } else {
        i128::from(acc)
    })
}

// Parses a canonical decimal CBOR tag number.
fn canonical_u64(decimal: &str) -> Option<u64> {
    let bytes = decimal.as_bytes();
    match bytes {
        [] => return None,
        [b'0'] => {}
        [b'0', ..] => return None,
        _ if !bytes.iter().all(u8::is_ascii_digit) => return None,
        _ => {}
    }

    decimal.parse::<u64>().ok()
}

/// A serde serializer that writes CBOR to a [`Write`].
pub struct Serializer<W>(Encoder<W>);

impl<W: Write> From<W> for Serializer<W> {
    #[inline]
    fn from(writer: W) -> Self {
        Self(writer.into())
    }
}

impl<W: Write> From<Encoder<W>> for Serializer<W> {
    #[inline]
    fn from(encoder: Encoder<W>) -> Self {
        Self(encoder)
    }
}

// Keep the input width visible to the optimizer so it can eliminate
// unreachable branches of push_uint for narrow integer types.
macro_rules! integers {
    ($($signed:ident($i:ty)),+; $($unsigned:ident($u:ty)),+) => {
        $(
            #[inline]
            fn $signed(self, v: $i) -> Result<(), Error> {
                let n = if v < 0 { !v } else { v };
                Ok(self.0.push_uint(u8::from(v < 0), n as u64)?)
            }
        )+
        $(
            #[inline]
            fn $unsigned(self, v: $u) -> Result<(), Error> {
                Ok(self.0.push_uint(0, u64::from(v))?)
            }
        )+
    };
}

impl<W: Write> Serializer<W> {
    #[inline]
    fn into_inner(self) -> W {
        self.0.into_inner()
    }

    #[inline]
    fn push_wide(&mut self, negative: bool, n: u128) -> Result<(), Error> {
        if let Ok(n) = u64::try_from(n) {
            return Ok(self.0.push_uint(u8::from(negative), n)?);
        }
        self.0
            .tag(if negative { tag::BIGNEG } else { tag::BIGPOS })?;
        Ok(self
            .0
            .bytes(&n.to_be_bytes()[n.leading_zeros() as usize / 8..])?)
    }

    // Writes a struct field key for a marked struct: an integer for fields
    // named in the container's key table (COSE-style), text otherwise.
    #[inline(always)]
    fn push_mapped_field_key(
        &mut self,
        keys: &'static str,
        cursor: KeyCursor,
        key: &'static str,
    ) -> Result<KeyCursor, Error> {
        let (mapped, next) = key_for_field_cursor(keys, cursor, key);
        match mapped {
            Some(n) if n >= 0 => self.0.positive(n as u64)?,
            Some(n) => self.0.negative(n as u64 ^ !0)?,
            None => self.0.text(key)?,
        }
        Ok(next)
    }
}

impl<'a, W: Write> ser::Serializer for &'a mut Serializer<W> {
    type Ok = ();
    type Error = Error;

    type SerializeSeq = CollectionSerializer<'a, W>;
    type SerializeTuple = CollectionSerializer<'a, W>;
    type SerializeTupleStruct = CollectionSerializer<'a, W>;
    type SerializeTupleVariant = CollectionSerializer<'a, W>;
    type SerializeMap = CollectionSerializer<'a, W>;
    type SerializeStruct = CollectionSerializer<'a, W>;
    type SerializeStructVariant = CollectionSerializer<'a, W>;

    #[inline]
    fn serialize_bool(self, v: bool) -> Result<(), Error> {
        Ok(self.0.simple(match v {
            false => simple::FALSE,
            true => simple::TRUE,
        })?)
    }

    integers! {
        serialize_i16(i16), serialize_i32(i32), serialize_i64(i64);
        serialize_u16(u16), serialize_u32(u32), serialize_u64(u64)
    }

    #[inline]
    fn serialize_i8(self, v: i8) -> Result<(), Error> {
        let n = if v < 0 { !v } else { v };
        Ok(self.0.push_u8(u8::from(v < 0), n as u8)?)
    }

    #[inline]
    fn serialize_u8(self, v: u8) -> Result<(), Error> {
        Ok(self.0.push_u8(0, v)?)
    }

    #[inline]
    fn serialize_i128(self, v: i128) -> Result<(), Error> {
        let negative = v.is_negative();
        let n = if negative { !v } else { v } as u128;
        self.push_wide(negative, n)
    }

    #[inline]
    fn serialize_u128(self, v: u128) -> Result<(), Error> {
        self.push_wide(false, v)
    }

    #[inline]
    fn serialize_f32(self, v: f32) -> Result<(), Error> {
        self.serialize_f64(crate::core::f32_to_f64(v.to_bits()))
    }

    #[inline]
    fn serialize_f64(self, v: f64) -> Result<(), Error> {
        Ok(self.0.float(v)?)
    }

    #[inline]
    fn serialize_char(self, v: char) -> Result<(), Error> {
        let mut buffer = [0u8; 4];
        self.serialize_str(v.encode_utf8(&mut buffer))
    }

    #[inline]
    fn serialize_str(self, v: &str) -> Result<(), Error> {
        Ok(self.0.text(v)?)
    }

    #[inline]
    fn serialize_bytes(self, v: &[u8]) -> Result<(), Error> {
        Ok(self.0.bytes(v)?)
    }

    #[inline]
    fn serialize_none(self) -> Result<(), Error> {
        Ok(self.0.simple(simple::NULL)?)
    }

    #[inline]
    fn serialize_some<U: ?Sized + ser::Serialize>(self, value: &U) -> Result<(), Error> {
        value.serialize(self)
    }

    #[inline]
    fn serialize_unit(self) -> Result<(), Error> {
        self.serialize_none()
    }

    #[inline]
    fn serialize_unit_struct(self, name: &'static str) -> Result<(), Error> {
        if let Some(StructMarker { tag: Some(tag), .. }) = parse_struct_marker(name) {
            self.0.tag(tag)?;
        }
        self.serialize_unit()
    }

    #[inline]
    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
    ) -> Result<(), Error> {
        self.serialize_str(variant)
    }

    #[inline]
    fn serialize_newtype_struct<U: ?Sized + ser::Serialize>(
        self,
        name: &'static str,
        value: &U,
    ) -> Result<(), Error> {
        // A `RawValue` splices its already-encoded bytes into the stream.
        #[cfg(feature = "alloc")]
        if name == crate::raw::NAME {
            return value.serialize(crate::raw::RawBytesSerializer {
                write: |bytes: &[u8]| self.0.write_all(bytes).map_err(Error::from),
            });
        }

        if let Some(StructMarker { tag: Some(tag), .. }) = parse_struct_marker(name) {
            self.0.tag(tag)?;
        }
        value.serialize(self)
    }

    #[inline]
    fn serialize_newtype_variant<U: ?Sized + ser::Serialize>(
        self,
        name: &'static str,
        _index: u32,
        variant: &'static str,
        value: &U,
    ) -> Result<(), Error> {
        match classify_newtype_variant(name, variant) {
            NewtypeVariantKind::Simple => {
                let simple = extract_simple::<_, Error>(value)?;
                return Ok(self.0.simple(simple.value())?);
            }
            NewtypeVariantKind::Untagged => {}
            NewtypeVariantKind::Normal => {
                self.0.map(Some(1))?;
                self.serialize_str(variant)?;
            }
        }
        value.serialize(self)
    }

    #[inline]
    fn serialize_seq(self, length: Option<usize>) -> Result<Self::SerializeSeq, Error> {
        if let Some(length) = length {
            // A transcoder can forward an unchecked wire length before reading
            // any elements. Bound the upfront hint independently of `length`.
            self.0.reserve(length.saturating_mul(4).min(4096) + 9);
        }
        self.0.array(length)?;
        Ok(CollectionSerializer::new(self, length))
    }

    #[inline]
    fn serialize_tuple(self, length: usize) -> Result<Self::SerializeTuple, Error> {
        self.serialize_seq(Some(length))
    }

    #[inline]
    fn serialize_tuple_struct(
        self,
        name: &'static str,
        length: usize,
    ) -> Result<Self::SerializeTupleStruct, Error> {
        if let Some(StructMarker { tag: Some(tag), .. }) = parse_struct_marker(name) {
            self.0.tag(tag)?;
        }
        self.serialize_seq(Some(length))
    }

    #[inline]
    fn serialize_tuple_variant(
        self,
        name: &'static str,
        _index: u32,
        variant: &'static str,
        length: usize,
    ) -> Result<Self::SerializeTupleVariant, Error> {
        if check_tag_tuple_variant::<Error>(name, variant, length)? {
            return Ok(CollectionSerializer {
                pending: Pending::Tag,
                ..CollectionSerializer::new(self, Some(length))
            });
        }

        self.0.map(Some(1))?;
        self.serialize_str(variant)?;
        self.0.array(Some(length))?;
        Ok(CollectionSerializer::new(self, Some(length)))
    }

    #[inline]
    fn serialize_map(self, length: Option<usize>) -> Result<Self::SerializeMap, Error> {
        if let Some(length) = length {
            // A transcoder can forward a wire length before reading any
            // entries. Bound this hint independently of the declared count.
            self.0.reserve(length.saturating_mul(8).min(4096) + 9);
        }
        self.0.map(length)?;
        Ok(CollectionSerializer::new(self, length))
    }

    #[inline(always)]
    fn serialize_struct(
        self,
        name: &'static str,
        length: usize,
    ) -> Result<Self::SerializeStruct, Error> {
        let mut keys = "";
        let mut shape = StructShape::Map;
        if let Some(marker) = parse_struct_marker(name) {
            keys = marker.keys;
            shape = marker.shape;
            if let Some(tag) = marker.tag {
                self.0.tag(tag)?;
            }
        }

        self.0.reserve(length.saturating_mul(16).min(4096) + 9);
        match shape {
            StructShape::Map => self.0.map(Some(length))?,
            StructShape::Array => self.0.array(Some(length))?,
        }
        Ok(CollectionSerializer {
            shape,
            keys,
            ..CollectionSerializer::new(self, Some(length))
        })
    }

    #[inline]
    fn serialize_struct_variant(
        self,
        name: &'static str,
        _index: u32,
        variant: &'static str,
        length: usize,
    ) -> Result<Self::SerializeStructVariant, Error> {
        let marker = parse_struct_marker(name);
        let keys = marker.as_ref().map_or("", |marker| marker.keys);
        let shape = marker.map_or(StructShape::Map, |marker| marker.shape);

        self.0.map(Some(1))?;
        self.serialize_str(variant)?;
        match shape {
            StructShape::Map => self.0.map(Some(length))?,
            StructShape::Array => self.0.array(Some(length))?,
        }
        Ok(CollectionSerializer {
            shape,
            keys,
            ..CollectionSerializer::new(self, Some(length))
        })
    }

    // The default implementation buffers the formatted output in a String.
    // Short output (timestamps, identifiers, numbers) is formatted once into
    // a stack buffer; longer output is formatted twice — once to measure the
    // text header, once to stream the body — which avoids the allocation.
    fn collect_str<T: ?Sized + core::fmt::Display>(self, value: &T) -> Result<(), Error> {
        use core::fmt::Write as _;

        struct Stack {
            bytes: [u8; 64],
            len: usize,
        }

        impl core::fmt::Write for Stack {
            fn write_str(&mut self, s: &str) -> core::fmt::Result {
                let end = self.len + s.len();
                let slot = self.bytes.get_mut(self.len..end).ok_or(core::fmt::Error)?;
                slot.copy_from_slice(s.as_bytes());
                self.len = end;
                Ok(())
            }
        }

        let mut stack = Stack {
            bytes: [0; 64],
            len: 0,
        };
        if write!(&mut stack, "{value}").is_ok() {
            self.0.push_len(3, Some(stack.len))?;
            return Ok(self.0.write_all(&stack.bytes[..stack.len])?);
        }

        struct Counter(usize);

        impl core::fmt::Write for Counter {
            fn write_str(&mut self, s: &str) -> core::fmt::Result {
                self.0 += s.len();
                Ok(())
            }
        }

        let mut counter = Counter(0);
        if write!(&mut counter, "{value}").is_err() {
            return Err(Error::msg("Display implementation failed"));
        }

        self.0.push_len(3, Some(counter.0))?;

        struct Body<'a, W> {
            encoder: &'a mut Encoder<W>,
            remaining: usize,
            error: Option<crate::io::Error>,
        }

        impl<W: Write> core::fmt::Write for Body<'_, W> {
            fn write_str(&mut self, s: &str) -> core::fmt::Result {
                if s.len() > self.remaining {
                    return Err(core::fmt::Error);
                }

                match self.encoder.write_all(s.as_bytes()) {
                    Ok(()) => {
                        self.remaining -= s.len();
                        Ok(())
                    }
                    Err(err) => {
                        self.error = Some(err);
                        Err(core::fmt::Error)
                    }
                }
            }
        }

        let mut body = Body {
            encoder: &mut self.0,
            remaining: counter.0,
            error: None,
        };
        let result = write!(&mut body, "{value}");

        if let Some(err) = body.error {
            return Err(Error::Io(err));
        }
        if result.is_err() || body.remaining != 0 {
            return Err(Error::msg("Display implementation is not deterministic"));
        }
        Ok(())
    }

    #[inline]
    fn is_human_readable(&self) -> bool {
        false
    }
}

pub(crate) const BAD_LENGTH: &str = "container length does not match the number of entries";

enum Pending {
    None,
    Tag,
    MapValue,
}

/// The serializer for CBOR arrays and maps.
pub struct CollectionSerializer<'a, W> {
    encoder: &'a mut Serializer<W>,
    remaining: Option<usize>,
    pending: Pending,
    // Structs may be marker-switched from maps to field-order arrays.
    shape: StructShape,
    // The `<field>=<key>` table of a marked struct (see [`STRUCT_MARKER`]);
    // empty for everything else.
    keys: &'static str,
    // Next declaration-order entry in `keys`.
    key_cursor: KeyCursor,
}

impl<'a, W: Write> CollectionSerializer<'a, W> {
    #[inline(always)]
    fn new(encoder: &'a mut Serializer<W>, remaining: Option<usize>) -> Self {
        Self {
            encoder,
            remaining,
            pending: Pending::None,
            shape: StructShape::Map,
            keys: "",
            key_cursor: KeyCursor::default(),
        }
    }

    // A map consumes a slot at its key. Pending::MapValue also requires the
    // matching value before end. A tag consumes exactly two tuple fields.
    #[inline]
    fn slot(&mut self) -> Result<(), Error> {
        if let Some(n) = &mut self.remaining {
            *n = n.checked_sub(1).ok_or_else(|| Error::msg(BAD_LENGTH))?;
        }
        Ok(())
    }

    #[inline]
    fn end_inner(self) -> Result<(), Error> {
        match self.remaining {
            None => Ok(self.encoder.0.push(Header::Break)?),
            Some(0) => Ok(()),
            Some(_) => Err(Error::msg(BAD_LENGTH)),
        }
    }
}

impl<W: Write> ser::SerializeSeq for CollectionSerializer<'_, W> {
    type Ok = ();
    type Error = Error;

    #[inline]
    fn serialize_element<U: ?Sized + ser::Serialize>(&mut self, value: &U) -> Result<(), Error> {
        self.slot()?;
        value.serialize(&mut *self.encoder)
    }

    #[inline]
    fn end(self) -> Result<(), Error> {
        self.end_inner()
    }
}

impl<W: Write> ser::SerializeTuple for CollectionSerializer<'_, W> {
    type Ok = ();
    type Error = Error;

    #[inline]
    fn serialize_element<U: ?Sized + ser::Serialize>(&mut self, value: &U) -> Result<(), Error> {
        self.slot()?;
        value.serialize(&mut *self.encoder)
    }

    #[inline]
    fn end(self) -> Result<(), Error> {
        self.end_inner()
    }
}

impl<W: Write> ser::SerializeTupleStruct for CollectionSerializer<'_, W> {
    type Ok = ();
    type Error = Error;

    #[inline]
    fn serialize_field<U: ?Sized + ser::Serialize>(&mut self, value: &U) -> Result<(), Error> {
        self.slot()?;
        value.serialize(&mut *self.encoder)
    }

    #[inline]
    fn end(self) -> Result<(), Error> {
        self.end_inner()
    }
}

impl<W: Write> ser::SerializeTupleVariant for CollectionSerializer<'_, W> {
    type Ok = ();
    type Error = Error;

    #[inline]
    fn serialize_field<U: ?Sized + ser::Serialize>(&mut self, value: &U) -> Result<(), Error> {
        self.slot()?;
        if !matches!(self.pending, Pending::Tag) {
            return value.serialize(&mut *self.encoder);
        }

        let tag = extract_tag_number::<_, Error>(value)?;
        self.pending = Pending::None;
        Ok(self.encoder.0.tag(tag)?)
    }

    #[inline]
    fn end(self) -> Result<(), Error> {
        self.end_inner()
    }
}

pub(crate) const MISSING_MAP_VALUE: &str = "missing map value";
pub(crate) const MISSING_MAP_KEY: &str = "serialize_value called before serialize_key";

impl<W: Write> ser::SerializeMap for CollectionSerializer<'_, W> {
    type Ok = ();
    type Error = Error;

    #[inline]
    fn serialize_key<U: ?Sized + ser::Serialize>(&mut self, key: &U) -> Result<(), Error> {
        if matches!(self.pending, Pending::MapValue) {
            return Err(Error::msg(MISSING_MAP_VALUE));
        }
        self.slot()?;
        key.serialize(&mut *self.encoder)?;
        self.pending = Pending::MapValue;
        Ok(())
    }

    #[inline]
    fn serialize_value<U: ?Sized + ser::Serialize>(&mut self, value: &U) -> Result<(), Error> {
        if !matches!(self.pending, Pending::MapValue) {
            return Err(Error::msg(MISSING_MAP_KEY));
        }
        value.serialize(&mut *self.encoder)?;
        self.pending = Pending::None;
        Ok(())
    }

    #[inline]
    fn end(self) -> Result<(), Error> {
        if matches!(self.pending, Pending::MapValue) {
            return Err(Error::msg(MISSING_MAP_VALUE));
        }
        self.end_inner()
    }
}

impl<W: Write> ser::SerializeStruct for CollectionSerializer<'_, W> {
    type Ok = ();
    type Error = Error;

    #[inline(always)]
    fn serialize_field<U: ?Sized + ser::Serialize>(
        &mut self,
        key: &'static str,
        value: &U,
    ) -> Result<(), Error> {
        self.slot()?;
        if self.shape == StructShape::Map {
            if self.keys.is_empty() {
                self.encoder.0.text(key)?;
            } else {
                self.key_cursor =
                    self.encoder
                        .push_mapped_field_key(self.keys, self.key_cursor, key)?;
            }
        }
        value.serialize(&mut *self.encoder)
    }

    #[inline]
    fn end(self) -> Result<(), Error> {
        self.end_inner()
    }
}

impl<W: Write> ser::SerializeStructVariant for CollectionSerializer<'_, W> {
    type Ok = ();
    type Error = Error;

    #[inline(always)]
    fn serialize_field<U: ?Sized + ser::Serialize>(
        &mut self,
        key: &'static str,
        value: &U,
    ) -> Result<(), Error> {
        ser::SerializeStruct::serialize_field(self, key, value)
    }

    #[inline]
    fn end(self) -> Result<(), Error> {
        self.end_inner()
    }
}

/// Serializes a value as CBOR into a [`Write`].
///
/// With the `std` feature any `std::io::Write` is accepted; for repeated
/// small writes consider wrapping the writer in a `std::io::BufWriter`.
///
/// To encode into a new `Vec<u8>`, prefer `to_vec`: a `&mut Vec<u8>`
/// passed here goes through the generic `std::io::Write` impl, which
/// cannot forward the capacity hints of [`Write::reserve`], while
/// `to_vec` pre-reserves.
#[inline]
pub fn to_writer<T: ?Sized + ser::Serialize, W: Write>(value: &T, writer: W) -> Result<(), Error> {
    let mut serializer = Serializer::from(writer);
    value.serialize(&mut serializer)
}

#[cfg(feature = "alloc")]
pub(crate) struct VecWriter<'a>(pub(crate) &'a mut Vec<u8>);

#[cfg(feature = "alloc")]
impl Write for VecWriter<'_> {
    // `inline(always)`: header writes arrive as constant-length arrays, and
    // only full inlining lets those constants reach `extend_from_slice`,
    // turning it into fixed-size stores instead of a memcpy call.
    #[inline(always)]
    fn write_all(&mut self, data: &[u8]) -> Result<(), crate::io::Error> {
        self.0.extend_from_slice(data);
        Ok(())
    }

    #[inline(always)]
    fn write_byte(&mut self, byte: u8) -> Result<(), crate::io::Error> {
        self.0.push(byte);
        Ok(())
    }

    #[inline]
    fn reserve(&mut self, additional: usize) {
        self.0.reserve(additional);
    }

    #[inline]
    fn flush(&mut self) -> Result<(), crate::io::Error> {
        Ok(())
    }
}

struct SliceWriter<'a> {
    buffer: &'a mut [u8],
    written: usize,
}

impl Write for SliceWriter<'_> {
    #[inline]
    fn write_all(&mut self, data: &[u8]) -> Result<(), crate::io::Error> {
        if self.buffer.len() - self.written < data.len() {
            return Err(crate::io::Error::from(crate::io::ErrorKind::WriteZero));
        }

        let end = self.written + data.len();
        self.buffer[self.written..end].copy_from_slice(data);
        self.written = end;
        Ok(())
    }

    #[inline(always)]
    fn write_byte(&mut self, byte: u8) -> Result<(), crate::io::Error> {
        let Some(slot) = self.buffer.get_mut(self.written) else {
            return Err(crate::io::Error::from(crate::io::ErrorKind::WriteZero));
        };
        *slot = byte;
        self.written += 1;
        Ok(())
    }

    #[inline]
    fn flush(&mut self) -> Result<(), crate::io::Error> {
        Ok(())
    }
}

/// Serializes a value as CBOR into a new `Vec<u8>`.
#[cfg(feature = "alloc")]
#[inline]
pub fn to_vec<T: ?Sized + ser::Serialize>(value: &T) -> Result<Vec<u8>, Error> {
    let mut buffer = Vec::new();
    to_vec_into(value, &mut buffer)?;
    Ok(buffer)
}

/// Appends the CBOR encoding of `value` to an existing `Vec<u8>`.
///
/// Unlike passing `&mut Vec<u8>` to [`to_writer`] (which goes through the
/// generic `std::io::Write` adapter when `std` is enabled), this writes
/// directly into `buffer` and honors capacity reservation hints, making it
/// the preferred entry point when reusing a scratch `Vec<u8>`.
///
/// If encoding fails, `buffer` is restored to its original length.
#[cfg(feature = "alloc")]
#[inline]
pub fn to_vec_into<T: ?Sized + ser::Serialize>(
    value: &T,
    buffer: &mut Vec<u8>,
) -> Result<(), Error> {
    let start = buffer.len();
    let result = to_writer(value, VecWriter(buffer));
    if result.is_err() {
        buffer.truncate(start);
    }
    result
}

/// Serializes a value as CBOR into the front of `buffer`, returning the
/// written prefix.
///
/// The encoder itself never allocates, which makes this the natural function
/// without the `alloc` feature; a buffer too small for the value fails
/// with an [`Error::Io`] of kind
/// [`WriteZero`](crate::io::ErrorKind::WriteZero). Use [`serialized_size`]
/// to size the buffer in advance. A custom `Serialize` implementation can
/// still allocate; derived flattened structs buffer their map before writing.
///
/// ```rust
/// let mut buffer = [0u8; 64];
/// let item = cbor2::to_slice(&("id", 42u8), &mut buffer).unwrap();
/// assert_eq!(item, &[0x82, 0x62, b'i', b'd', 0x18, 42]);
/// ```
pub fn to_slice<'a, T: ?Sized + ser::Serialize>(
    value: &T,
    buffer: &'a mut [u8],
) -> Result<&'a mut [u8], Error> {
    let mut ser = Serializer::from(SliceWriter { buffer, written: 0 });
    value.serialize(&mut ser)?;
    let SliceWriter { buffer, written } = ser.into_inner();
    Ok(&mut buffer[..written])
}

/// Computes the exact number of bytes that [`to_writer`] would produce for
/// a value, without writing or buffering anything.
///
/// The value is serialized through the regular serializer into a counting
/// sink, so the result is exact by construction (including preferred float
/// widths, bignums, tags and indefinite-length containers) and no memory is
/// allocated by the encoder. As with [`to_slice`], the value's `Serialize`
/// implementation may allocate (for example, a derived flattened struct).
///
/// ```rust
/// let value = ("hello", 42u64, [1u8, 2, 3]);
/// let size = cbor2::serialized_size(&value).unwrap();
/// let mut buffer = [0; 32];
/// assert_eq!(size as usize, cbor2::to_slice(&value, &mut buffer).unwrap().len());
/// ```
pub fn serialized_size<T: ?Sized + ser::Serialize>(value: &T) -> Result<u64, Error> {
    let mut ser = Serializer::from(ByteCounter(0));
    value.serialize(&mut ser)?;
    Ok(ser.into_inner().0)
}

// A sink that discards everything written to it, keeping only the count.
struct ByteCounter(u64);

impl Write for ByteCounter {
    #[inline(always)]
    fn write_all(&mut self, data: &[u8]) -> Result<(), crate::io::Error> {
        self.0 += data.len() as u64;
        Ok(())
    }

    #[inline(always)]
    fn write_byte(&mut self, _byte: u8) -> Result<(), crate::io::Error> {
        self.0 += 1;
        Ok(())
    }

    #[inline]
    fn flush(&mut self) -> Result<(), crate::io::Error> {
        Ok(())
    }
}

/// Serializes a value as deterministically encoded CBOR into a
/// [`Write`], satisfying the core deterministic encoding
/// requirements of RFC 8949 §4.2.1.
///
/// This is [`to_canonical_writer_with`] using [`KeyOrder::Bytewise`].
#[cfg(feature = "alloc")]
pub fn to_canonical_writer<T: ?Sized + ser::Serialize, W: Write>(
    value: &T,
    writer: W,
) -> Result<(), Error> {
    to_canonical_writer_with(value, writer, KeyOrder::Bytewise)
}

/// Serializes a value as deterministically encoded CBOR into a new
/// `Vec<u8>`, satisfying the core deterministic encoding requirements of
/// RFC 8949 §4.2.1.
///
/// This is [`to_canonical_vec_with`] using [`KeyOrder::Bytewise`].
#[cfg(feature = "alloc")]
pub fn to_canonical_vec<T: ?Sized + ser::Serialize>(value: &T) -> Result<Vec<u8>, Error> {
    to_canonical_vec_with(value, KeyOrder::Bytewise)
}

/// Serializes a value as deterministically encoded CBOR into a
/// [`Write`], sorting map keys in the given [`KeyOrder`].
///
/// See [`Value::canonicalize_with`](crate::Value::canonicalize_with) for
/// the exact normalization rules. Map entries are buffered while their keys
/// are sorted and checked for duplicates, and the complete output is
/// validated before any bytes are written to `writer`.
///
/// Maps with duplicate keys (after normalization) are rejected before
/// anything is written.
#[cfg(feature = "alloc")]
pub fn to_canonical_writer_with<T: ?Sized + ser::Serialize, W: Write>(
    value: &T,
    mut writer: W,
    order: KeyOrder,
) -> Result<(), Error> {
    let bytes = to_canonical_vec_with(value, order)?;
    Ok(writer.write_all(&bytes)?)
}

/// Serializes a value as deterministically encoded CBOR into a new
/// `Vec<u8>`, sorting map keys in the given [`KeyOrder`].
///
/// See [`to_canonical_writer_with`] for details.
#[cfg(feature = "alloc")]
pub fn to_canonical_vec_with<T: ?Sized + ser::Serialize>(
    value: &T,
    order: KeyOrder,
) -> Result<Vec<u8>, Error> {
    crate::value::canonical_to_vec(value, order)
}

/// Appends the deterministic CBOR encoding of `value` to an existing
/// `Vec<u8>`, satisfying RFC 8949 §4.2.1.
///
/// If encoding fails (for example, on duplicate map keys), `buffer` is
/// restored to its original length.
#[cfg(feature = "alloc")]
#[inline]
pub fn to_canonical_vec_into<T: ?Sized + ser::Serialize>(
    value: &T,
    buffer: &mut Vec<u8>,
) -> Result<(), Error> {
    to_canonical_vec_into_with(value, buffer, KeyOrder::Bytewise)
}

/// Appends the deterministic CBOR encoding of `value` to an existing
/// `Vec<u8>`, sorting map keys in the given [`KeyOrder`].
///
/// If encoding fails (for example, on duplicate map keys), `buffer` is
/// restored to its original length.
#[cfg(feature = "alloc")]
pub fn to_canonical_vec_into_with<T: ?Sized + ser::Serialize>(
    value: &T,
    buffer: &mut Vec<u8>,
    order: KeyOrder,
) -> Result<(), Error> {
    crate::value::canonical_to_vec_into(value, buffer, order)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_key_search_matches_whole_names_and_first_valid_entries() {
        let keys = "wrong=a=100;x=bad;x=2;x=3;pré=-4;a=5;aa=6;empty=;=9;eq=name=7";
        for (name, expected) in [
            ("x", Some(2)),
            ("pré", Some(-4)),
            ("a", Some(5)),
            ("aa", Some(6)),
            ("", Some(9)),
            ("wrong", None),
            ("empty", None),
            ("eq", None),
            ("eq=name", None),
            ("a;aa", None),
            ("missing", None),
        ] {
            assert_eq!(
                key_for_field_cursor(keys, KeyCursor::default(), name).0,
                expected,
                "{name}"
            );
        }
    }

    #[cfg(feature = "alloc")]
    #[test]
    fn field_lookup_matches_canonical_entries_only() {
        let keys = "a=01;b=-0;c=+3;d=3;e=-18446744073709551616;f=18446744073709551615;g=-7;h=0";
        let mut cursor = KeyCursor::default();
        for (number, field) in [
            (1, None),
            (3, Some("d")),
            (0, Some("h")),
            (-7, Some("g")),
            (-(1i128 << 64), Some("e")),
            (u64::MAX.into(), Some("f")),
        ] {
            assert_eq!(field_for_key_cursor(keys, &mut cursor, number), field);
        }
        assert_eq!(field_for_key_cursor("", &mut KeyCursor::default(), 0), None);
    }

    #[cfg(feature = "alloc")]
    #[test]
    fn repeated_marker_entries_keep_their_first_mapping_as_the_cursor_moves() {
        let keys = "a=1;b=2;a=3;c=1";
        let mut cursor = KeyCursor::default();
        for (field, number) in [("a", 1), ("b", 2), ("a", 1)] {
            let (mapped, next) = key_for_field_cursor(keys, cursor, field);
            assert_eq!(mapped, Some(number));
            cursor = next;
        }
        let mut cursor = KeyCursor::default();
        for (number, name) in [(1, "a"), (2, "b"), (3, "a"), (1, "a")] {
            assert_eq!(field_for_key_cursor(keys, &mut cursor, number), Some(name));
        }
    }

    #[test]
    fn byte_counter_is_a_well_behaved_sink() {
        let mut counter = ByteCounter(0);
        Write::write_all(&mut counter, b"12345").unwrap();
        Write::flush(&mut counter).unwrap();
        assert_eq!(counter.0, 5);
    }

    // `to_slice` works without any allocation, returning the written
    // prefix and rejecting a buffer that is too small.
    #[test]
    fn to_slice_returns_the_written_prefix() {
        let mut buffer = [0xffu8; 8];
        let item = to_slice(&(1u8, "ab"), &mut buffer).unwrap();
        assert_eq!(item, &[0x82, 0x01, 0x62, b'a', b'b']);

        let mut buffer = [0u8; 2];
        assert!(matches!(
            to_slice(&(1u8, "ab"), &mut buffer),
            Err(Error::Io(..))
        ));
    }
}
