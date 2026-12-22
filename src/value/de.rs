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

        // Match the borrowed name: a String here would cost one allocation
        // per tag and simple value.
        struct IsSimple;

        impl<'de> de::DeserializeSeed<'de> for IsSimple {
            type Value = bool;

            #[inline]
            fn deserialize<D: de::Deserializer<'de>>(self, name: D) -> Result<bool, D::Error> {
                name.deserialize_str(self)
            }
        }

        impl de::Visitor<'_> for IsSimple {
            type Value = bool;

            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a CBOR tag or simple value")
            }

            #[inline]
            fn visit_str<E: de::Error>(self, name: &str) -> Result<bool, E> {
                match name {
                    crate::tag::TAGGED => Ok(false),
                    crate::simple::VALUE => Ok(true),
                    _ => Err(E::custom("expected tag or simple value")),
                }
            }

            // Like serde's String visitor, accept UTF-8 names supplied as bytes.
            fn visit_bytes<E: de::Error>(self, name: &[u8]) -> Result<bool, E> {
                let name = core::str::from_utf8(name)
                    .map_err(|_| E::invalid_value(de::Unexpected::Bytes(name), &self))?;
                self.visit_str(name)
            }
        }

        let (is_simple, data) = acc.variant_seed(IsSimple)?;
        if is_simple {
            let value = data.newtype_variant::<u8>()?;
            let simple = crate::Simple::new(value)
                .ok_or_else(|| de::Error::custom("invalid CBOR simple value"))?;
            return Ok(Value::Simple(simple));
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

#[derive(Clone, Copy)]
struct CopyOnly;

#[derive(Clone, Copy)]
struct ZeroCopy;

trait RefMode<'v, 'de>: Copy {
    fn visit_str<V: de::Visitor<'de>>(s: &'v str, visitor: V) -> Result<V::Value, Error>;
    fn visit_bytes<V: de::Visitor<'de>>(b: &'v [u8], visitor: V) -> Result<V::Value, Error>;
}

impl<'v, 'de> RefMode<'v, 'de> for CopyOnly {
    #[inline]
    fn visit_str<V: de::Visitor<'de>>(s: &'v str, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_str(s)
    }
    #[inline]
    fn visit_bytes<V: de::Visitor<'de>>(b: &'v [u8], visitor: V) -> Result<V::Value, Error> {
        visitor.visit_bytes(b)
    }
}

impl<'de> RefMode<'de, 'de> for ZeroCopy {
    #[inline]
    fn visit_str<V: de::Visitor<'de>>(s: &'de str, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_borrowed_str(s)
    }
    #[inline]
    fn visit_bytes<V: de::Visitor<'de>>(b: &'de [u8], visitor: V) -> Result<V::Value, Error> {
        visitor.visit_borrowed_bytes(b)
    }
}

struct Deserializer<T, M>(T, core::marker::PhantomData<M>);

impl<T, M> Deserializer<T, M> {
    #[inline]
    fn new(value: T) -> Self {
        Self(value, core::marker::PhantomData)
    }

    #[inline]
    fn nested<U>(&self, value: U) -> Deserializer<U, M> {
        Deserializer(value, core::marker::PhantomData)
    }
}

