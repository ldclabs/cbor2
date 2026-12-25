//! A dynamic CBOR value.

use alloc::borrow::Cow;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
#[cfg(feature = "std")]
use std::collections::HashMap;

mod canonical;
mod de;
mod integer;
mod ser;

pub use crate::validate::KeyOrder;
pub(crate) use canonical::{
    serialize_to_vec as canonical_to_vec, serialize_to_vec_into as canonical_to_vec_into,
};
pub use integer::Integer;

/// An error when serializing to or deserializing from a [`Value`].
#[derive(Clone, Debug)]
pub enum Error {
    /// A custom error message produced by serde.
    Custom(String),
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::Custom(msg) => write!(f, "{msg}"),
        }
    }
}

// `serde::ser::StdError` is `std::error::Error` whenever it is available,
// and an identical substitute otherwise.
impl serde::ser::StdError for Error {}

impl serde::de::Error for Error {
    #[inline]
    fn custom<T: core::fmt::Display>(msg: T) -> Self {
        Self::Custom(msg.to_string())
    }
}

impl serde::ser::Error for Error {
    #[inline]
    fn custom<T: core::fmt::Display>(msg: T) -> Self {
        Self::Custom(msg.to_string())
    }
}

/// A representation of any CBOR item that can be inspected and manipulated
/// dynamically.
///
/// Maps are represented as `Vec<(Value, Value)>` rather than as an ordered
/// or hashed map type. This preserves the order of the pairs on the wire and
/// makes no assumptions about key uniqueness; convert with `TryFrom` —
/// `HashMap` and `BTreeMap` are supported directly — if you need a map type.
///
/// `Value` intentionally models the serde-visible CBOR data model, not every
/// byte-level spelling. For example, indefinite-length strings are decoded
/// into the same variants as definite-length strings, while unknown tags
/// remain as [`Value::Tag`] and oversized bignums stay as tagged byte
/// strings. Generic simple values that do not have a dedicated serde shape are
/// preserved as [`Value::Simple`]; `undefined`, which serde sees as an absent
/// value, decodes to [`Value::Null`] like `null` does (use the byte-level
/// [`to_cdn`](crate::to_cdn) when the distinction matters).
#[non_exhaustive]
#[derive(Clone, PartialEq, PartialOrd)]
pub enum Value {
    /// An integer (major type 0 or 1).
    Integer(Integer),

    /// A byte string (major type 2).
    Bytes(Vec<u8>),

    /// A floating-point value (major type 7).
    Float(f64),

    /// A text string (major type 3).
    Text(String),

    /// A boolean (major type 7).
    Bool(bool),

    /// Null (major type 7).
    Null,

    /// A tagged value (major type 6).
    Tag(u64, Box<Value>),

    /// An array (major type 4).
    Array(Vec<Value>),

    /// A map (major type 5).
    Map(Vec<(Value, Value)>),

    /// A CBOR simple value (major type 7).
    Simple(crate::Simple),
}

/// Formats the value as indented CBOR diagnostic notation (RFC 8949 §8).
///
/// This is the multi-line counterpart of the [`Display`](Self#impl-Display-for-Value)
/// implementation: arrays and maps spread one element per line, nested
/// levels are indented by two spaces, and scalars render exactly as in
/// the compact form. Nesting is bounded as in `Display`.
///
/// ```
/// use cbor2::cbor;
///
/// let value = cbor!({ "a": [1, 2] }).unwrap();
/// assert_eq!(
///     format!("{value:?}"),
///     "{\n  \"a\": [\n    1,\n    2\n  ]\n}"
/// );
/// ```
impl core::fmt::Debug for Value {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        crate::diag::write_value(f, self, Some(0), crate::de::DEFAULT_RECURSION_LIMIT)
    }
}

