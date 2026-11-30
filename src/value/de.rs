use alloc::{boxed::Box, string::String, vec::Vec};

use serde::de::{self, Deserializer as _};

use super::{Error, Integer, Value};
use crate::core::tag;
use crate::ser::StructShape;
use crate::simple::SimpleAccess;
use crate::tag::TagAccess;

#[inline]
fn untag(mut value: &Value) -> &Value {
    while let Value::Tag(.., inner) = value {
        value = inner;
    }
    value
}

impl From<Integer> for de::Unexpected<'_> {
    #[inline]
    fn from(value: Integer) -> Self {
        u64::try_from(value)
            .map(de::Unexpected::Unsigned)
            .unwrap_or_else(|_| {
                i64::try_from(value)
                    .map(de::Unexpected::Signed)
                    .unwrap_or(de::Unexpected::Other("large integer"))
            })
    }
}

impl<'a> From<&'a Value> for de::Unexpected<'a> {
    #[inline]
    fn from(value: &'a Value) -> Self {
        match value {
            Value::Bool(x) => Self::Bool(*x),
            Value::Integer(x) => Self::from(*x),
            Value::Float(x) => Self::Float(*x),
            Value::Bytes(x) => Self::Bytes(x),
            Value::Text(x) => Self::Str(x),
            Value::Array(..) => Self::Seq,
            Value::Map(..) => Self::Map,
            Value::Null => Self::Other("null"),
            Value::Simple(..) => Self::Other("simple"),
            Value::Tag(..) => Self::Other("tag"),
        }
    }
}

macro_rules! mkvisit {
    ($($f:ident($v:ty)),+ $(,)?) => {
        $(
            #[inline]
            fn $f<E: de::Error>(self, v: $v) -> Result<Self::Value, E> {
                Ok(v.into())
            }
        )+
    };
}

// Wait for a real item before spending even the bounded capacity hint.
fn collect_items<T, E>(
    hint: Option<usize>,
    mut next: impl FnMut() -> Result<Option<T>, E>,
) -> Result<Vec<T>, E> {
    let Some(first) = next()? else {
        return Ok(Vec::new());
    };
    let mut items = Vec::with_capacity(hint.unwrap_or(0).min(1024));
    items.push(first);
    while let Some(item) = next()? {
        items.push(item);
    }
    Ok(items)
}

struct Visitor;

impl<'de> de::Visitor<'de> for Visitor {
    type Value = Value;

    fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "a valid CBOR item")
    }

    mkvisit! {
        visit_bool(bool),
        visit_f32(f32),
        visit_f64(f64),

        visit_i8(i8),
        visit_i16(i16),
        visit_i32(i32),
        visit_i64(i64),
        visit_i128(i128),

        visit_u8(u8),
        visit_u16(u16),
        visit_u32(u32),
        visit_u64(u64),
        visit_u128(u128),

        visit_char(char),
        visit_str(&str),
        visit_borrowed_str(&'de str),
        visit_string(String),

        visit_bytes(&[u8]),
        visit_borrowed_bytes(&'de [u8]),
        visit_byte_buf(Vec<u8>),
    }

    #[inline]
    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    #[inline]
    fn visit_some<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }

    #[inline]
    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    #[inline]
    fn visit_newtype_struct<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }

    #[inline]
    fn visit_seq<A: de::SeqAccess<'de>>(self, mut acc: A) -> Result<Self::Value, A::Error> {
        collect_items(acc.size_hint(), || acc.next_element()).map(Value::Array)
    }

    #[inline]
    fn visit_map<A: de::MapAccess<'de>>(self, mut acc: A) -> Result<Self::Value, A::Error> {
        collect_items(acc.size_hint(), || acc.next_entry()).map(Value::Map)
    }

    // The only enums a `Value` can absorb are this crate's internal CBOR
    // extension protocols; see the `tag` and `simple` modules.
    #[inline]
    fn visit_enum<A: de::EnumAccess<'de>>(self, acc: A) -> Result<Self::Value, A::Error> {
        use de::VariantAccess;

        struct Inner;

        impl<'de> de::Visitor<'de> for Inner {
            type Value = Value;

            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                write!(f, "a tag number and a value")
            }

            #[inline]
            fn visit_seq<A: de::SeqAccess<'de>>(self, mut acc: A) -> Result<Self::Value, A::Error> {
                let tag: u64 = acc
                    .next_element()?
                    .ok_or_else(|| de::Error::custom("expected tag"))?;
                let val = acc
                    .next_element()?
                    .ok_or_else(|| de::Error::custom("expected value"))?;
                Ok(Value::Tag(tag, Box::new(val)))
            }
        }

        let (name, data): (String, _) = acc.variant()?;
        if name == crate::simple::VALUE {
            let value = data.newtype_variant::<u8>()?;
            let simple = crate::Simple::new(value)
                .ok_or_else(|| de::Error::custom("invalid CBOR simple value"))?;
            return Ok(Value::Simple(simple));
        }

        if name != crate::tag::TAGGED {
            return Err(de::Error::custom("expected tag or simple value"));
        }

        data.tuple_variant(2, Inner)
    }
}

