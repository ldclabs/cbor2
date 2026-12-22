#[cfg(feature = "cdn-parse")]
use cbor2::cdn_to_vec;
use cbor2::{from_slice, to_canonical_vec, Value};

#[cfg(feature = "cdn-parse")]
fn cdn(s: &str) -> Vec<u8> {
    cdn_to_vec(s).unwrap()
}

#[test]
fn tuple_rejects_unconsumed_array_elements() {
    let result = from_slice::<((u8,), u8)>(&[0x82, 0x82, 1, 2, 3]);
    assert!(
        result.is_err(),
        "extra inner item was read as outer value: {result:?}"
    );
}

#[test]
fn tuple_rejects_truncated_array() {
    let result = from_slice::<(u8,)>(&[0x82, 1]);
    assert!(result.is_err(), "truncated item was accepted: {result:?}");
}

#[test]
fn tuple_consumes_indefinite_break() {
    let result = from_slice::<((u8,), u8)>(&[0x82, 0x9f, 1, 0xff, 2]);
    assert!(result.is_ok(), "valid nested array failed: {result:?}");
    assert_eq!(result.unwrap(), ((1,), 2));
}

#[test]
fn value_tuple_rejects_unconsumed_elements() {
    let value = Value::Array(vec![1.into(), 2.into()]);
    let result = value.deserialized::<(u8,)>();
    assert!(result.is_err(), "extra data was ignored: {result:?}");
}

#[test]
fn reader_and_value_paths_enforce_container_completion() {
    type Record = ((u8,), u8);
    let valid = [0x82, 0x9f, 1, 0xff, 2];
    assert_eq!(
        cbor2::from_reader::<Record, _>(valid.as_slice()).unwrap(),
        ((1,), 2)
    );
    let valid: Value = from_slice(&valid).unwrap();
    assert_eq!(valid.deserialized::<Record>().unwrap(), ((1,), 2));
    let extra = [0x82, 0x82, 1, 2, 3];
    assert!(cbor2::from_reader::<Record, _>(extra.as_slice()).is_err());
    assert!(from_slice::<Value>(&extra)
        .unwrap()
        .deserialized::<Record>()
        .is_err());
    for bytes in [vec![0x42, 1, 2], vec![0x9f, 1, 2, 0xff], vec![0x82, 1]] {
        assert!(cbor2::from_reader::<(u8,), _>(bytes.as_slice()).is_err());
    }
}

#[test]
fn a_visitor_cannot_leave_a_map_value_unread() {
    struct KeyOnly;
    impl<'de> serde::Deserialize<'de> for KeyOnly {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct Visitor;
            impl<'de> serde::de::Visitor<'de> for Visitor {
                type Value = KeyOnly;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a map")
                }
                fn visit_map<A: serde::de::MapAccess<'de>>(
                    self,
                    mut map: A,
                ) -> Result<KeyOnly, A::Error> {
                    let _ = map.next_key::<u8>()?;
                    Ok(KeyOnly)
                }
            }
            deserializer.deserialize_map(Visitor)
        }
    }
    for bytes in [&[0xa1u8, 1, 2][..], &[0xbf, 1, 2, 0xff][..]] {
        assert!(from_slice::<KeyOnly>(bytes).is_err());
        assert!(cbor2::from_reader::<KeyOnly, _>(bytes).is_err());
        assert!(from_slice::<Value>(bytes)
            .unwrap()
            .deserialized::<KeyOnly>()
            .is_err());
    }
}

#[cfg(feature = "cdn-parse")]
mod cdn_regressions {
    use super::*;

    #[test]
    fn float_text_sequence_matches_string_shorthand() {
        assert_eq!(cdn("float<<\"3c00\">>"), cdn("float'3c00'"));
    }

    #[test]
    fn same_string_shorthand_is_implemented() {
        assert_eq!(cdn("same'abc'"), cdn("same<<\"abc\">>"));
    }

    #[test]
    fn same_distinguishes_null_from_undefined() {
        assert!(cdn_to_vec("same<<null, undefined>>").is_err());
    }

    #[test]
    fn same_ignores_map_order() {
        assert!(cdn_to_vec("same<<{1: 2, 3: 4}, {3: 4, 1: 2}>>").is_ok());
    }

    #[test]
    fn same_distinguishes_nan_payloads() {
        assert!(cdn_to_vec("same<<float'7e01', float'7e02'>>").is_err());
    }

    #[test]
    fn hex_float_scaling_does_not_underflow_early() {
        let result: f64 = from_slice(&cdn("0x10p-1075")).unwrap();
        assert_eq!(result.to_bits(), 8, "exact value is 2^-1071");
    }

    #[test]
    fn hex_float_scaling_does_not_overflow_early() {
        let literal = format!("0x1{}p-1080", "0".repeat(270));
        let result = cdn_to_vec(&literal);
        assert!(result.is_ok(), "exact value is 1: {result:?}");
        let value: f64 = from_slice(&result.unwrap()).unwrap();
        assert_eq!(value, 1.0);
    }

    #[test]
    fn hex_float_exponent_arithmetic_never_panics() {
        assert_eq!(cdn("0x1.0p-2147483648"), cdn("0.0"));
    }

    #[test]
    fn hex_float_rounds_once_with_sticky_bits() {
        let result: f64 = from_slice(&cdn("0x1.000000000000080001p0")).unwrap();
        assert_eq!(result.to_bits(), 0x3ff0_0000_0000_0001);
    }

    #[test]
    fn dt_fraction_matches_decimal_float() {
        assert_eq!(cdn("dt'1970-01-01T00:00:00.12Z'"), cdn("0.12"));
    }