impl<M> Deserializer<&Value, M> {
    fn integer<N>(&self, kind: &'static str) -> Result<N, Error>
    where
        N: TryFrom<u128> + TryFrom<i128>,
    {
        fn raw(value: &Value) -> Result<u128, Error> {
            let Value::Bytes(bytes) = value else {
                return Err(de::Error::invalid_type(value.into(), &"bytes"));
            };
            if bytes.len() > crate::de::PRIMITIVE_BIGNUM_BYTE_LIMIT {
                return Err(de::Error::custom("bigint too large"));
            }
            crate::de::big_to_u128(bytes).ok_or_else(|| de::Error::custom("bigint too large"))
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

impl<'v, 'de, M: RefMode<'v, 'de>> de::Deserializer<'de> for Deserializer<&'v Value, M> {
    type Error = Error;

    #[inline]
    fn deserialize_any<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.0 {
            Value::Bytes(x) => M::visit_bytes(x, visitor),
            Value::Text(x) => M::visit_str(x, visitor),
            Value::Array(x) => visit_seq::<M, _>(x, visitor),
            Value::Map(x) => visit_map::<M, _>(x, "", visitor),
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
            if let Some(c) = crate::de::single_char(x) {
                return visitor.visit_char(c);
            }
        }
        Err(de::Error::invalid_type(value.into(), &"char"))
    }

    fn deserialize_str<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match untag(self.0) {
            Value::Text(x) => M::visit_str(x, visitor),
            value => Err(de::Error::invalid_type(value.into(), &"str")),
        }
    }

    fn deserialize_string<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_str(visitor)
    }

    fn deserialize_bytes<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match untag(self.0) {
            Value::Bytes(x) => M::visit_bytes(x, visitor),
            Value::Array(x) => visit_seq::<M, _>(x, visitor),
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
            Value::Array(x) => visit_seq::<M, _>(x, visitor),
            Value::Bytes(x) => crate::de::visit_byte_seq(x, visitor).map_err(de::Error::custom),
            value => Err(de::Error::invalid_type(value.into(), &"array")),
        }
    }

    fn deserialize_map<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match untag(self.0) {
            Value::Map(x) => visit_map::<M, _>(x, "", visitor),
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
            (StructShape::Map, Value::Map(x)) => visit_map::<M, _>(x, marker.keys, visitor),
            (StructShape::Map, _) => Err(de::Error::invalid_type(value.into(), &"map")),
            (StructShape::Array, Value::Array(x)) => visit_seq::<M, _>(x, visitor),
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
            Value::Text(x) => M::visit_str(x, visitor),
            Value::Bytes(x) => M::visit_bytes(x, visitor),
            // Integer keys match struct fields through the key table of a
            // marked struct (handled in `ValueMapAccess`). In normal
            // identifier positions they take a placeholder form that matches
            // no field, so they are simply unknown.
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
            x => visitor.visit_some(self.nested(x)),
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
        // Preferred encoding does not enforce RawValue's nesting limit.
        // Let its visitor validate the bytes, just like RawValue::try_from.
        if matches!(name, crate::raw::NAME | crate::flatten::RAW_ITEM) {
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
            Value::Map(x) if x.len() == 1 => visitor.visit_enum(ValueEnum::<M> {
                key: &x[0].0,
                payload: Some(&x[0].1),
                marker: crate::ser::parse_struct_marker(name),
                _mode: core::marker::PhantomData,
            }),
            x @ Value::Text(..) => visitor.visit_enum(ValueEnum::<M> {
                key: x,
                payload: None,
                marker: None,
                _mode: core::marker::PhantomData,
            }),
            value => Err(de::Error::invalid_type(value.into(), &"map")),
        }
    }

    #[inline]
    fn is_human_readable(&self) -> bool {
        false
    }
}

fn visit_seq<'v, 'de, M: RefMode<'v, 'de>, V: de::Visitor<'de>>(
    items: &'v [Value],
    visitor: V,
) -> Result<V::Value, Error> {
    let mut access = Deserializer::<_, M>::new(items.iter());
    let value = visitor.visit_seq(&mut access)?;
    if access.0.next().is_some() {
        return Err(de::Error::custom("unconsumed array elements"));
    }
    Ok(value)
}

#[inline]
fn visit_map<'v, 'de, M: RefMode<'v, 'de>, V: de::Visitor<'de>>(
    items: &'v [(Value, Value)],
    keys: &'static str,
    visitor: V,
) -> Result<V::Value, Error> {
    if keys.is_empty() {
        visit_map_with::<false, M, _>(items, "", visitor)
    } else {
        visit_map_with::<true, M, _>(items, keys, visitor)
    }
}