impl<'de> de::Deserialize<'de> for Value {
    #[inline]
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(Visitor)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IdentifierMode {
    Placeholder,
    PreserveInteger,
}

struct Deserializer<T>(T, IdentifierMode);

impl<T> Deserializer<T> {
    #[inline]
    fn new(value: T) -> Self {
        Self(value, IdentifierMode::Placeholder)
    }

    #[inline]
    fn preserve_integer_identifiers(value: T) -> Self {
        Self(value, IdentifierMode::PreserveInteger)
    }

    #[inline]
    fn nested<U>(&self, value: U) -> Deserializer<U> {
        Deserializer(value, self.1)
    }
}

impl Deserializer<&Value> {
    fn integer<N>(&self, kind: &'static str) -> Result<N, Error>
    where
        N: TryFrom<u128> + TryFrom<i128>,
    {
        fn raw(value: &Value) -> Result<u128, Error> {
            let mut buffer = [0u8; 16];

            let bytes = match value {
                Value::Bytes(bytes) => {
                    // Skip leading zeros...
                    let mut bytes: &[u8] = bytes.as_ref();
                    while bytes.len() > buffer.len() && bytes[0] == 0 {
                        bytes = &bytes[1..];
                    }

                    if bytes.len() > buffer.len() {
                        return Err(de::Error::custom("bigint too large"));
                    }

                    bytes
                }

                _ => return Err(de::Error::invalid_type(value.into(), &"bytes")),
            };

            buffer[16 - bytes.len()..].copy_from_slice(bytes);
            Ok(u128::from_be_bytes(buffer))
        }

        // Unknown tags are transparent for integer targets, exactly as in
        // the streaming deserializer; only the bignum tags are interpreted.
        let mut value = self.0;
        while let Value::Tag(t, v) = value {
            if *t == tag::BIGPOS || *t == tag::BIGNEG {
                break;
            }
            value = v;
        }

        let err = || de::Error::invalid_type(value.into(), &kind);

        Ok(match value {
            Value::Integer(x) => i128::from(*x).try_into().map_err(|_| err())?,
            Value::Tag(t, v) if *t == tag::BIGPOS => raw(v)?.try_into().map_err(|_| err())?,
            Value::Tag(t, v) if *t == tag::BIGNEG => i128::try_from(raw(v)?)
                .map(|x| x ^ !0)
                .map_err(|_| err())
                .and_then(|x| x.try_into().map_err(|_| err()))?,
            _ => return Err(de::Error::invalid_type(value.into(), &"(big)int")),
        })
    }
}

impl<'de> de::Deserializer<'de> for Deserializer<&Value> {
    type Error = Error;