    #[test]
    fn t1_validates_utf8_after_joining_fragments() {
        assert_eq!(cdn_to_vec("t1<<h'c3', h'a4'>>").ok(), Some(cdn("\"ä\"")));
    }

    #[test]
    fn carriage_returns_are_ignored_inside_tokens() {
        assert_eq!(cdn_to_vec("1\r2").ok(), Some(cdn("12")));
    }

    #[test]
    fn raw_string_rejects_unescaped_control_chars() {
        assert!(cdn_to_vec("`a\tb`").is_err());
    }

    #[test]
    fn ipv4_rejects_leading_zero_octets() {
        assert!(cdn_to_vec("ip'127.000.0.1'").is_err());
    }
}

#[test]
fn segmented_utf8_errors_keep_the_body_offset() {
    let invalid = [0x7f, 0x61, 0xff, 0xff];
    assert!(matches!(
        from_slice::<String>(&invalid),
        Err(cbor2::de::Error::Syntax(2))
    ));
    assert!(matches!(
        cbor2::from_reader::<String, _>(invalid.as_slice()),
        Err(cbor2::de::Error::Syntax(2))
    ));
    assert!(matches!(
        cbor2::validate_slice(&invalid),
        Err(cbor2::de::Error::Syntax(2))
    ));
}

#[cfg(feature = "cdn")]
#[test]
fn cri_accepts_numeric_registered_host() {
    assert!(cdn_to_vec("cri'https://123.456/'").is_ok());
}

#[test]
fn raw_canonical_preserves_undefined() {
    let raw = cbor2::RawValue::new(vec![0xf7]).unwrap();
    assert_eq!(to_canonical_vec(&raw).unwrap(), vec![0xf7]);
}

#[test]
fn raw_canonical_does_not_conflate_distinct_keys() {
    let raw = cbor2::RawValue::new(vec![0xa2, 0xf7, 1, 0xf6, 2]).unwrap();
    assert!(to_canonical_vec(&raw).is_ok());
}

#[test]
fn canonical_error_does_not_erase_map() {
    let mut value = Value::Map(vec![(1.into(), 2.into()), (1.into(), 3.into())]);
    let before = value.clone();
    assert!(value.canonicalize().is_err());
    assert_eq!(value, before);
}

#[test]
fn serializers_reject_incorrect_container_and_tag_lengths() {
    struct Bad(&'static str, usize, usize);
    impl serde::Serialize for Bad {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            use serde::ser::*;
            let Self(kind, len, actual) = *self;
            macro_rules! emit {
                ($container:expr, $method:ident($($arg:expr),*)) => {{
                    let mut container = $container?;
                    for _ in 0..actual {
                        container.$method($($arg),*)?;
                    }
                    container.end()
                }};
            }
            match kind {
                "seq" => emit!(serializer.serialize_seq(Some(len)), serialize_element(&1u8)),
                "tuple" => emit!(serializer.serialize_tuple(len), serialize_element(&1u8)),
                "tuple_struct" => emit!(
                    serializer.serialize_tuple_struct("T", len),
                    serialize_field(&1u8)
                ),
                "tuple_variant" => emit!(
                    serializer.serialize_tuple_variant("E", 0, "V", len),
                    serialize_field(&1u8)
                ),
                "map" => emit!(
                    serializer.serialize_map(Some(len)),
                    serialize_entry(&1u8, &2u8)
                ),
                "struct" => emit!(
                    serializer.serialize_struct("T", len),
                    serialize_field("k", &1u8)
                ),
                "struct_variant" => emit!(
                    serializer.serialize_struct_variant("E", 0, "V", len),
                    serialize_field("k", &1u8)
                ),
                "tag" => emit!(
                    serializer.serialize_tuple_variant("@@TAG@@", 1, "@@TAGGED@@", len),
                    serialize_field(&1u8)
                ),
                _ => unreachable!(),
            }
        }
    }
    let check = |v: Bad| {
        assert!(cbor2::to_vec(&v).is_err(), "{}", v.0);
        assert!(cbor2::to_writer(&v, &mut Vec::<u8>::new()).is_err());
        assert!(cbor2::to_slice(&v, &mut [0; 64]).is_err());
        assert!(cbor2::serialized_size(&v).is_err());
        assert!(Value::serialized(&v).is_err());
        let mut out = vec![42];
        assert!(cbor2::to_canonical_writer(&v, &mut out).is_err());
        assert_eq!(out, [42]);
    };
    for kind in [
        "seq",
        "tuple",
        "tuple_struct",
        "tuple_variant",
        "map",
        "struct",
        "struct_variant",
    ] {
        for declared in [0, 2] {
            check(Bad(kind, declared, 1));
        }
    }
    for actual in [0, 1, 3] {
        check(Bad("tag", 2, actual));
        check(Bad("tag", actual, 2));
    }
    // A transcoder may forward an unchecked container length before reading any
    // entries; every encoder (including Value::serialized) must bound upfront
    // preallocation and return a clean length-mismatch error instead of panicking.
    for kind in [
        "seq",
        "tuple",
        "tuple_struct",
        "tuple_variant",
        "map",
        "struct",
        "struct_variant",
    ] {
        check(Bad(kind, usize::MAX, 0));
    }
}