#[inline]
fn visit_map_with<'v, 'de, const KEYED: bool, M: RefMode<'v, 'de>, V: de::Visitor<'de>>(
    items: &'v [(Value, Value)],
    keys: &'static str,
    visitor: V,
) -> Result<V::Value, Error> {
    let mut access = ValueMapAccess::<_, M, KEYED> {
        iter: items.iter(),
        pending: None,
        keys,
        key_cursor: crate::ser::KeyCursor::default(),
        _mode: core::marker::PhantomData,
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

impl<'v, 'de, T: Iterator<Item = &'v Value>, M: RefMode<'v, 'de>> de::SeqAccess<'de>
    for Deserializer<T, M>
{
    type Error = Error;

    #[inline]
    fn next_element_seed<U: de::DeserializeSeed<'de>>(
        &mut self,
        seed: U,
    ) -> Result<Option<U::Value>, Self::Error> {
        match self.0.next() {
            None => Ok(None),
            Some(v) => seed.deserialize(Deserializer::<_, M>::new(v)).map(Some),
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

struct ValueMapAccess<'a, T, M, const KEYED: bool = false> {
    iter: T,
    pending: Option<&'a Value>,
    keys: &'static str,
    key_cursor: crate::ser::KeyCursor,
    _mode: core::marker::PhantomData<M>,
}

impl<'v, T, M, const KEYED: bool> ValueMapAccess<'v, T, M, KEYED> {
    fn next_keyed<'de, K: de::DeserializeSeed<'de>>(
        &mut self,
        key: &'v Value,
        seed: K,
    ) -> Result<Option<K::Value>, Error>
    where
        M: RefMode<'v, 'de>,
    {
        let Value::Integer(x) = untag(key) else {
            return seed.deserialize(Deserializer::<_, M>::new(key)).map(Some);
        };
        crate::de::integer_field(seed, self.keys, &mut self.key_cursor, i128::from(*x))
    }
}

impl<'v, 'de, T: Iterator<Item = &'v (Value, Value)>, M: RefMode<'v, 'de>, const KEYED: bool>
    de::MapAccess<'de> for ValueMapAccess<'v, T, M, KEYED>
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
            seed.deserialize(Deserializer::<_, M>::new(key)).map(Some)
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
        seed.deserialize(Deserializer::<_, M>::new(value))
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
                kseed.deserialize(Deserializer::<_, M>::new(k))?,
                vseed.deserialize(Deserializer::<_, M>::new(v))?,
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
struct ValueEnum<'a, M> {
    key: &'a Value,
    payload: Option<&'a Value>,
    marker: Option<crate::ser::StructMarker<'static>>,
    _mode: core::marker::PhantomData<M>,
}

impl<'v, 'de, M: RefMode<'v, 'de>> de::EnumAccess<'de> for ValueEnum<'v, M> {
    type Error = Error;
    type Variant = Self;

    #[inline]
    fn variant_seed<V: de::DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), Self::Error> {
        let key = seed.deserialize(Deserializer::<_, M>::new(self.key))?;
        Ok((key, self))
    }
}

impl<'v, 'de, M: RefMode<'v, 'de>> de::VariantAccess<'de> for ValueEnum<'v, M> {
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
        seed.deserialize(Deserializer::<_, M>::new(value))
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
        Deserializer::<_, M>::new(value).deserialize_seq(visitor)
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
            (StructShape::Map, Value::Map(x)) => visit_map::<M, _>(
                x,
                self.marker.as_ref().map_or("", |marker| marker.keys),
                visitor,
            ),
            (StructShape::Map, _) => Err(de::Error::invalid_type(value.into(), &"map")),
            (StructShape::Array, Value::Array(x)) => visit_seq::<M, _>(x, visitor),
            (StructShape::Array, _) => Err(de::Error::invalid_type(value.into(), &"array")),
        }
    }
}

