//! Tests for `RawValue`: pre-encoded items spliced into and captured out
//! of streams without decoding.

use cbor2::{RawValue, Value};
use serde::{Deserialize, Serialize};

#[derive(Debug, PartialEq, Deserialize, Serialize)]
struct Envelope {
    kind: u8,
    body: RawValue,
}

#[test]
fn splices_and_captures_byte_for_byte() {
    // 0x1801 spells the integer 1 in a non-preferred form this crate's
    // encoder would never produce; RawValue must keep it untouched.
    let envelope = Envelope {
        kind: 1,
        body: RawValue::new(hex::decode("1801").unwrap()).unwrap(),
    };

    let bytes = cbor2::to_vec(&envelope).unwrap();
    assert_eq!(hex::encode(&bytes), "a2646b696e640164626f64791801");

    let back: Envelope = cbor2::from_slice(&bytes).unwrap();
    assert_eq!(back, envelope);
    assert_eq!(back.body.as_bytes(), hex::decode("1801").unwrap());

    // The reader-based path captures identically.
    let back: Envelope = cbor2::from_reader(&bytes[..]).unwrap();
    assert_eq!(back, envelope);

    // Indefinite-length spellings survive too.
    let raw = RawValue::new(hex::decode("9f0102ff").unwrap()).unwrap();
    let bytes = cbor2::to_vec(&raw).unwrap();
    assert_eq!(hex::encode(&bytes), "9f0102ff");
    assert_eq!(cbor2::from_slice::<RawValue>(&bytes).unwrap(), raw);

    // Tags belong to the item and are captured with it.
    let tagged: RawValue = cbor2::from_slice(&hex::decode("c11801").unwrap()).unwrap();
    assert_eq!(hex::encode(tagged.as_bytes()), "c11801");
}

#[test]
fn optional_raw_values_capture_exactly() {
    // `Option` peeks at the first header before deserializing `Some`,
    // which exercises the recording seed for pushed-back headers — with
    // a non-preferred header to prove exactness.
    #[derive(Debug, PartialEq, Deserialize)]
    struct Opt {
        body: Option<RawValue>,
    }

    let bytes = hex::decode("a164626f64791801").unwrap(); // {"body": 0x1801}
    let opt: Opt = cbor2::from_slice(&bytes).unwrap();
    assert_eq!(hex::encode(opt.body.unwrap().as_bytes()), "1801");

    let bytes = hex::decode("a164626f6479f6").unwrap(); // {"body": null}
    let opt: Opt = cbor2::from_slice(&bytes).unwrap();
    assert_eq!(opt.body, None);
}

#[test]
fn constructors_enforce_well_formedness() {
    struct MiscountedTuple(usize);
    impl Serialize for MiscountedTuple {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            use serde::ser::SerializeTuple;
            let mut tuple = serializer.serialize_tuple(self.0)?;
            tuple.serialize_element(&1u8)?;
            tuple.end()
        }
    }
    for declared_len in [0, 2] {
        let tuple = MiscountedTuple(declared_len);
        assert!(RawValue::serialized(&tuple).is_err());
        let mut output = Vec::new();
        assert!(cbor2::to_canonical_writer(&tuple, &mut output).is_err());
        assert!(output.is_empty());
    }

    assert!(RawValue::new(hex::decode("01").unwrap()).is_ok());
    // Truncated, trailing data, lone break and invalid UTF-8 all fail.
    assert!(RawValue::new(hex::decode("1a0000").unwrap()).is_err());
    assert!(RawValue::new(hex::decode("0101").unwrap()).is_err());
    assert!(RawValue::new(hex::decode("ff").unwrap()).is_err());
    assert!(RawValue::new(hex::decode("62fffe").unwrap()).is_err());
    assert!(RawValue::try_from(vec![0x01]).is_ok());

    // A malformed item on the wire fails the capture as well.
    let bytes = hex::decode("a2646b696e640164626f647962fffe").unwrap();
    assert!(cbor2::from_slice::<Envelope>(&bytes).is_err());

    // serialized/deserialized round-trip typed values.
    let raw = RawValue::serialized(&("hi", 42)).unwrap();
    assert_eq!(
        raw.deserialized::<(String, u8)>().unwrap(),
        ("hi".to_string(), 42)
    );
}

#[test]
fn value_paths_decode_and_reencode() {
    // Value has no raw form: serializing decodes, deserializing captures
    // the preferred re-encoding.
    let raw = RawValue::new(hex::decode("1801").unwrap()).unwrap();
    assert_eq!(Value::serialized(&raw).unwrap(), Value::from(1));
    let back: RawValue = Value::from(1).deserialized().unwrap();
    assert_eq!(hex::encode(back.as_bytes()), "01");

    // The canonical encoders therefore normalize raw contents.
    let envelope = Envelope { kind: 1, body: raw };
    let canonical = cbor2::to_canonical_vec(&envelope).unwrap();
    assert_eq!(hex::encode(&canonical), "a264626f647901646b696e6401");
}

#[test]
fn converts_to_and_from_value() {
    // RawValue -> Value decodes; non-preferred spellings normalize.
    let raw = RawValue::new(hex::decode("1801").unwrap()).unwrap();
    assert_eq!(Value::try_from(&raw).unwrap(), Value::from(1));
    assert_eq!(Value::try_from(raw).unwrap(), Value::from(1));

    // Value -> RawValue encodes in preferred form.
    let value = cbor2::cbor!({ "a": [1, 2] }).unwrap();
    let raw = RawValue::try_from(&value).unwrap();
    assert_eq!(hex::encode(raw.as_bytes()), "a16161820102");
    assert_eq!(RawValue::try_from(value.clone()).unwrap(), raw);

    // And the pair round-trips.
    assert_eq!(Value::try_from(raw).unwrap(), value);
}