    #[inline]
    fn deserialize_any<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.0 {
            Value::Bytes(x) => visitor.visit_bytes(x),
            Value::Text(x) => visitor.visit_str(x),
            Value::Array(x) => visit_seq(x, self.1, visitor),
            Value::Map(x) => visit_map(x, "", self.1, visitor),
            Value::Bool(x) => visitor.visit_bool(*x),
            Value::Null => visitor.visit_none(),
            Value::Simple(x) => visitor.visit_enum(SimpleAccess::new(*x)),

            Value::Tag(t, v) => {
                let parent = self.nested(v.as_ref());
                visitor.visit_enum(TagAccess::new(parent, Some(*t)))
            }

            Value::Integer(x) => {
                if let Ok(x) = u64::try_from(*x) {
                    visitor.visit_u64(x)
                } else if let Ok(x) = i64::try_from(*x) {
                    visitor.visit_i64(x)
                } else {
                    visitor.visit_i128(i128::from(*x))
                }
            }

            Value::Float(x) => visitor.visit_f64(*x),
        }
    }

    #[inline]
    fn deserialize_bool<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match untag(self.0) {
            Value::Bool(x) => visitor.visit_bool(*x),
            Value::Simple(crate::Simple::FALSE) => visitor.visit_bool(false),
            Value::Simple(crate::Simple::TRUE) => visitor.visit_bool(true),
            value => Err(de::Error::invalid_type(value.into(), &"bool")),
        }
    }