#[test]
fn map_serializers_reject_unpaired_keys_and_values() {
    struct Invalid(&'static str);
    impl serde::Serialize for Invalid {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            use serde::ser::SerializeMap;
            let mut map = serializer.serialize_map(None)?;
            for (n, op) in self.0.bytes().enumerate() {
                if op == b'k' {
                    map.serialize_key(&n)?;
                } else {
                    map.serialize_value(&n)?;
                }
            }
            map.end()
        }
    }
    for ops in ["k", "kkv", "v", "kvv", "kvk"] {
        let value = Invalid(ops);
        assert!(Value::serialized(&value).is_err(), "{ops}");
        assert!(cbor2::to_vec(&value).is_err(), "{ops}");
        for order in [cbor2::KeyOrder::Bytewise, cbor2::KeyOrder::LengthFirst] {
            let mut out = vec![1];
            assert!(
                cbor2::to_canonical_writer_with(&value, &mut out, order).is_err(),
                "{ops}"
            );
            assert_eq!(out, [1]);
        }
    }
}

#[test]
fn canonical_writer_does_not_write_before_semantic_validation() {
    let value = Value::Array(vec![
        Value::from(7),
        Value::Map(vec![(1.into(), 2.into()), (1.into(), 3.into())]),
    ]);
    let mut output = vec![0xaa];
    assert!(cbor2::to_canonical_writer(&value, &mut output).is_err());
    assert_eq!(output, vec![0xaa]);
}

#[cfg(feature = "derive")]
#[derive(Debug, Default, PartialEq)]
struct ExtensionMap(Vec<(Value, Value)>);

#[cfg(feature = "derive")]
impl serde::Serialize for ExtensionMap {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap as _;
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (key, value) in &self.0 {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

#[cfg(feature = "derive")]
impl<'de> serde::Deserialize<'de> for ExtensionMap {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = ExtensionMap;

            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a CBOR extension map")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut access: A,
            ) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = access.next_entry()? {
                    entries.push(entry);
                }
                Ok(ExtensionMap(entries))
            }
        }
        deserializer.deserialize_map(Visitor)
    }
}

#[cfg(feature = "derive")]
#[test]
fn flattened_struct_round_trips_tagged_extension_keys() {
    #[derive(Debug, PartialEq, cbor2::Cbor)]
    struct Message {
        #[cbor(key = 1)]
        id: u8,
        #[serde(flatten)]
        extra: ExtensionMap,
    }

    let message = Message {
        id: 1,
        extra: ExtensionMap(vec![
            (Value::from("x"), Value::from(6)),
            (Value::Tag(100, Box::new("x".into())), Value::from(7)),
            (Value::Tag(100, Box::new("id".into())), Value::from(8)),
            (
                Value::Tag(100, Box::new(Value::Tag(101, Box::new(2.into())))),
                Value::from(9),
            ),
        ]),
    };
    let bytes = cbor2::to_vec(&message).unwrap();
    let expected = cbor2::to_vec(&Value::Map(vec![
        (1.into(), 1.into()),
        ("x".into(), 6.into()),
        (Value::Tag(100, Box::new("x".into())), 7.into()),
        (Value::Tag(100, Box::new("id".into())), 8.into()),
        (
            Value::Tag(100, Box::new(Value::Tag(101, Box::new(2.into())))),
            9.into(),
        ),
    ]))
    .unwrap();
    assert_eq!(bytes, expected);
    assert_eq!(cbor2::from_slice::<Message>(&bytes).unwrap(), message);
    assert_eq!(
        cbor2::from_reader::<Message, _>(bytes.as_slice()).unwrap(),
        message
    );
    let value = Value::serialized(&message).unwrap();
    assert_eq!(value.deserialized::<Message>().unwrap(), message);

    let collision = Message {
        id: 1,
        extra: ExtensionMap(vec![(Value::Tag(100, Box::new(1.into())), Value::Null)]),
    };
    assert!(cbor2::to_vec(&collision)
        .unwrap_err()
        .to_string()
        .contains("conflicts"));
    // A tag around a declared integer key remains transparent.
    let tagged_field = cbor2::to_vec(&Value::Map(vec![(
        Value::Tag(100, Box::new(1.into())),
        1.into(),
    )]))
    .unwrap();
    assert_eq!(
        cbor2::from_slice::<Message>(&tagged_field).unwrap(),
        Message {
            id: 1,
            extra: ExtensionMap::default(),
        }
    );
    assert_eq!(
        cbor2::from_slice::<Value>(&tagged_field)
            .unwrap()
            .deserialized::<Message>()
            .unwrap(),
        Message {
            id: 1,
            extra: ExtensionMap::default(),
        }
    );
}

#[cfg(feature = "derive")]
#[test]
fn flattened_raw_key_preserves_nonpreferred_tag_and_text_headers() {
    #[derive(Debug, PartialEq, cbor2::Cbor)]
    struct Message {
        #[serde(flatten)]
        extra: std::collections::HashMap<cbor2::RawValue, u8>,
    }
    let bytes = [0xa1, 0xd9, 0, 100, 0x78, 1, b'x', 7];
    for record in [
        cbor2::from_slice::<Message>(&bytes).unwrap(),
        cbor2::from_reader::<Message, _>(&bytes[..]).unwrap(),
    ] {
        assert_eq!(record.extra.keys().next().unwrap().as_bytes(), &bytes[1..7]);
        assert_eq!(cbor2::to_vec(&record).unwrap(), bytes);
    }
}

#[test]
fn value_unit_newtype_enum_matches_wire() {
    #[derive(Debug, PartialEq, serde::Deserialize)]
    enum E {
        N(()),
    }
    let raw_result = from_slice::<E>(&[0x61, b'N']);
    let value_result = Value::from("N").deserialized::<E>();
    assert_eq!(
        raw_result.is_ok(),
        value_result.is_ok(),
        "wire: {raw_result:?}; Value: {value_result:?}"
    );
}

