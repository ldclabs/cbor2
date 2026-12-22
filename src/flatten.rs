//! Binary view of a flattened struct, plus discriminator stripping for
//! human-readable formats. Declared fields use their original deserializer;
//! binary decoding buffers only the extension entries so each flattened field
//! can read them with its own type, including CBOR tags, simple values and raw items.

use alloc::{borrow::Cow, string::String, vec::Vec};
use serde::{
    de::{self, DeserializeSeed, IntoDeserializer, MapAccess, Visitor},
    ser, Deserialize, Serialize,
};

use crate::core::Header;
use crate::de::{SliceSource, Source};
use crate::raw::RawSlice;

type Keys = &'static [(&'static str, i128)];
type Names = &'static [&'static str];
pub(crate) const RAW_ITEM: &str = "@@CBOR_FLATTEN_ITEM@@";

#[inline]
fn registered(keys: Keys, n: i128) -> Option<&'static str> {
    keys.iter()
        .find_map(|&(name, key)| (n == key).then_some(name))
}

#[doc(hidden)]
pub fn serialize<S: ser::Serializer, const N: usize>(
    serializer: S,
    tag: Option<u64>,
    keys: Keys,
    names: Names,
    encode: impl FnOnce(&mut Vec<u8>) -> Result<[(bool, usize); N], crate::ser::Error>,
) -> Result<S::Ok, S::Error> {
    // Leave room for the definite map header. Coalesce the already-encoded
    // map bodies in declaration order without decoding their values.
    const MAX_HEADER: usize = 9;
    let mut bytes = alloc::vec![0; MAX_HEADER];
    let groups = encode(&mut bytes).map_err(ser::Error::custom)?;
    let mut start = MAX_HEADER;
    let mut write = MAX_HEADER;
    let mut count = 0;
    for (is_extension, end) in groups {
        let group = bytes
            .get(start..end)
            .ok_or_else(|| ser::Error::custom("invalid flattened map boundary"))?;
        let mut source = SliceSource::new(group);
        let Header::Map(length) = source.pull_header().map_err(ser::Error::custom)? else {
            return Err(ser::Error::custom(
                "flattened fields must serialize as a map",
            ));
        };
        let body_offset = source.offset();
        count += match (is_extension, length) {
            (false, Some(n)) => n,
            _ => count_entries(
                &mut source,
                group,
                length,
                is_extension.then_some((keys, names)),
            )
            .map_err(ser::Error::custom)?,
        };
        let body = start + body_offset..end - usize::from(length.is_none());
        let len = body.len();
        bytes.copy_within(body, write);
        write += len;
        start = end;
    }
    let mut header = [0; MAX_HEADER];
    let mut slot = header.as_mut_slice();
    crate::core::Encoder::from(&mut slot)
        .map(Some(count))
        .map_err(ser::Error::custom)?;
    let start = slot.len();
    bytes[start..MAX_HEADER].copy_from_slice(&header[..MAX_HEADER - start]);
    let map = RawSlice(&bytes[start..write]);
    match tag {
        Some(tag) => crate::tag::RequireAny(tag, map).serialize(serializer),
        None => map.serialize(serializer),
    }
}

// Count extension entries directly on the encoded bytes and check their labels
// against declared fields without spinning up a full serde deserializer.
fn count_entries(
    source: &mut SliceSource<'_>,
    group: &[u8],
    length: Option<usize>,
    declared: Option<(Keys, Names)>,
) -> Result<usize, crate::de::Error> {
    let mut count = 0usize;
    let mut remaining = length;
    loop {
        if remaining == Some(0) {
            break;
        }
        let key_start = source.offset();
        if remaining.is_none() && group.get(key_start) == Some(&0xff) {
            let _ = source.pull_header()?;
            break;
        }
        crate::de::skip_slice_item(source)?;
        if let Some((keys, names)) = declared {
            if let Some(name) = field_name(&group[key_start..source.offset()], keys, names, None)? {
                return Err(crate::de::Error::semantic(
                    None,
                    alloc::format!("flattened key conflicts with declared field `{name}`"),
                ));
            }
        }
        crate::de::skip_slice_item(source)?;
        count += 1;
        if let Some(n) = &mut remaining {
            *n -= 1;
        }
    }
    Ok(count)
}