macro_rules! accessors {
    (
        ref {
            $(#[doc = $doc:literal] $is:ident $as:ident $as_mut:ident $into:ident($variant:ident) -> &$as_ty:ty, $owned_ty:ty;)+
        }
        copy {
            $(#[doc = $cdoc:literal] $cis:ident $cas:ident $cinto:ident($cvariant:ident) -> $cty:ty;)+
        }
    ) => {
        $(
            #[doc = concat!("Returns true if the value is ", $doc, ".")]
            #[inline]
            pub fn $is(&self) -> bool {
                matches!(self, Value::$variant(..))
            }

            #[doc = concat!("If the value is ", $doc, ", returns a reference to it. Returns `None` otherwise.")]
            #[inline]
            pub fn $as(&self) -> Option<&$as_ty> {
                match self {
                    Value::$variant(x) => Some(x),
                    _ => None,
                }
            }

            #[doc = concat!("If the value is ", $doc, ", returns a mutable reference to it. Returns `None` otherwise.")]
            #[inline]
            pub fn $as_mut(&mut self) -> Option<&mut $owned_ty> {
                match self {
                    Value::$variant(x) => Some(x),
                    _ => None,
                }
            }

            #[doc = concat!("If the value is ", $doc, ", returns it as `Ok`. Returns `Err(self)` otherwise.")]
            #[inline]
            pub fn $into(self) -> Result<$owned_ty, Self> {
                match self {
                    Value::$variant(x) => Ok(x),
                    other => Err(other),
                }
            }
        )+
        $(
            #[doc = concat!("Returns true if the value is ", $cdoc, ".")]
            #[inline]
            pub fn $cis(&self) -> bool {
                matches!(self, Value::$cvariant(..))
            }

            #[doc = concat!("If the value is ", $cdoc, ", returns it. Returns `None` otherwise.")]
            #[inline]
            pub fn $cas(&self) -> Option<$cty> {
                match self {
                    Value::$cvariant(x) => Some(*x),
                    _ => None,
                }
            }

            #[doc = concat!("If the value is ", $cdoc, ", returns it as `Ok`. Returns `Err(self)` otherwise.")]
            #[inline]
            pub fn $cinto(self) -> Result<$cty, Self> {
                match self {
                    Value::$cvariant(x) => Ok(x),
                    other => Err(other),
                }
            }
        )+
    };
}

impl Value {
    accessors! {
        ref {
            #[doc = "a byte string"]
            is_bytes as_bytes as_bytes_mut into_bytes(Bytes) -> &Vec<u8>, Vec<u8>;

            #[doc = "a text string"]
            is_text as_text as_text_mut into_text(Text) -> &str, String;

            #[doc = "an array"]
            is_array as_array as_array_mut into_array(Array) -> &Vec<Value>, Vec<Value>;

            #[doc = "a map"]
            is_map as_map as_map_mut into_map(Map) -> &Vec<(Value, Value)>, Vec<(Value, Value)>;
        }
        copy {
            #[doc = "an integer"]
            is_integer as_integer into_integer(Integer) -> Integer;

            #[doc = "a float"]
            is_float as_float into_float(Float) -> f64;

            #[doc = "a boolean"]
            is_bool as_bool into_bool(Bool) -> bool;

            #[doc = "a CBOR simple value"]
            is_simple as_simple into_simple(Simple) -> crate::Simple;
        }
    }

    /// Returns true if the value is null.
    #[inline]
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// Returns true if the value is a tag.
    #[inline]
    pub fn is_tag(&self) -> bool {
        matches!(self, Value::Tag(..))
    }

    /// If the value is a tag, returns the tag number and a reference to the
    /// inner value. Returns `None` otherwise.
    #[inline]
    pub fn as_tag(&self) -> Option<(u64, &Value)> {
        match self {
            Value::Tag(tag, data) => Some((*tag, data)),
            _ => None,
        }
    }

    /// If the value is a tag, returns mutable references to the tag number
    /// and the inner value. Returns `None` otherwise.
    #[inline]
    pub fn as_tag_mut(&mut self) -> Option<(&mut u64, &mut Value)> {
        match self {
            Value::Tag(tag, data) => Some((tag, data.as_mut())),
            _ => None,
        }
    }

    /// If the value is a tag, returns the pair of the tag number and the
    /// inner value as `Ok`. Returns `Err(self)` otherwise.
    #[inline]
    pub fn into_tag(self) -> Result<(u64, Box<Value>), Self> {
        match self {
            Value::Tag(tag, data) => Ok((tag, data)),
            other => Err(other),
        }
    }
}

/// Formats the value in CBOR diagnostic notation (RFC 8949 §8).
///
/// Byte strings appear as `h'..'`; printable text (including non-ASCII
/// such as CJK and emoji) is emitted directly, with control and invisible
/// formatting characters escaped as `\uXXXX`; floats always carry a
/// decimal point or exponent; small bignum tags (2 and 3) are written as
/// plain integers, and very large bignum payloads fall back to explicit
/// tag/bytes notation.
///
/// Nesting is bounded by [`DEFAULT_RECURSION_LIMIT`](crate::de::DEFAULT_RECURSION_LIMIT),
/// exactly like the wire-level [`diagnostic`](crate::diagnostic) renderer.
/// A value nested deeper — only possible by building it programmatically,
/// give or take one level at the boundary — returns [`core::fmt::Error`]
/// instead of exhausting the stack. Note `format!`/`to_string` panic on
/// such an error; probe with `write!(&mut String::new(), ..)` when
/// arbitrarily deep values are possible.
///
/// ```
/// use cbor2::{cbor, Value};
///
/// let value = cbor!({ "k": [1, -2.5, null] }).unwrap();
/// assert_eq!(value.to_string(), r#"{"k": [1, -2.5, null]}"#);
/// ```
impl core::fmt::Display for Value {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        crate::diag::write_value(f, self, None, crate::de::DEFAULT_RECURSION_LIMIT)
    }
}

macro_rules! implfrom {
    ($($variant:ident($t:ty)),+ $(,)?) => {
        $(
            impl From<$t> for Value {
                #[inline]
                fn from(value: $t) -> Self {
                    Self::$variant(value.into())
                }
            }
        )+
    };
}

implfrom! {
    Integer(Integer),
    Integer(u64),
    Integer(i64),
    Integer(u32),
    Integer(i32),
    Integer(u16),
    Integer(i16),
    Integer(u8),
    Integer(i8),

    Bytes(Vec<u8>),
    Bytes(&[u8]),

    Float(f64),

    Text(String),
    Text(&str),

    Bool(bool),
    Simple(crate::Simple),

    Array(&[Value]),
    Array(Vec<Value>),

    Map(&[(Value, Value)]),
    Map(Vec<(Value, Value)>),
}

impl From<f32> for Value {
    fn from(value: f32) -> Self {
        Self::Float(crate::core::f32_to_f64(value.to_bits()))
    }
}

impl From<u128> for Value {
    #[inline]
    fn from(value: u128) -> Self {
        if let Ok(x) = Integer::try_from(value) {
            return Value::Integer(x);
        }

        let mut bytes = &value.to_be_bytes()[..];
        while let Some(0) = bytes.first() {
            bytes = &bytes[1..];
        }

        Value::Tag(crate::core::tag::BIGPOS, Value::Bytes(bytes.into()).into())
    }
}

impl From<i128> for Value {
    #[inline]
    fn from(value: i128) -> Self {
        if let Ok(x) = Integer::try_from(value) {
            return Value::Integer(x);
        }

        let (tag, raw) = match value.is_negative() {
            true => (crate::core::tag::BIGNEG, value as u128 ^ !0),
            false => (crate::core::tag::BIGPOS, value as u128),
        };

        let mut bytes = &raw.to_be_bytes()[..];
        while let Some(0) = bytes.first() {
            bytes = &bytes[1..];
        }

        Value::Tag(tag, Value::Bytes(bytes.into()).into())
    }
}

impl From<char> for Value {
    #[inline]
    fn from(value: char) -> Self {
        let mut v = String::with_capacity(value.len_utf8());
        v.push(value);
        Value::Text(v)
    }
}

impl From<Cow<'_, str>> for Value {
    #[inline]
    fn from(value: Cow<'_, str>) -> Self {
        Value::Text(value.into_owned())
    }
}