#[cfg(feature = "derive")]
#[test]
fn flattened_struct_preserves_simple_value() {
    #[derive(Debug, cbor2::Cbor)]
    struct Message {
        #[cbor(key = 1)]
        s: cbor2::Simple,
        #[serde(flatten)]
        extra: std::collections::BTreeMap<String, Value>,
    }
    let message = Message {
        s: cbor2::Simple::UNDEFINED,
        extra: Default::default(),
    };
    let bytes = cbor2::to_vec(&message).unwrap();
    let back: Message = from_slice(&bytes).unwrap();
    assert_eq!(back.s, message.s);
}

#[test]
fn canonical_rejects_equivalent_signed_zero_keys() {
    let value = Value::Map(vec![
        (Value::Float(0.0), 1.into()),
        (Value::Float(-0.0), 2.into()),
    ]);
    assert!(to_canonical_vec(&value).is_err());
    assert!(cbor2::to_canonical_vec_with(&value, cbor2::KeyOrder::LengthFirst).is_err());
}

#[test]
fn canonical_rejects_signed_zero_nested_in_keys() {
    let value = Value::Map(vec![
        (Value::Array(vec![Value::Float(0.0)]), 1.into()),
        (Value::Array(vec![Value::Float(-0.0)]), 2.into()),
    ]);
    assert!(to_canonical_vec(&value).is_err());
    assert!(cbor2::to_canonical_vec_with(&value, cbor2::KeyOrder::LengthFirst).is_err());
}

#[test]
fn nan_payload_uses_preferred_half_width() {
    let nan = f64::from_bits(0x7ff8_0400_0000_0000);
    assert_eq!(cbor2::to_vec(&nan).unwrap(), vec![0xf9, 0x7e, 0x01]);
}

#[test]
fn signaling_nan_roundtrips_through_typed_and_value_paths() {
    for bits in [0x7f800001u32, 0x7f802000, 0xff802000, 0x7fc02000] {
        let value = f32::from_bits(bits);
        let bytes = cbor2::to_vec(&value).unwrap();
        assert_eq!(from_slice::<f32>(&bytes).unwrap().to_bits(), bits);
        assert_eq!(
            cbor2::from_reader::<f32, _>(bytes.as_slice())
                .unwrap()
                .to_bits(),
            bits
        );
        assert_eq!(
            Value::from(value).deserialized::<f32>().unwrap().to_bits(),
            bits
        );
        let text = cbor2::to_cdn(bytes.as_slice()).unwrap();
        assert!(!text.is_empty());
        #[cfg(feature = "cdn-parse")]
        assert_eq!(cdn(&text), bytes);
    }
}

#[cfg(feature = "cdn-parse")]
#[test]
fn same_uses_key_equivalence_without_changing_float_values() {
    assert!(cdn_to_vec("same<<{0.0: 1}, {-0.0: 1}>>").is_ok());
    assert!(cdn_to_vec("same<<0.0, -0.0>>").is_err());
    assert!(cdn_to_vec("same<<{1: 0.0}, {1: -0.0}>>").is_err());
}

#[test]
fn diagnostic_preserves_nondefault_nan_value() {
    let bytes = vec![0xf9, 0xfe, 0x00];
    let text = cbor2::to_cdn(bytes.as_slice()).unwrap();
    assert_eq!(text, "float'fe00'");
    #[cfg(feature = "cdn-parse")]
    assert_eq!(cdn(&text), bytes, "negative NaN rendered as {text}");
}

#[cfg(feature = "derive")]
#[test]
fn flattened_struct_accepts_generic_simple_value() {
    #[derive(Debug, cbor2::Cbor)]
    struct Message {
        #[cbor(key = 1)]
        s: cbor2::Simple,
        #[serde(flatten)]
        extra: std::collections::BTreeMap<String, Value>,
    }
    let value = Message {
        s: cbor2::Simple::new(59).unwrap(),
        extra: Default::default(),
    };
    let bytes = cbor2::to_vec(&value).unwrap();
    let result = from_slice::<Message>(&bytes);
    assert!(result.is_ok(), "valid simple value rejected: {result:?}");
}

#[cfg(feature = "derive")]
#[test]
fn flattened_struct_preserves_raw_field_encoding() {
    #[derive(Debug, cbor2::Cbor)]
    struct Message {
        #[cbor(key = 1)]
        body: cbor2::RawValue,
        #[serde(flatten)]
        extra: std::collections::BTreeMap<String, Value>,
    }
    let body = cbor2::RawValue::new(vec![0x18, 1]).unwrap();
    let value = Message {
        body,
        extra: Default::default(),
    };
    assert_eq!(cbor2::to_vec(&value).unwrap(), vec![0xa1, 1, 0x18, 1]);
}

#[test]
fn value_seq_supports_byte_string_like_wire() {
    let value = Value::Bytes(vec![1, 2]);
    let wire: Vec<u8> = from_slice(&cbor2::to_vec(&value).unwrap()).unwrap();
    assert_eq!(value.deserialized::<Vec<u8>>().ok(), Some(wire));
}