// Return an existing static serde field name or alias, without allocating
// for definite text and integer labels.
fn field_name(
    bytes: &[u8],
    keys: Keys,
    names: Names,
    discriminator: Option<&'static str>,
) -> Result<Option<&'static str>, crate::de::Error> {
    let named = |bytes: &[u8]| {
        discriminator
            .into_iter()
            .chain(names.iter().copied())
            .find(|name| name.as_bytes() == bytes)
    };
    // These are complete, validated items. Short labels need no second decoder.
    match bytes[0] {
        n @ 0..=23 => return Ok(registered(keys, i128::from(n))),
        n @ 0x20..=0x37 => return Ok(registered(keys, -1 - i128::from(n - 0x20))),
        0x40..=0x57 | 0x60..=0x77 => return Ok(named(&bytes[1..])),
        _ => {}
    }
    let mut source = SliceSource::new(bytes);
    let mut header = source.pull_header()?;
    let tagged = matches!(header, Header::Tag(_));
    while let Header::Tag(_) = header {
        header = source.pull_header()?;
    }
    let mut chunks = Vec::new();
    let text = match header {
        Header::Positive(n) => return Ok(registered(keys, i128::from(n))),
        Header::Negative(n) => return Ok(registered(keys, -1 - i128::from(n))),
        // Only registered integer labels are transparent through tags. Pass
        // every other tagged key, including tagged text, to the extension map.
        _ if tagged => return Ok(None),
        Header::Text(Some(n)) | Header::Bytes(Some(n)) => source.take_slice(n)?,
        Header::Text(None) => {
            let text = crate::from_slice::<String>(bytes)?;
            return Ok(named(text.as_bytes()));
        }
        Header::Bytes(None) => {
            source.bytes_body(None, &mut chunks)?;
            &chunks
        }
        _ => return Ok(None),
    };
    Ok(named(text))
}

struct Item<'de>(Cow<'de, [u8]>);
impl<'de> Deserialize<'de> for Item<'de> {
    fn deserialize<D: de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Capture;
        impl<'de> Visitor<'de> for Capture {
            type Value = Item<'de>;
            fn expecting(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
                f.write_str("a raw CBOR item")
            }
            fn visit_borrowed_bytes<E: de::Error>(self, v: &'de [u8]) -> Result<Self::Value, E> {
                Ok(Item(Cow::Borrowed(v)))
            }
            fn visit_byte_buf<E: de::Error>(self, v: Vec<u8>) -> Result<Self::Value, E> {
                Ok(Item(Cow::Owned(v)))
            }
        }
        d.deserialize_newtype_struct(RAW_ITEM, Capture)
    }
}
impl<'de> Item<'de> {
    fn read<T: DeserializeSeed<'de>>(&self, seed: T) -> Result<T::Value, crate::de::Error> {
        match &self.0 {
            Cow::Borrowed(bytes) => {
                seed.deserialize(&mut crate::de::Deserializer::from_slice(bytes))
            }
            Cow::Owned(bytes) => {
                seed.deserialize(&mut crate::de::Deserializer::from_reader(bytes.as_slice()))
            }
        }
    }
}

#[doc(hidden)]
pub fn deserializer<'de, D: de::Deserializer<'de>>(
    parent: D,
    keys: Keys,
    extensions: Names,
    deny_unknown: bool,
    discriminator: Option<&'static str>,
) -> impl de::Deserializer<'de, Error = D::Error> {
    Fields {
        inner: parent,
        schema: Schema {
            keys,
            extensions,
            declared: &[],
            discriminator,
            deny_unknown,
        },
    }
}