impl<const N: usize> From<[u8; N]> for Value {
    #[inline]
    fn from(value: [u8; N]) -> Self {
        Value::Bytes(value.into())
    }
}

impl<const N: usize> From<&[u8; N]> for Value {
    #[inline]
    fn from(value: &[u8; N]) -> Self {
        Value::Bytes(value.into())
    }
}

#[cfg(any(target_pointer_width = "32", target_pointer_width = "64"))]
impl From<usize> for Value {
    #[inline]
    fn from(value: usize) -> Self {
        Value::Integer(value.into())
    }
}

#[cfg(any(target_pointer_width = "32", target_pointer_width = "64"))]
impl From<isize> for Value {
    #[inline]
    fn from(value: isize) -> Self {
        Value::Integer(value.into())
    }
}

/// Converts `Some` to the inner value and `None` to [`Value::Null`].
impl<T: Into<Value>> From<Option<T>> for Value {
    #[inline]
    fn from(value: Option<T>) -> Self {
        match value {
            Some(value) => value.into(),
            None => Value::Null,
        }
    }
}

/// Converts to [`Value::Map`], keeping the map's iteration order — which
/// a `HashMap` randomizes. Encode with the `to_canonical_*` functions (or
/// [`canonicalize`](Value::canonicalize) first) when a deterministic
/// order matters.
///
/// ```
/// use std::collections::HashMap;
/// use cbor2::Value;
///
/// let map: HashMap<&str, u64> = [("a", 1)].into();
/// assert_eq!(Value::from(map), cbor2::cbor!({ "a": 1 }).unwrap());
/// ```
#[cfg(feature = "std")]
impl<K: Into<Value>, V: Into<Value>> From<HashMap<K, V>> for Value {
    fn from(value: HashMap<K, V>) -> Self {
        Value::Map(
            value
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
        )
    }
}