#[cfg(feature = "cdn-parse")]
#[test]
fn hex_float_rounding_boundaries_and_random_exact_values() {
    for (input, bits) in [
        ("0x1p-1075", 0),
        ("-0x1p-1075", 1 << 63),
        ("0x1.0001p-1075", 1),
        ("0x0.fffffffffffff8p-1022", 1 << 52),
        ("0x1.00000000000007p0", 0x3ff0000000000000),
        ("0x1.00000000000008p0", 0x3ff0000000000000),
        ("0x1.00000000000018p0", 0x3ff0000000000002),
        ("0x1.fffffffffffff7p1023", 0x7fefffffffffffff),
        ("0x0p999999999999999999999", 0),
    ] {
        assert_eq!(
            from_slice::<f64>(&cdn(input)).unwrap().to_bits(),
            bits,
            "{input}"
        );
    }
    assert!(cdn_to_vec("0x1.fffffffffffff8p1023").is_err());
    let mut state = 0x47110815deadbeefu64;
    for _ in 0..10_000 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let value = f64::from_bits(state);
        if !value.is_finite() {
            continue;
        }
        let exponent = (state >> 52) & 0x7ff;
        let mantissa = (state & ((1 << 52) - 1)) | if exponent == 0 { 0 } else { 1 << 52 };
        let power = if exponent == 0 {
            -1074
        } else {
            exponent as i32 - 1075
        };
        let input = format!(
            "{}0x{mantissa:x}p{power}",
            if state >> 63 == 0 { "" } else { "-" }
        );
        assert_eq!(
            from_slice::<f64>(&cdn(&input)).unwrap().to_bits(),
            state,
            "{input}"
        );
    }
}

#[cfg(feature = "cdn-parse")]
#[test]
fn alternate_large_integer_radices_agree() {
    for n in [129, 257, 1025, 4097] {
        // 2^n - 1 in two radices, straddling byte and limb boundaries.
        let binary = format!("0b{}", "1".repeat(n));
        let hex = format!("0x{:x}{}", (1u8 << (n % 4)) - 1, "f".repeat(n / 4));
        assert_eq!(cdn(&binary), cdn(&hex));
        assert_eq!(cdn(&format!("-{binary}")), cdn(&format!("-{hex}")));
    }
    for digits in [
        "999999999999999999999999999999999999999",
        "1000000000000000000000000000000000000000",
    ] {
        let bytes = cdn(digits);
        assert_eq!(cbor2::to_cdn(bytes.as_slice()).unwrap(), digits);
    }
}

#[test]
fn nested_key_equality_and_transactional_canonicalization() {
    use cbor2::KeyOrder;
    let positive = Value::Tag(
        100,
        Box::new(Value::Map(vec![(1.into(), Value::Float(0.0))])),
    );
    let negative = Value::Tag(
        100,
        Box::new(Value::Map(vec![(1.into(), Value::Float(-0.0))])),
    );
    for order in [KeyOrder::Bytewise, KeyOrder::LengthFirst] {
        let mut value = Value::Array(vec![Value::Map(vec![
            (positive.clone(), 1.into()),
            (negative.clone(), 2.into()),
        ])]);
        let bytes = cbor2::to_vec(&value).unwrap();
        assert!(value.canonicalize_with(order).is_err());
        assert_eq!(cbor2::to_vec(&value).unwrap(), bytes);
        assert!(cbor2::to_canonical_vec_with(&value, order).is_err());
    }
    let mut value = cbor2::cbor!({3: {2: 1, 1: -0.0}, 1: [2, 3], 2: 0}).unwrap();
    let expected = to_canonical_vec(&value).unwrap();
    value.canonicalize().unwrap();
    assert_eq!(cbor2::to_vec(&value).unwrap(), expected);
}

#[cfg(feature = "cdn-parse")]
#[test]
fn cr_offsets_raw_controls_and_indicator_separators() {
    assert_eq!(cdn("tr\rue"), cdn("true"));
    assert_eq!(cdn("`\r a `"), cdn("\"a\""));
    assert_eq!(cdn("\"\\u0\r061\""), cdn("\"a\""));
    assert_eq!(cdn("\"\\r\""), vec![0x61, b'\r']);
    assert!(matches!(
        cdn_to_vec("\r[1 \r?]"),
        Err(cbor2::de::Error::Syntax(5))
    ));
    for bad in ["`\0`", "`\x7f`", "[_1[]]", "{_1\"k\":1}"] {
        assert!(cdn_to_vec(bad).is_err(), "{bad:?}");
    }
}

#[cfg(feature = "cdn-parse")]
#[test]
fn source_limits_precede_cdn_normalization_and_parsing() {
    assert!(cbor2::cdn_to_vec_with_limit("\r\r\r1", 3).is_err());
    assert_eq!(cbor2::cdn_to_vec_with_limit("\r1", 2).unwrap(), [1]);
    assert!(cbor2::cdn_sequence_to_vec_with_limit("1 2", 2).is_err());
    assert_eq!(
        cbor2::cdn_sequence_to_vec_with_limit("1 2", 3).unwrap(),
        [1, 2]
    );
}

#[cfg(feature = "cdn-hash")]
#[test]
fn independently_enabled_hash_extension() {
    assert_eq!(
        hex::encode(cdn("hash'foo'")),
        "58202c26b46b68ffc68ff99b453c1d30413413422d706483bfa0f98a5e886266e7ae"
    );
}

#[cfg(feature = "cdn-cri")]
#[test]
fn independently_enabled_cri_extension() {
    assert_eq!(
        cdn("cri'https://example.com/a'"),
        cdn("[-4, [\"example\", \"com\"], [\"a\"]]")
    );
}