struct Schema {
    keys: Keys,
    extensions: Names,
    declared: Names,
    discriminator: Option<&'static str>,
    deny_unknown: bool,
}
struct Fields<T> {
    inner: T,
    schema: Schema,
}
impl<'de, D: de::Deserializer<'de>> de::Deserializer<'de> for Fields<D> {
    type Error = D::Error;
    fn deserialize_struct<V: Visitor<'de>>(
        mut self,
        _name: &'static str,
        fields: Names,
        visitor: V,
    ) -> Result<V::Value, D::Error> {
        // Serde includes every accepted field alias in this list.
        self.schema.declared = fields;
        self.inner.deserialize_map(Fields {
            inner: visitor,
            schema: self.schema,
        })
    }
    fn deserialize_any<V: Visitor<'de>>(self, _: V) -> Result<V::Value, D::Error> {
        Err(de::Error::custom("expected a flattened struct"))
    }
    fn is_human_readable(&self) -> bool {
        false
    }
    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct
        map enum identifier ignored_any
    }
}

impl<'de, V: Visitor<'de>> Visitor<'de> for Fields<V> {
    type Value = V::Value;
    fn expecting(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        self.inner.expecting(f)
    }
    fn visit_map<A: MapAccess<'de>>(self, parent: A) -> Result<V::Value, A::Error> {
        let mut access = FieldsAccess {
            parent: Some(parent),
            groups: self.schema.extensions.iter(),
            schema: &self.schema,
            seen_tag: false,
            entries: Vec::new(),
        };
        let value = self.inner.visit_map(&mut access)?;
        if self.schema.deny_unknown && access.entries.iter().any(|entry| !entry.consumed) {
            return Err(de::Error::custom("unknown field in flattened map"));
        }
        Ok(value)
    }
}

struct Pair<'de> {
    key: Item<'de>,
    value: Item<'de>,
    claimed: bool,
    consumed: bool,
}
struct FieldsAccess<'a, 'de, A> {
    parent: Option<A>,
    schema: &'a Schema,
    seen_tag: bool,
    groups: core::slice::Iter<'static, &'static str>,
    entries: Vec<Pair<'de>>,
}
impl<'de, A: MapAccess<'de>> MapAccess<'de> for FieldsAccess<'_, 'de, A> {
    type Error = A::Error;
    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, A::Error> {
        if let Some(parent) = &mut self.parent {
            while let Some(key) = parent.next_key::<Item<'de>>()? {
                let name = field_name(
                    &key.0,
                    self.schema.keys,
                    self.schema.declared,
                    self.schema.discriminator,
                )
                .map_err(de::Error::custom)?;
                if let Some(tag) = self.schema.discriminator {
                    if name == Some(tag) {
                        if self.seen_tag {
                            return Err(de::Error::duplicate_field(tag));
                        }
                        self.seen_tag = true;
                        parent.next_value::<de::IgnoredAny>()?;
                        continue;
                    }
                }
                if let Some(name) = name.filter(|name| !self.schema.extensions.contains(name)) {
                    return seed.deserialize(name.into_deserializer()).map(Some);
                }
                self.entries.push(Pair {
                    key,
                    value: parent.next_value()?,
                    claimed: false,
                    consumed: false,
                });
            }
            self.parent = None;
        }
        match self.groups.next() {
            Some(&name) => seed.deserialize(name.into_deserializer()).map(Some),
            None => Ok(None),
        }
    }
    fn next_value_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<T::Value, A::Error> {
        match &mut self.parent {
            Some(parent) => parent.next_value_seed(seed),
            None => seed
                .deserialize(Extensions(&mut self.entries))
                .map_err(de::Error::custom),
        }
    }
}