macro_rules! delegate_value_de {
    ($($method:ident($($arg:ident: $ty:ty),*)),+ $(,)?) => {$(
        #[inline]
        fn $method<V: de::Visitor<'de>>(self, $($arg: $ty,)* visitor: V) -> Result<V::Value, Self::Error> {
            Deserializer::<_, ZeroCopy>::new(self).$method($($arg,)* visitor)
        }
    )+};
}

/// Deserializes directly from a borrowed [`Value`], allowing definite text and
/// byte-string values to be borrowed with lifetime `'de` without copying.
impl<'de> de::Deserializer<'de> for &'de Value {
    type Error = Error;

    delegate_value_de! {
        deserialize_any(),
        deserialize_bool(),
        deserialize_i8(), deserialize_i16(), deserialize_i32(), deserialize_i64(), deserialize_i128(),
        deserialize_u8(), deserialize_u16(), deserialize_u32(), deserialize_u64(), deserialize_u128(),
        deserialize_f32(), deserialize_f64(),
        deserialize_char(), deserialize_str(), deserialize_string(),
        deserialize_bytes(), deserialize_byte_buf(),
        deserialize_option(), deserialize_unit(),
        deserialize_unit_struct(name: &'static str),
        deserialize_newtype_struct(name: &'static str),
        deserialize_seq(),
        deserialize_tuple(len: usize),
        deserialize_tuple_struct(name: &'static str, len: usize),
        deserialize_map(),
        deserialize_struct(name: &'static str, fields: &'static [&'static str]),
        deserialize_enum(name: &'static str, variants: &'static [&'static str]),
        deserialize_identifier(),
        deserialize_ignored_any(),
    }

    #[inline]
    fn is_human_readable(&self) -> bool {
        false
    }
}

impl<'de> de::IntoDeserializer<'de, Error> for &'de Value {
    type Deserializer = &'de Value;

    #[inline]
    fn into_deserializer(self) -> Self::Deserializer {
        self
    }
}

impl Value {
    /// Deserializes this `Value` into any `T: Deserialize`.
    ///
    /// Tags are preserved for `cbor2::tag` wrappers and skipped in typed
    /// positions where this crate's streaming deserializer also skips them.
    /// Integer map keys and struct tags use the same `#[derive(Cbor)]`
    /// marker protocol as byte-level decoding. To borrow `&str` or `&[u8]`
    /// directly from a `Value`, pass `&value` as a [`serde::Deserializer`].
    /// The `Cbor` derive buffers flattened extension entries as owned CBOR
    /// when reading from a `Value`. Use [`crate::from_slice`] to borrow
    /// from those entries.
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
    ///
    /// let borrowed = cbor2::cbor!(["info", 2]).unwrap();
    /// let pair: (&str, u64) = serde::Deserialize::deserialize(&borrowed).unwrap();
    /// assert_eq!(pair, ("info", 2));
    /// ```
    #[inline]
    pub fn deserialized<'de, T: de::Deserialize<'de>>(&self) -> Result<T, Error> {
        T::deserialize(Deserializer::<_, CopyOnly>::new(self))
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

        let exact = ValueMapAccess::<_, CopyOnly, false> {
            iter: pairs.iter(),
            pending: None,
            keys: "",
            key_cursor: crate::ser::KeyCursor::default(),
            _mode: core::marker::PhantomData,
        };
        assert_eq!(de::MapAccess::size_hint(&exact), Some(2));

        // A filtered iterator no longer knows its exact length.
        let inexact = ValueMapAccess::<_, CopyOnly, false> {
            iter: pairs.iter().filter(|_| true),
            pending: None,
            keys: "",
            key_cursor: crate::ser::KeyCursor::default(),
            _mode: core::marker::PhantomData,
        };
        assert_eq!(de::MapAccess::size_hint(&inexact), None);
    }
}