#[cfg(feature = "cdn-parse")]
#[test]
fn cdn_extension_errors_point_to_source_arguments() {
    for (input, expected) in [
        ("dt'2024-01-01T00:00:00X'", 2),
        ("ip'192.0.2.0/999'", 2),
        ("h'gg'", 1),
        ("b64'!'", 3),
        ("dt<<\"2024-01-01T00:00:00X\">>", 2),
        ("dt<<t1<<'2024-01-01', 'T00:00:00X'>>>>", 2),
        ("dt<<\"2024-01-01T00:00:00\\u{58}\">>", 2),
        ("\r[dt\r'2024-01-01T00:00:00X']", 5),
        ("[\"中文\", dt'2024-01-01T00:00:00X']", 13),
        ("float<<h'zz'>>", 8),
        ("dt`2024-01-01T00:00:00X`", 2),
        #[cfg(feature = "cdn-hash")]
        ("hash<<5>>", 4),
        #[cfg(feature = "cdn-cri")]
        ("cri'https://example.com/%3A'", 3),
    ] {
        let error = cdn_to_vec(input).unwrap_err();
        let offset = match error {
            cbor2::de::Error::Syntax(offset) | cbor2::de::Error::Semantic(Some(offset), _) => {
                offset
            }
            error => panic!("missing source offset for {input:?}: {error}"),
        };
        assert_eq!(offset, expected, "{input:?}");
        assert!(offset < input.len());
    }
}

#[cfg(feature = "cdn-parse")]
#[test]
fn hex_literals_pair_digits_across_comments_and_reject_dangling_nibbles() {
    assert_eq!(cdn("h'a /comment/ b # next\nc d'"), cdn("h'abcd'"));
    for input in [
        "h'a'",
        "h'ab...cd'",
        "h'...ab......cd...'",
        "h'a...bc'",
        "h'ab...c'",
        "h'ab...c...de'",
    ] {
        assert!(cdn_to_vec(input).is_err(), "{input}");
    }
}

#[cfg(feature = "derive")]
#[test]
fn flattened_struct_honors_declared_field_aliases_and_deny_unknown_maps() {
    use std::collections::BTreeMap;

    #[derive(Debug, PartialEq, cbor2::Cbor)]
    struct Claims {
        #[cbor(key = 1)]
        #[serde(alias = "issuer")]
        iss: String,
        #[serde(flatten)]
        extra: BTreeMap<String, u8>,
    }

    let bytes = cbor2::to_vec(&cbor2::cbor!({"issuer": "alice", "ext": 2}).unwrap()).unwrap();
    let expected = Claims {
        iss: "alice".into(),
        extra: [("ext".into(), 2)].into(),
    };
    assert_eq!(from_slice::<Claims>(&bytes).unwrap(), expected);
    assert_eq!(
        cbor2::from_reader::<Claims, _>(bytes.as_slice()).unwrap(),
        expected
    );
    assert_eq!(
        from_slice::<Value>(&bytes)
            .unwrap()
            .deserialized::<Claims>()
            .unwrap(),
        expected
    );

    #[derive(Debug, PartialEq, cbor2::Cbor)]
    #[serde(deny_unknown_fields)]
    struct StrictMap {
        #[cbor(key = 1)]
        id: u8,
        #[serde(flatten)]
        extra: BTreeMap<String, u8>,
    }

    let strict = StrictMap {
        id: 1,
        extra: [("x".into(), 2)].into(),
    };
    let encoded = cbor2::to_vec(&strict).unwrap();
    assert_eq!(from_slice::<StrictMap>(&encoded).unwrap(), strict);
    assert_eq!(
        cbor2::from_reader::<StrictMap, _>(encoded.as_slice()).unwrap(),
        strict
    );
}

#[cfg(feature = "cdn-parse")]
#[test]
fn cdn_base64_rejects_nonzero_trailing_bits() {
    for good in ["b64'AA=='", "b64'AA'", "b64'AAA='", "b64'AAA'"] {
        assert!(cdn_to_vec(good).is_ok(), "{good}");
    }
    for bad in ["b64'AB=='", "b64'AB'", "b64'AAB='", "b64'AAB'"] {
        assert!(cdn_to_vec(bad).is_err(), "{bad}");
    }
}

#[test]
fn value_marked_struct_map_access_rejects_invalid_call_order() {
    struct ValueBeforeKey;
    impl<'de> serde::Deserialize<'de> for ValueBeforeKey {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> serde::de::Visitor<'de> for V {
                type Value = ValueBeforeKey;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a map")
                }
                fn visit_map<A: serde::de::MapAccess<'de>>(
                    self,
                    mut map: A,
                ) -> Result<ValueBeforeKey, A::Error> {
                    let _: u8 = map.next_value()?;
                    Ok(ValueBeforeKey)
                }
            }
            deserializer.deserialize_struct("@@CBOR@@@@a=1@@T", &["a"], V)
        }
    }

    struct DoubleKey;
    impl<'de> serde::Deserialize<'de> for DoubleKey {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> serde::de::Visitor<'de> for V {
                type Value = DoubleKey;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a map")
                }
                fn visit_map<A: serde::de::MapAccess<'de>>(
                    self,
                    mut map: A,
                ) -> Result<DoubleKey, A::Error> {
                    let _ = map.next_key::<String>()?;
                    let _ = map.next_key::<String>()?;
                    Ok(DoubleKey)
                }
            }
            deserializer.deserialize_struct("@@CBOR@@@@a=1@@T", &["a"], V)
        }
    }

    let value = Value::Map(vec![(1.into(), 2.into())]);
    assert!(value.deserialized::<ValueBeforeKey>().is_err());
    assert!(value.deserialized::<DoubleKey>().is_err());
}