// Flattened structs claim their recognized keys. Maps see all entries still
// available at that point, just as they do in serde's flatten deserializer.
struct Extensions<'a, 'de>(&'a mut [Pair<'de>]);
impl<'de> de::Deserializer<'de> for Extensions<'_, 'de> {
    type Error = crate::de::Error;
    fn is_human_readable(&self) -> bool {
        false
    }
    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_map(ExtensionMap {
            iter: self.0.iter_mut(),
            fields: None,
            value: None,
        })
    }
    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        fields: Names,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        visitor.visit_map(ExtensionMap {
            iter: self.0.iter_mut(),
            fields: Some(fields),
            value: None,
        })
    }
    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _: &'static str,
        names: Names,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        for entry in self.0 {
            if !entry.claimed && field_name(&entry.key.0, &[], names, None)?.is_some() {
                let map = ExtensionMap {
                    iter: core::slice::from_mut(entry).iter_mut(),
                    fields: Some(names),
                    value: None,
                };
                return visitor.visit_enum(de::value::MapAccessDeserializer::new(map));
            }
        }
        Err(de::Error::custom("missing flattened enum variant"))
    }
    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        visitor.visit_newtype_struct(self)
    }
    // Serde’s flatten-specific option visitor can return None if the inner
    // struct is missing required fields. It works with our raw entries too.
    // The method is private to serde; the latest-serde workflow watches it.
    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor
            .__private_visit_untagged_option(self)
            .map_err(|()| de::Error::custom("expected a flattened option"))
    }
    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_unit()
    }
    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        visitor.visit_unit()
    }
    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf seq tuple tuple_struct map identifier ignored_any
    }
}
struct ExtensionMap<'a, 'de> {
    iter: core::slice::IterMut<'a, Pair<'de>>,
    fields: Option<Names>,
    value: Option<&'a Item<'de>>,
}
impl<'de> MapAccess<'de> for ExtensionMap<'_, 'de> {
    type Error = crate::de::Error;
    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        for entry in self.iter.by_ref() {
            if entry.claimed {
                continue;
            }
            if let Some(names) = self.fields {
                if field_name(&entry.key.0, &[], names, None)?.is_none() {
                    continue;
                }
                entry.claimed = true;
            }
            entry.consumed = true;
            self.value = Some(&entry.value);
            return entry.key.read(seed).map(Some);
        }
        Ok(None)
    }
    fn next_value_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<T::Value, Self::Error> {
        self.value
            .take()
            .ok_or_else(|| Self::Error::semantic(None, "missing flattened value"))?
            .read(seed)
    }
}

// Strips a struct-level `#[serde(tag = "...")]` discriminator when decoding
// flattened structs from human-readable formats (e.g. JSON), matching CBOR.
#[doc(hidden)]
pub fn strip_tag_deserializer<'de, D: de::Deserializer<'de>>(
    parent: D,
    tag: &'static str,
) -> impl de::Deserializer<'de, Error = D::Error> {
    StripTag { inner: parent, tag }
}

struct StripTag<T> {
    inner: T,
    tag: &'static str,
}

impl<'de, D: de::Deserializer<'de>> de::Deserializer<'de> for StripTag<D> {
    type Error = D::Error;
    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, D::Error> {
        self.inner.deserialize_any(StripTag {
            inner: visitor,
            tag: self.tag,
        })
    }
    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, D::Error> {
        self.inner.deserialize_map(StripTag {
            inner: visitor,
            tag: self.tag,
        })
    }
    fn is_human_readable(&self) -> bool {
        self.inner.is_human_readable()
    }
    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct
        struct enum identifier ignored_any
    }
}

impl<'de, V: Visitor<'de>> Visitor<'de> for StripTag<V> {
    type Value = V::Value;
    fn expecting(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        self.inner.expecting(f)
    }
    fn visit_map<A: MapAccess<'de>>(self, parent: A) -> Result<V::Value, A::Error> {
        self.inner.visit_map(StripTagMap {
            parent,
            tag: self.tag,
            seen_tag: false,
        })
    }
}

struct StripTagMap<A> {
    parent: A,
    tag: &'static str,
    seen_tag: bool,
}