    #[inline]
    fn deserialize_f32<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        if let Value::Float(value) = untag(self.0) {
            if let Some(bits) = crate::core::f64_to_f32(*value) {
                return visitor.visit_f32(f32::from_bits(bits));
            }
        }
        self.deserialize_f64(visitor)
    }

    #[inline]
    fn deserialize_f64<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match untag(self.0) {
            Value::Float(x) => visitor.visit_f64(*x),
            value => Err(de::Error::invalid_type(value.into(), &"f64")),
        }
    }

    fn deserialize_i8<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_i8(self.integer("i8")?)
    }

    fn deserialize_i16<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_i16(self.integer("i16")?)
    }

    fn deserialize_i32<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_i32(self.integer("i32")?)
    }

    fn deserialize_i64<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_i64(self.integer("i64")?)
    }

    fn deserialize_i128<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_i128(self.integer("i128")?)
    }

    fn deserialize_u8<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_u8(self.integer("u8")?)
    }

    fn deserialize_u16<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_u16(self.integer("u16")?)
    }

    fn deserialize_u32<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_u32(self.integer("u32")?)
    }

    fn deserialize_u64<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_u64(self.integer("u64")?)
    }

    fn deserialize_u128<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_u128(self.integer("u128")?)
    }

    fn deserialize_char<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let value = untag(self.0);
        if let Value::Text(x) = value {
            let mut chars = x.chars();
            if let (Some(c), None) = (chars.next(), chars.next()) {
                return visitor.visit_char(c);
            }
        }
        Err(de::Error::invalid_type(value.into(), &"char"))
    }

    fn deserialize_str<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match untag(self.0) {
            Value::Text(x) => visitor.visit_str(x),
            value => Err(de::Error::invalid_type(value.into(), &"str")),
        }
    }

    fn deserialize_string<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_str(visitor)
    }

    fn deserialize_bytes<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match untag(self.0) {
            Value::Bytes(x) => visitor.visit_bytes(x),
            Value::Array(x) => visit_seq(x, self.1, visitor),
            value => Err(de::Error::invalid_type(value.into(), &"bytes")),
        }
    }

    fn deserialize_byte_buf<V: de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.deserialize_bytes(visitor)
    }

    fn deserialize_seq<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match untag(self.0) {
            Value::Array(x) => visit_seq(x, self.1, visitor),
            Value::Bytes(x) => crate::de::visit_byte_seq(x, visitor).map_err(de::Error::custom),
            value => Err(de::Error::invalid_type(value.into(), &"array")),
        }
    }

    fn deserialize_map<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match untag(self.0) {
            Value::Map(x) => visit_map(x, "", self.1, visitor),
            value => Err(de::Error::invalid_type(value.into(), &"map")),
        }
    }

    fn deserialize_struct<V: de::Visitor<'de>>(
        self,
        name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let Some(marker) = crate::ser::parse_struct_marker(name) else {
            return self.deserialize_map(visitor);
        };

        let value = untag(self.0);
        match (marker.shape, value) {
            (StructShape::Map, Value::Map(x)) => visit_map(x, marker.keys, self.1, visitor),
            (StructShape::Map, _) => Err(de::Error::invalid_type(value.into(), &"map")),
            (StructShape::Array, Value::Array(x)) => visit_seq(x, self.1, visitor),
            (StructShape::Array, _) => Err(de::Error::invalid_type(value.into(), &"array")),
        }
    }

    fn deserialize_tuple<V: de::Visitor<'de>>(
        self,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_tuple_struct<V: de::Visitor<'de>>(
        self,
        _name: &'static str,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_identifier<V: de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        match untag(self.0) {
            Value::Text(x) => visitor.visit_str(x),
            Value::Bytes(x) => visitor.visit_bytes(x),
            // Integer keys match struct fields through the key table of a
            // marked struct (handled in `ValueMapAccess`). In normal
            // identifier positions they take a placeholder form that matches
            // no field, so they are simply unknown. The preserve mode is only
            // used by derived `#[serde(flatten)]` recovery, where serde needs
            // the original unknown key in the flatten buffer.
            Value::Integer(x) if self.1 == IdentifierMode::PreserveInteger => {
                let key = i128::from(*x);
                if let Ok(key) = u64::try_from(key) {
                    visitor.visit_u64(key)
                } else if let Ok(key) = i64::try_from(key) {
                    visitor.visit_i64(key)
                } else {
                    let mut buf = [0u8; 32];
                    visitor.visit_str(crate::ser::format_int_key(key, &mut buf))
                }
            }
            Value::Integer(x) => {
                let mut buf = [0u8; 32];
                visitor.visit_str(crate::ser::format_int_key(i128::from(*x), &mut buf))
            }
            value => Err(de::Error::invalid_type(value.into(), &"str or integer")),
        }
    }

    fn deserialize_ignored_any<V: de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        // The tree is already in memory; skipping it consumes no input and
        // needs no traversal of the ignored subtree.
        visitor.visit_unit()
    }

    #[inline]
    fn deserialize_option<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.0 {
            Value::Null | Value::Simple(crate::Simple::NULL | crate::Simple::UNDEFINED) => {
                visitor.visit_none()
            }
            x => visitor.visit_some(Self(x, self.1)),
        }
    }

    #[inline]
    fn deserialize_unit<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match untag(self.0) {
            Value::Null | Value::Simple(crate::Simple::NULL | crate::Simple::UNDEFINED) => {
                visitor.visit_unit()
            }
            value => Err(de::Error::invalid_type(value.into(), &"null")),
        }
    }

    #[inline]
    fn deserialize_unit_struct<V: de::Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.deserialize_unit(visitor)
    }

    #[inline]
    fn deserialize_newtype_struct<V: de::Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        // A `RawValue` captures the `Value` re-encoded in preferred form.
        if name == crate::raw::NAME || name == crate::flatten::fields::RAW_ITEM {
            let bytes = crate::to_vec(self.0).map_err(de::Error::custom)?;
            return visitor.visit_byte_buf(bytes);
        }

        if let Value::Tag(tag, inner) = self.0 {
            if crate::ser::parse_struct_marker(name).and_then(|marker| marker.tag) == Some(*tag) {
                return visitor.visit_newtype_struct(self.nested(inner.as_ref()));
            }
        }
        visitor.visit_newtype_struct(self)
    }

    #[inline]
    fn deserialize_enum<V: de::Visitor<'de>>(
        self,
        name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        if name == crate::simple::NAME {
            return match untag(self.0) {
                Value::Simple(x) => visitor.visit_enum(SimpleAccess::new(*x)),
                Value::Bool(false) => visitor.visit_enum(SimpleAccess::new(crate::Simple::FALSE)),
                Value::Bool(true) => visitor.visit_enum(SimpleAccess::new(crate::Simple::TRUE)),
                Value::Null => visitor.visit_enum(SimpleAccess::new(crate::Simple::NULL)),
                value => Err(de::Error::invalid_type(value.into(), &"simple value")),
            };
        }

        if name == crate::tag::NAME {
            let (tag, val) = match self.0 {
                Value::Tag(t, v) => (Some(*t), v.as_ref()),
                v => (None, v),
            };

            let parent = self.nested(val);
            return visitor.visit_enum(TagAccess::new(parent, tag));
        }

        match untag(self.0) {
            Value::Map(x) if x.len() == 1 => visitor.visit_enum(ValueEnum {
                key: &x[0].0,
                payload: Some(&x[0].1),
                marker: crate::ser::parse_struct_marker(name),
                mode: self.1,
            }),
            x @ Value::Text(..) => visitor.visit_enum(ValueEnum {
                key: x,
                payload: None,
                marker: None,
                mode: self.1,
            }),
            value => Err(de::Error::invalid_type(value.into(), &"map")),
        }
    }

    #[inline]
    fn is_human_readable(&self) -> bool {
        false
    }
}