/// Converts to [`Value::Map`] in the map's order: ascending by key.
impl<K: Into<Value>, V: Into<Value>> From<BTreeMap<K, V>> for Value {
    fn from(value: BTreeMap<K, V>) -> Self {
        Value::Map(
            value
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
        )
    }
}

/// Collects an iterator of values into [`Value::Array`].
///
/// ```
/// use cbor2::Value;
///
/// let value: Value = (1..=3).collect();
/// assert_eq!(value, cbor2::cbor!([1, 2, 3]).unwrap());
/// ```
impl<T: Into<Value>> FromIterator<T> for Value {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        Value::Array(iter.into_iter().map(Into::into).collect())
    }
}

// A serde-style "invalid type" error for a failed conversion.
fn invalid_type(value: &Value, expected: &'static str) -> Error {
    serde::de::Error::invalid_type(value.into(), &expected)
}

macro_rules! tryfrom_value {
    ($($t:ty: $variant:ident => $expected:literal,)+) => {$(
        #[doc = concat!("Converts from [`Value::", stringify!($variant), "`]; any other variant is an `\"invalid type\"` error.")]
        ///
        /// The [`Value::into_*`](Value::into_bytes) accessors are the
        /// non-consuming-on-failure alternative: they hand the original
        /// value back instead of an error message.
        impl TryFrom<Value> for $t {
            type Error = Error;

            #[inline]
            fn try_from(value: Value) -> Result<Self, Error> {
                match value {
                    Value::$variant(x) => Ok(x),
                    other => Err(invalid_type(&other, $expected)),
                }
            }
        }
    )+};
}

tryfrom_value! {
    Integer: Integer => "integer",
    Vec<u8>: Bytes => "bytes",
    f64: Float => "float",
    String: Text => "text",
    bool: Bool => "bool",
    crate::Simple: Simple => "simple",
    Vec<Value>: Array => "array",
    Vec<(Value, Value)>: Map => "map",
}

/// Converts from a single-character [`Value::Text`].
impl TryFrom<Value> for char {
    type Error = Error;

    fn try_from(value: Value) -> Result<Self, Error> {
        if let Value::Text(text) = &value {
            let mut chars = text.chars();
            if let (Some(c), None) = (chars.next(), chars.next()) {
                return Ok(c);
            }
        }

        Err(invalid_type(&value, "a single-character text"))
    }
}