#[test]
fn raw_value_depth_boundary_matches_validate_slice() {
    for leaf in [0x01, 0x80, 0xa0] {
        let mut bytes = vec![0x81; cbor2::de::DEFAULT_RECURSION_LIMIT - 1];
        bytes.push(leaf);
        let expected = cbor2::RawValue::new(bytes.clone()).unwrap();
        let raw = |bytes: &[u8]| {
            cbor2::de::Deserializer::from_slice_with_recursion_limit(bytes, 512)
                .into_raw_iter()
                .next()
                .unwrap()
        };
        assert_eq!(raw(&bytes).unwrap(), expected);
        assert_eq!(from_slice::<cbor2::RawValue>(&bytes).unwrap(), expected);
        assert_eq!(
            cbor2::from_reader::<cbor2::RawValue, _>(&bytes[..]).unwrap(),
            expected
        );
        assert!(!expected.to_string().is_empty());

        bytes.insert(0, 0x81);
        assert!(raw(&bytes).is_err());
        assert!(cbor2::validate_slice(&bytes).is_err());
        assert!(from_slice::<cbor2::RawValue>(&bytes).is_err());
        assert!(cbor2::from_reader::<cbor2::RawValue, _>(&bytes[..]).is_err());
    }
}

#[test]
fn raw_value_from_value_obeys_the_same_depth_limit_as_new() {
    use cbor2::{de::DEFAULT_RECURSION_LIMIT, RawValue};
    use serde::Deserialize as _;

    let mut value = Value::Null;
    for _ in 1..DEFAULT_RECURSION_LIMIT {
        value = Value::Array(vec![value]);
    }
    let expected = RawValue::try_from(&value).unwrap();
    assert_eq!(value.deserialized::<RawValue>().unwrap(), expected);
    assert_eq!(RawValue::deserialize(&value).unwrap(), expected);

    let too_deep = Value::Array(vec![value]);
    assert!(RawValue::try_from(&too_deep).is_err());
    assert!(too_deep.deserialized::<RawValue>().is_err());
    assert!(RawValue::deserialize(&too_deep).is_err());
}

#[test]
fn from_slice_borrows_bytes_through_deserialize_any() {
    #[derive(Debug, PartialEq, serde::Deserialize)]
    #[serde(untagged)]
    enum BorrowedAny<'a> {
        #[serde(borrow, with = "serde_bytes")]
        Bytes(&'a [u8]),
        #[serde(borrow)]
        Text(&'a str),
    }

    let bytes = hex::decode("44deadbeef").unwrap();
    let decoded: BorrowedAny<'_> = from_slice(&bytes).unwrap();
    match decoded {
        BorrowedAny::Bytes(slice) => {
            assert_eq!(slice, &[0xde, 0xad, 0xbe, 0xef]);
            assert_eq!(slice.as_ptr(), bytes[1..].as_ptr());
        }
        other => panic!("expected borrowed bytes, got {other:?}"),
    }
}

#[test]
fn to_vec_into_and_to_canonical_vec_into_append_and_rollback() {
    let mut buf = vec![0xaa];
    cbor2::to_vec_into(&("ok", 7u8), &mut buf).unwrap();
    assert_eq!(&buf[..1], &[0xaa]);
    assert_eq!(&buf[1..], cbor2::to_vec(&("ok", 7u8)).unwrap().as_slice());

    let mut canon = vec![0xbb];
    let map = Value::Map(vec![("z".into(), 1.into()), ("a".into(), 2.into())]);
    cbor2::to_canonical_vec_into(&map, &mut canon).unwrap();
    assert_eq!(&canon[..1], &[0xbb]);
    assert_eq!(
        &canon[1..],
        cbor2::to_canonical_vec(&map).unwrap().as_slice()
    );

    let dup = Value::Map(vec![(1.into(), 2.into()), (1.into(), 3.into())]);
    let saved_len = canon.len();
    assert!(cbor2::to_canonical_vec_into(&dup, &mut canon).is_err());
    assert_eq!(canon.len(), saved_len);

    // A mutably borrowed cell fails to serialize after its siblings have
    // already been written, whether or not they made the buffer grow.
    let cell = std::cell::RefCell::new(1u8);
    let _guard = cell.borrow_mut();
    for (sibling, grows) in [("short", false), ("x".repeat(10_000).as_str(), true)] {
        let mut buf = Vec::with_capacity(64);
        buf.extend_from_slice(&[0xaa, 0xbb]);
        let capacity = buf.capacity();
        assert!(cbor2::to_vec_into(&(sibling, &cell), &mut buf).is_err());
        assert_eq!(buf.capacity() > capacity, grows);
        assert_eq!(buf, [0xaa, 0xbb]);
        // The buffer stays usable for the next item.
        cbor2::to_vec_into(&7u8, &mut buf).unwrap();
        assert_eq!(buf, [0xaa, 0xbb, 0x07]);
    }
}

#[test]
fn value_floats_keep_their_number_in_text_formats() {
    // 0.1f32 widened to f64 is not 0.1; printing the narrowed f32 would
    // silently change it on the way back in.
    for x in [f64::from(0.1f32), 0.1, 1.5, -0.0, f64::from(f32::MAX)] {
        let json = serde_json::to_string(&Value::Float(x)).unwrap();
        assert_eq!(json, serde_json::to_string(&x).unwrap());
        assert_eq!(json.parse::<f64>().unwrap().to_bits(), x.to_bits());
    }

    // The CBOR encoding still picks the smallest lossless width.
    for (x, wire) in [
        (1.5, "f93e00"),
        (f64::from(0.1f32), "fa3dcccccd"),
        (0.1, "fb3fb999999999999a"),
    ] {
        assert_eq!(hex::encode(cbor2::to_vec(&Value::Float(x)).unwrap()), wire);
    }
}

#[test]
fn value_ref_deserializer_borrows_text_and_bytes_zero_copy() {
    use serde::Deserialize as _;

    #[derive(Debug, PartialEq, serde::Deserialize)]
    struct BorrowedView<'a> {
        #[serde(borrow)]
        label: &'a str,
        #[serde(borrow, with = "serde_bytes")]
        data: &'a [u8],
    }

    let value = Value::Map(vec![
        ("label".into(), Value::Text("hello".into())),
        ("data".into(), Value::Bytes(vec![0xde, 0xad, 0xbe, 0xef])),
    ]);
    let view = BorrowedView::deserialize(&value).unwrap();
    assert_eq!(view.label, "hello");
    assert_eq!(view.data, &[0xde, 0xad, 0xbe, 0xef]);
    let Value::Map(entries) = &value else {
        unreachable!()
    };
    assert_eq!(
        view.label.as_ptr(),
        entries[0].1.as_text().unwrap().as_ptr()
    );
    assert_eq!(
        view.data.as_ptr(),
        entries[1].1.as_bytes().unwrap().as_ptr()
    );
}