fn visit_seq<'de, V: de::Visitor<'de>>(
    items: &[Value],
    mode: IdentifierMode,
    visitor: V,
) -> Result<V::Value, Error> {
    let mut access = Deserializer(items.iter(), mode);
    let value = visitor.visit_seq(&mut access)?;
    if access.0.next().is_some() {
        return Err(de::Error::custom("unconsumed array elements"));
    }
    Ok(value)
}

#[inline]
fn visit_map<'de, V: de::Visitor<'de>>(
    items: &[(Value, Value)],
    keys: &'static str,
    mode: IdentifierMode,
    visitor: V,
) -> Result<V::Value, Error> {
    if keys.is_empty() {
        visit_map_with::<false, _>(items, "", mode, visitor)
    } else {
        visit_map_with::<true, _>(items, keys, mode, visitor)
    }
}

#[inline]
fn visit_map_with<'de, const KEYED: bool, V: de::Visitor<'de>>(
    items: &[(Value, Value)],
    keys: &'static str,
    mode: IdentifierMode,
    visitor: V,
) -> Result<V::Value, Error> {
    let mut access = ValueMapAccess::<_, KEYED> {
        iter: items.iter(),
        pending: None,
        keys,
        key_cursor: crate::ser::KeyCursor::default(),
        mode,
    };
    let value = visitor.visit_map(&mut access)?;
    if access.pending.is_some() {
        return Err(de::Error::custom("missing map value"));
    }
    if access.iter.next().is_some() {
        return Err(de::Error::custom("unconsumed map entries"));
    }
    Ok(value)
}

impl<'a, 'de, T: Iterator<Item = &'a Value>> de::SeqAccess<'de> for Deserializer<T> {
    type Error = Error;

    #[inline]
    fn next_element_seed<U: de::DeserializeSeed<'de>>(
        &mut self,
        seed: U,
    ) -> Result<Option<U::Value>, Self::Error> {
        let mode = self.1;
        match self.0.next() {
            None => Ok(None),
            Some(v) => seed.deserialize(Deserializer(v, mode)).map(Some),
        }
    }

    #[inline]
    fn size_hint(&self) -> Option<usize> {
        match self.0.size_hint() {
            (lower, Some(upper)) if lower == upper => Some(upper),
            _ => None,
        }
    }
}

struct ValueMapAccess<'a, T, const KEYED: bool = false> {
    iter: T,
    pending: Option<&'a Value>,
    keys: &'static str,
    key_cursor: crate::ser::KeyCursor,
    mode: IdentifierMode,
}