macro_rules! tryfrom_int {
    ($($(#[$($attr:meta)+])? $t:ident)+) => {$(
        $(#[$($attr)+])?
        #[doc = concat!("Converts from a [`Value::Integer`] in `", stringify!($t), "` range.")]
        impl TryFrom<Value> for $t {
            type Error = Error;

            #[inline]
            fn try_from(value: Value) -> Result<Self, Error> {
                match value {
                    Value::Integer(x) => $t::try_from(x).map_err(|_| {
                        Error::Custom(format!(
                            concat!(
                                "invalid value: integer `{}`, expected ",
                                stringify!($t),
                            ),
                            i128::from(x),
                        ))
                    }),
                    other => Err(invalid_type(&other, "integer")),
                }
            }
        }
    )+};
}

tryfrom_int! {
    u8 u16 u32 u64
    i8 i16 i32 i64

    #[cfg(any(target_pointer_width = "32", target_pointer_width = "64"))]
    usize

    #[cfg(any(target_pointer_width = "32", target_pointer_width = "64"))]
    isize
}

/// Converts from any integer representation that fits, including the
/// bignum form (tag 2 or 3) that [`From<u128>`](Value#impl-From%3Cu128%3E-for-Value)
/// produces for values beyond 64 bits.
impl TryFrom<Value> for u128 {
    type Error = Error;

    #[inline]
    fn try_from(value: Value) -> Result<Self, Error> {
        value.deserialized()
    }
}

/// Converts from any integer representation that fits, including the
/// bignum form (tag 2 or 3) that [`From<i128>`](Value#impl-From%3Ci128%3E-for-Value)
/// produces for values beyond 64 bits.
impl TryFrom<Value> for i128 {
    type Error = Error;

    #[inline]
    fn try_from(value: Value) -> Result<Self, Error> {
        value.deserialized()
    }
}

// Converts the entries of a map, reporting the first failure.
fn map_entries<K, V, M>(pairs: Vec<(Value, Value)>) -> Result<M, Error>
where
    K: TryFrom<Value>,
    K::Error: core::fmt::Display,
    V: TryFrom<Value>,
    V::Error: core::fmt::Display,
    M: FromIterator<(K, V)>,
{
    pairs
        .into_iter()
        .map(|(k, v)| {
            Ok((
                K::try_from(k).map_err(|err| Error::Custom(format!("invalid map key: {err}")))?,
                V::try_from(v).map_err(|err| Error::Custom(format!("invalid map value: {err}")))?,
            ))
        })
        .collect()
}

/// Converts from [`Value::Map`], converting every key and value in turn;
/// later duplicate keys overwrite earlier ones. For deep, typed
/// extraction with detailed errors prefer
/// [`Value::deserialized`](Value::deserialized).
///
/// ```
/// use std::collections::HashMap;
/// use cbor2::Value;
///
/// let value = cbor2::cbor!({ "a": 1, "b": 2 }).unwrap();
/// let map: HashMap<String, u64> = value.try_into().unwrap();
/// assert_eq!(map["a"], 1);
/// ```
#[cfg(feature = "std")]
impl<K, V> TryFrom<Value> for HashMap<K, V>
where
    K: TryFrom<Value> + Eq + core::hash::Hash,
    K::Error: core::fmt::Display,
    V: TryFrom<Value>,
    V::Error: core::fmt::Display,
{
    type Error = Error;

    fn try_from(value: Value) -> Result<Self, Error> {
        match value {
            Value::Map(pairs) => map_entries(pairs),
            other => Err(invalid_type(&other, "map")),
        }
    }
}

/// Converts from [`Value::Map`], converting every key and value in turn;
/// later duplicate keys overwrite earlier ones.
impl<K, V> TryFrom<Value> for BTreeMap<K, V>
where
    K: TryFrom<Value> + Ord,
    K::Error: core::fmt::Display,
    V: TryFrom<Value>,
    V::Error: core::fmt::Display,
{
    type Error = Error;

    fn try_from(value: Value) -> Result<Self, Error> {
        match value {
            Value::Map(pairs) => map_entries(pairs),
            other => Err(invalid_type(&other, "map")),
        }
    }
}