#[test]
fn formats_as_diagnostic_notation() {
    let raw = RawValue::new(hex::decode("9f0102ff").unwrap()).unwrap();
    assert_eq!(raw.to_string(), "[_ 1, 2]");
    assert_eq!(format!("{raw:?}"), "RawValue([_ 1, 2])");
}

#[test]
fn json_round_trips_as_plain_bytes() {
    let raw = RawValue::new(hex::decode("1801").unwrap()).unwrap();
    let json = serde_json::to_string(&raw).unwrap();
    assert_eq!(json, "[24,1]");
    assert_eq!(serde_json::from_str::<RawValue>(&json).unwrap(), raw);

    // Invalid CBOR is rejected on the way back in.
    let msg = serde_json::from_str::<RawValue>("[255]")
        .unwrap_err()
        .to_string();
    assert!(msg.contains("syntax error"), "{msg}");
}

#[test]
fn raw_iter_counts_the_top_level_item_at_every_limit() {
    use cbor2::de::{Deserializer, Iter, RawIter, ReaderSource, SliceIter, SliceSource};

    fn assert_fused<I: core::iter::FusedIterator>(_iter: &I) {}

    for limit in [1, 2, 255, 256, 300] {
        for leaf in [0x01, 0x80] {
            let mut bytes = vec![0x81; limit.min(256) - 1];
            bytes.push(leaf);
            for valid in [true, false] {
                let mut slice: RawIter<SliceSource<'_>> =
                    Deserializer::from_slice_with_recursion_limit(&bytes, limit).into_raw_iter();
                let mut reader: RawIter<ReaderSource<&[u8]>> =
                    Deserializer::with_recursion_limit(bytes.as_slice(), limit).into_raw_iter();
                assert_fused(&slice);
                assert_fused(&reader);
                assert_eq!(slice.next().unwrap().is_ok(), valid);
                assert_eq!(reader.next().unwrap().is_ok(), valid);
                bytes.insert(0, 0x81);
            }
        }
    }

    let typed_slice: SliceIter<'_, u8> = Deserializer::from_slice(&[1]).into_iter();
    let typed_reader: Iter<u8, &[u8]> = Deserializer::from_reader(&[1u8][..]).into_iter();
    assert_fused(&typed_slice);
    assert_fused(&typed_reader);

    // Nested serde RawValue capture intersects the remaining typed budget with
    // RawValue's own DEFAULT_RECURSION_LIMIT invariant, even when the remaining
    // budget happens to equal DEFAULT_RECURSION_LIMIT (e.g. limit 300 minus 44).
    let mut nested = vec![0x81; 44];
    nested.extend(vec![0x81; 255]);
    nested.push(0x01);
    let mut de_slice = Deserializer::from_slice_with_recursion_limit(&nested, 300);
    let mut de_reader = Deserializer::with_recursion_limit(nested.as_slice(), 300);
    fn decode_nested_raw<'de, D: serde::Deserializer<'de>>(
        depth: usize,
        de: D,
    ) -> Result<RawValue, D::Error> {
        struct Layer(usize);
        impl<'de> serde::de::DeserializeSeed<'de> for Layer {
            type Value = RawValue;
            fn deserialize<D: serde::Deserializer<'de>>(self, de: D) -> Result<RawValue, D::Error> {
                if self.0 == 0 {
                    return RawValue::deserialize(de);
                }
                struct V(usize);
                impl<'de> serde::de::Visitor<'de> for V {
                    type Value = RawValue;
                    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        f.write_str("array")
                    }
                    fn visit_seq<A: serde::de::SeqAccess<'de>>(
                        self,
                        mut seq: A,
                    ) -> Result<RawValue, A::Error> {
                        seq.next_element_seed(Layer(self.0 - 1))?
                            .ok_or_else(|| serde::de::Error::custom("missing"))
                    }
                }
                de.deserialize_seq(V(self.0))
            }
        }
        serde::de::DeserializeSeed::deserialize(Layer(depth), de)
    }
    assert!(decode_nested_raw(44, &mut de_slice).is_ok());
    assert!(decode_nested_raw(44, &mut de_reader).is_ok());

    nested.insert(44, 0x81);
    let mut de_slice = Deserializer::from_slice_with_recursion_limit(&nested, 300);
    let mut de_reader = Deserializer::with_recursion_limit(nested.as_slice(), 300);
    assert!(decode_nested_raw(44, &mut de_slice).is_err());
    assert!(decode_nested_raw(44, &mut de_reader).is_err());
}

#[test]
fn raw_sequence_preserves_headers_and_stops_at_the_first_error() {
    use cbor2::de::Deserializer;
    fn check(mut items: impl Iterator<Item = Result<RawValue, cbor2::de::Error>>, invalid: bool) {
        assert_eq!(items.next().unwrap().unwrap().as_bytes(), [0x18, 1]);
        assert_eq!(
            items.next().unwrap().unwrap().as_bytes(),
            [0x9f, 0xf7, 0xff]
        );
        if invalid {
            assert!(items.next().unwrap().is_err());
        }
        assert!(items.next().is_none());
        assert!(items.next().is_none());
    }
    for tail in [
        vec![],
        vec![0x18],
        vec![0x62, 0xff, 0xfe, 1],
        vec![0xff, 2],
        vec![0x81; 257],
    ] {
        let mut stream = vec![0x18, 0x01, 0x9f, 0xf7, 0xff];
        stream.extend(&tail);
        check(
            Deserializer::from_slice(&stream).into_raw_iter(),
            !tail.is_empty(),
        );
        check(
            Deserializer::from_reader(&stream[..]).into_raw_iter(),
            !tail.is_empty(),
        );
    }
}