impl<'a, T, const KEYED: bool> ValueMapAccess<'a, T, KEYED> {
    fn next_keyed<'de, K: de::DeserializeSeed<'de>>(
        &mut self,
        key: &'a Value,
        seed: K,
    ) -> Result<Option<K::Value>, Error> {
        let Value::Integer(x) = untag(key) else {
            return seed.deserialize(Deserializer(key, self.mode)).map(Some);
        };
        let key = i128::from(*x);
        match crate::ser::field_for_key_cursor(self.keys, &mut self.key_cursor, key) {
            Some(field) => seed
                .deserialize(de::value::StrDeserializer::new(field))
                .map(Some),
            None => {
                let mut buf = [0u8; 32];
                let placeholder = crate::ser::format_int_key(key, &mut buf);
                seed.deserialize(de::value::StrDeserializer::new(placeholder))
                    .map(Some)
            }
        }
    }
}

impl<'a, 'de, T: Iterator<Item = &'a (Value, Value)>, const KEYED: bool> de::MapAccess<'de>
    for ValueMapAccess<'a, T, KEYED>
{
    type Error = Error;

    #[inline]
    fn next_key_seed<K: de::DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        if self.pending.is_some() {
            return Err(de::Error::custom("expected map value"));
        }
        let Some((key, value)) = self.iter.next() else {
            return Ok(None);
        };
        self.pending = Some(value);
        if KEYED {
            self.next_keyed(key, seed)
        } else {
            seed.deserialize(Deserializer(key, self.mode)).map(Some)
        }
    }

    #[inline]
    fn next_value_seed<V: de::DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        let value = self
            .pending
            .take()
            .ok_or_else(|| <Error as de::Error>::custom("map value requested before key"))?;
        seed.deserialize(Deserializer(value, self.mode))
    }

    #[inline]
    fn next_entry_seed<K: de::DeserializeSeed<'de>, V: de::DeserializeSeed<'de>>(
        &mut self,
        kseed: K,
        vseed: V,
    ) -> Result<Option<(K::Value, V::Value)>, Self::Error> {
        if self.pending.is_some() {
            return Err(de::Error::custom("expected map value"));
        }
        if !self.keys.is_empty() {
            let Some(key) = self.next_key_seed(kseed)? else {
                return Ok(None);
            };
            let value = self.next_value_seed(vseed)?;
            return Ok(Some((key, value)));
        }
        match self.iter.next() {
            Some((k, v)) => Ok(Some((
                kseed.deserialize(Deserializer(k, self.mode))?,
                vseed.deserialize(Deserializer(v, self.mode))?,
            ))),
            None => Ok(None),
        }
    }

    #[inline]
    fn size_hint(&self) -> Option<usize> {
        match self.iter.size_hint() {
            (lower, Some(upper)) if lower == upper => Some(upper),
            _ => None,
        }
    }
}

// Unified enum access for both bare text unit variants (`payload: None`) and
// single-entry map variants (`payload: Some(value)`).
struct ValueEnum<'a> {
    key: &'a Value,
    payload: Option<&'a Value>,
    marker: Option<crate::ser::StructMarker<'static>>,
    mode: IdentifierMode,
}

impl<'a, 'de> de::EnumAccess<'de> for ValueEnum<'a> {
    type Error = Error;
    type Variant = Self;

    #[inline]
    fn variant_seed<V: de::DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), Self::Error> {
        let key = seed.deserialize(Deserializer(self.key, self.mode))?;
        Ok((key, self))
    }
}