#[test]
fn value_float_serialization_preserves_signaling_nan_bits() {
    // An f32 signaling NaN widened bitwise into f64 must stay signaling when
    // Value::Float serializes it back to CBOR.
    let f32_snan_bits = 0x7f80_0001u32;
    let bytes = cbor2::to_vec(&f32::from_bits(f32_snan_bits)).unwrap();
    let val: Value = from_slice(&bytes).unwrap();
    assert_eq!(cbor2::to_vec(&val).unwrap(), bytes);
}

#[test]
fn value_deserialized_bounds_padded_primitive_bignums() {
    let mut ok_payload = vec![0u8; 4095];
    ok_payload.push(42);
    let ok = Value::Tag(2, Box::new(Value::Bytes(ok_payload)));
    assert_eq!(ok.deserialized::<u64>().unwrap(), 42);

    let mut too_big = vec![0u8; 4096];
    too_big.push(42);
    let bad = Value::Tag(2, Box::new(Value::Bytes(too_big)));
    assert!(bad.deserialized::<u64>().is_err());
}

#[test]
fn external_deserializer_cannot_forge_raw_value_with_unit() {
    use serde::Deserialize as _;

    let unit_de = serde::de::value::UnitDeserializer::<serde::de::value::Error>::new();
    assert!(cbor2::RawValue::deserialize(unit_de).is_err());
}

#[test]
fn write_cdn_item_streams_cbor_sequences_in_one_pass() {
    let mut seq = Vec::new();
    cbor2::to_vec_into(&1u8, &mut seq).unwrap();
    cbor2::to_vec_into(&vec!["a", "b"], &mut seq).unwrap();

    for pretty in [false, true] {
        let mut from_slice_items = Vec::new();
        let mut slice_de = cbor2::de::Deserializer::from_slice(&seq);
        let mut buf = String::new();
        while slice_de.write_cdn_item(&mut buf, pretty).unwrap() {
            from_slice_items.push(std::mem::take(&mut buf));
        }

        let mut from_reader_items = Vec::new();
        let mut reader_de = cbor2::de::Deserializer::from_reader(&seq[..]);
        while reader_de.write_cdn_item(&mut buf, pretty).unwrap() {
            from_reader_items.push(std::mem::take(&mut buf));
        }

        assert_eq!(from_slice_items, from_reader_items);
        assert_eq!(from_slice_items.len(), 2);
        assert_eq!(from_slice_items[0], "1");
    }
}

#[test]
fn write_cdn_item_counts_the_bignum_payload_toward_the_depth_limit() {
    use cbor2::de::{Deserializer, Error, DEFAULT_RECURSION_LIMIT};
    use core::fmt::Write as _;

    for bytes in [&[0xc2, 0x41, 7][..], &[0xc3, 0x5f, 0x41, 7, 0xff]] {
        let mut out = String::from("prefix:");
        let mut slice = Deserializer::from_slice_with_recursion_limit(bytes, 1);
        let mut reader = Deserializer::with_recursion_limit(bytes, 1);
        for result in [
            slice.write_cdn_item(&mut out, false),
            reader.write_cdn_item(&mut out, true),
        ] {
            assert!(matches!(result, Err(Error::RecursionLimitExceeded)));
            assert_eq!(out, "prefix:");
        }
    }

    // Mid-item failures after partial container output also roll `out` back.
    let broken = [0x82, 0x01, 0x62, 0xff, 0xfe];
    let mut out = String::from("kept");
    assert!(Deserializer::from_slice(&broken)
        .write_cdn_item(&mut out, false)
        .is_err());
    assert_eq!(out, "kept");
    assert!(Deserializer::from_reader(&broken[..])
        .write_cdn_item(&mut out, true)
        .is_err());
    assert_eq!(out, "kept");

    // `Value::Display` and `Value::Debug` enforce the exact same 2-level depth
    // cost on bignum tags as the wire diagnostic renderer.
    for tag in [2u64, 3] {
        let mut at_limit = Value::Tag(tag, Box::new(Value::Bytes(vec![7])));
        for _ in 0..DEFAULT_RECURSION_LIMIT - 2 {
            at_limit = Value::Array(vec![at_limit]);
        }
        let mut rendered = String::new();
        assert!(write!(&mut rendered, "{at_limit}").is_ok());
        assert_eq!(
            rendered,
            cbor2::to_cdn(&cbor2::to_vec(&at_limit).unwrap()[..]).unwrap()
        );

        let too_deep = Value::Array(vec![at_limit]);
        rendered.clear();
        assert!(write!(&mut rendered, "{too_deep}").is_err());
        rendered.clear();
        assert!(write!(&mut rendered, "{too_deep:?}").is_err());
        assert!(cbor2::to_cdn(&cbor2::to_vec(&too_deep).unwrap()[..]).is_err());
    }
}