impl<'de, A: MapAccess<'de>> MapAccess<'de> for StripTagMap<A> {
    type Error = A::Error;
    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, A::Error> {
        let mut seed = Some(seed);
        loop {
            let current = seed.take().expect("seed present on each probe");
            let mut matched = false;
            let key = self.parent.next_key_seed(TagProbeSeed {
                seed: &mut seed,
                current,
                tag: self.tag,
                matched: &mut matched,
            })?;
            match key {
                None => return Ok(None),
                Some(Some(value)) => return Ok(Some(value)),
                Some(None) => {
                    debug_assert!(matched);
                    if self.seen_tag {
                        return Err(de::Error::duplicate_field(self.tag));
                    }
                    self.seen_tag = true;
                    self.parent.next_value::<de::IgnoredAny>()?;
                }
            }
        }
    }
    fn next_value_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<T::Value, A::Error> {
        self.parent.next_value_seed(seed)
    }
    fn size_hint(&self) -> Option<usize> {
        self.parent.size_hint()
    }
}

struct TagProbeSeed<'a, K> {
    seed: &'a mut Option<K>,
    current: K,
    tag: &'static str,
    matched: &'a mut bool,
}

impl<'de, K: DeserializeSeed<'de>> DeserializeSeed<'de> for TagProbeSeed<'_, K> {
    type Value = Option<K::Value>;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

macro_rules! forward_key_scalar {
    ($($visit:ident($ty:ty)),* $(,)?) => {$(
        fn $visit<E: de::Error>(self, v: $ty) -> Result<Self::Value, E> {
            self.current.deserialize(v.into_deserializer()).map(Some)
        }
    )*};
}

impl<'de, K: DeserializeSeed<'de>> Visitor<'de> for TagProbeSeed<'_, K> {
    type Value = Option<K::Value>;
    fn expecting(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        f.write_str("a map key")
    }
    fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
        if v == self.tag {
            *self.matched = true;
            *self.seed = Some(self.current);
            return Ok(None);
        }
        self.current
            .deserialize(de::value::BorrowedStrDeserializer::new(v))
            .map(Some)
    }
    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        if v == self.tag {
            *self.matched = true;
            *self.seed = Some(self.current);
            return Ok(None);
        }
        self.current
            .deserialize(de::value::StrDeserializer::new(v))
            .map(Some)
    }
    fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
        if v == self.tag {
            *self.matched = true;
            *self.seed = Some(self.current);
            return Ok(None);
        }
        self.current
            .deserialize(de::value::StringDeserializer::new(v))
            .map(Some)
    }
    fn visit_borrowed_bytes<E: de::Error>(self, v: &'de [u8]) -> Result<Self::Value, E> {
        if v == self.tag.as_bytes() {
            *self.matched = true;
            *self.seed = Some(self.current);
            return Ok(None);
        }
        self.current
            .deserialize(de::value::BorrowedBytesDeserializer::new(v))
            .map(Some)
    }
    fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<Self::Value, E> {
        if v == self.tag.as_bytes() {
            *self.matched = true;
            *self.seed = Some(self.current);
            return Ok(None);
        }
        self.current
            .deserialize(de::value::BytesDeserializer::new(v))
            .map(Some)
    }
    forward_key_scalar! {
        visit_bool(bool), visit_char(char),
        visit_i8(i8), visit_i16(i16), visit_i32(i32), visit_i64(i64), visit_i128(i128),
        visit_u8(u8), visit_u16(u16), visit_u32(u32), visit_u64(u64), visit_u128(u128),
        visit_f32(f32), visit_f64(f64),
    }
    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        self.current.deserialize(().into_deserializer()).map(Some)
    }
    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        self.visit_unit()
    }
    fn visit_seq<A: de::SeqAccess<'de>>(self, access: A) -> Result<Self::Value, A::Error> {
        self.current
            .deserialize(de::value::SeqAccessDeserializer::new(access))
            .map(Some)
    }
    fn visit_map<A: MapAccess<'de>>(self, access: A) -> Result<Self::Value, A::Error> {
        self.current
            .deserialize(de::value::MapAccessDeserializer::new(access))
            .map(Some)
    }
}