impl<'de> de::VariantAccess<'de> for ValueEnum<'_> {
    type Error = Error;

    #[inline]
    fn unit_variant(self) -> Result<(), Self::Error> {
        let Some(value) = self.payload else {
            return Ok(());
        };
        match untag(value) {
            Value::Null | Value::Simple(crate::Simple::NULL | crate::Simple::UNDEFINED) => Ok(()),
            value => Err(de::Error::invalid_type(value.into(), &"unit")),
        }
    }

    #[inline]
    fn newtype_variant_seed<U: de::DeserializeSeed<'de>>(
        self,
        seed: U,
    ) -> Result<U::Value, Self::Error> {
        let Some(value) = self.payload else {
            return Err(de::Error::invalid_type(
                de::Unexpected::UnitVariant,
                &"newtype variant",
            ));
        };
        seed.deserialize(Deserializer(value, self.mode))
    }

    #[inline]
    fn tuple_variant<V: de::Visitor<'de>>(
        self,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let Some(value) = self.payload else {
            return Err(de::Error::invalid_type(
                de::Unexpected::UnitVariant,
                &"tuple variant",
            ));
        };
        Deserializer(value, self.mode).deserialize_seq(visitor)
    }

    #[inline]
    fn struct_variant<V: de::Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let Some(value) = self.payload else {
            return Err(de::Error::invalid_type(
                de::Unexpected::UnitVariant,
                &"struct variant",
            ));
        };
        let value = untag(value);
        let shape = self
            .marker
            .as_ref()
            .map_or(StructShape::Map, |marker| marker.shape);
        match (shape, value) {
            (StructShape::Map, Value::Map(x)) => visit_map(
                x,
                self.marker.as_ref().map_or("", |marker| marker.keys),
                self.mode,
                visitor,
            ),
            (StructShape::Map, _) => Err(de::Error::invalid_type(value.into(), &"map")),
            (StructShape::Array, Value::Array(x)) => visit_seq(x, self.mode, visitor),
            (StructShape::Array, _) => Err(de::Error::invalid_type(value.into(), &"array")),
        }
    }
}

impl Value {
    /// Deserializes this `Value` into any `T: Deserialize`.
    ///
    /// Tags are preserved for `cbor2::tag` wrappers and skipped in typed
    /// positions where this crate's streaming deserializer also skips them.
    /// Integer map keys and struct tags use the same `#[derive(Cbor)]`
    /// marker protocol as byte-level decoding.
    ///
    /// ```rust
    /// use serde::Deserialize;
    ///
    /// #[derive(Debug, PartialEq, Deserialize)]
    /// struct Event {
    ///     level: String,
    ///     count: u64,
    /// }
    ///
    /// let value = cbor2::cbor!({ "level": "info", "count": 2 }).unwrap();
    /// let event: Event = value.deserialized().unwrap();
    /// assert_eq!(event, Event { level: "info".into(), count: 2 });
    /// ```
    #[inline]
    pub fn deserialized<'de, T: de::Deserialize<'de>>(&self) -> Result<T, Error> {
        T::deserialize(Deserializer::new(self))
    }

    #[doc(hidden)]
    #[inline]
    pub(crate) fn __cbor2_deserialized_with_integer_identifiers<'de, T: de::Deserialize<'de>>(
        &self,
    ) -> Result<T, Error> {
        T::deserialize(Deserializer::preserve_integer_identifiers(self))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The generic map access reports an exact size hint only when the
    // underlying iterator provides one.
    #[test]
    fn size_hint_follows_the_iterator() {
        let pairs = [(Value::Null, Value::Null), (Value::Null, Value::Null)];

        let exact = ValueMapAccess::<_, false> {
            iter: pairs.iter(),
            pending: None,
            keys: "",
            key_cursor: crate::ser::KeyCursor::default(),
            mode: IdentifierMode::Placeholder,
        };
        assert_eq!(de::MapAccess::size_hint(&exact), Some(2));

        // A filtered iterator no longer knows its exact length.
        let inexact = ValueMapAccess::<_, false> {
            iter: pairs.iter().filter(|_| true),
            pending: None,
            keys: "",
            key_cursor: crate::ser::KeyCursor::default(),
            mode: IdentifierMode::Placeholder,
        };
        assert_eq!(de::MapAccess::size_hint(&inexact), None);
    }
}
