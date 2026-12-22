//! Edge-case and error-path tests for the streaming deserializer.

use std::collections::HashMap;

use cbor2::de::Error;
use cbor2::Value;
use serde::Deserialize;

use crate::util::Enum;

fn de<T: serde::de::DeserializeOwned>(hex: &str) -> Result<T, Error> {
    cbor2::from_slice(&hex::decode(hex).unwrap())
}

#[derive(Debug, PartialEq)]
struct IgnoredUnit;

impl<'de> Deserialize<'de> for IgnoredUnit {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct UnitOnly;

        impl<'de> serde::de::Visitor<'de> for UnitOnly {
            type Value = IgnoredUnit;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("ignored value")
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(IgnoredUnit)
            }
        }

        deserializer.deserialize_ignored_any(UnitOnly)
    }
}

#[test]
fn type_mismatches() {
    // Every typed entry point rejects a fundamentally wrong item.
    assert!(de::<bool>("01").is_err());
    assert!(de::<f64>("01").is_err());
    assert!(de::<u64>("6161").is_err()); // "a"
    assert!(de::<i64>("f4").is_err()); // false
    assert!(de::<char>("01").is_err());
    assert!(de::<String>("01").is_err());
    assert!(de::<serde_bytes::ByteBuf>("01").is_err());
    assert!(de::<Vec<u8>>("f4").is_err());
    assert!(de::<HashMap<String, u8>>("01").is_err());
    assert!(de::<()>("01").is_err());
    assert!(de::<Enum>("01").is_err());

    // The error messages name the unexpected item.
    let msg = de::<u64>("44deadbeef").unwrap_err().to_string();
    assert!(msg.contains("bytes"), "{msg}");
    let msg = de::<u64>("80").unwrap_err().to_string();
    assert!(msg.contains("sequence"), "{msg}");
    let msg = de::<u64>("a0").unwrap_err().to_string();
    assert!(msg.contains("map"), "{msg}");
    let msg = de::<u64>("f6").unwrap_err().to_string();
    assert!(msg.contains("null"), "{msg}");
    let msg = de::<u64>("f7").unwrap_err().to_string();
    assert!(msg.contains("undefined"), "{msg}");
    let msg = de::<u64>("f4").unwrap_err().to_string();
    assert!(msg.contains("false") || msg.contains("boolean"), "{msg}");
    let msg = de::<u64>("f93c00").unwrap_err().to_string();
    assert!(msg.contains('1'), "{msg}");
    let msg = de::<bool>("f0").unwrap_err().to_string();
    assert!(msg.contains("expected bool"), "{msg}");
}

#[test]
fn tags_are_skipped_in_typed_positions() {
    assert!(de::<bool>("c1f5").unwrap());
    assert_eq!(de::<f64>("c1f93c00").unwrap(), 1.0);
    assert_eq!(de::<f32>("c1f93c00").unwrap(), 1.0);
    assert_eq!(de::<char>("c16161").unwrap(), 'a');
    assert_eq!(de::<String>("c16161").unwrap(), "a");
    assert_eq!(de::<serde_bytes::ByteBuf>("c14101").unwrap().as_ref(), &[1]);
    assert_eq!(de::<Vec<u8>>("c18101").unwrap(), vec![1]);
    assert_eq!(
        de::<HashMap<String, u8>>("c1a1616101").unwrap(),
        [("a".to_string(), 1u8)].into()
    );
    de::<()>("c1f6").unwrap();
    assert_eq!(de::<Option<u64>>("c101").unwrap(), Some(1));
    assert_eq!(
        de::<Enum>("c1a1674e657774797065182a").unwrap(),
        Enum::Newtype(42)
    );
    // ...even several tags deep.
    assert_eq!(de::<u64>("c1c1c101").unwrap(), 1);
}

#[test]
fn chars() {
    assert_eq!(de::<char>("63e6b0b4").unwrap(), '水');
    assert_eq!(de::<char>("7f6161ff").unwrap(), 'a');
    // Two characters do not make a char, and neither do zero.
    assert!(de::<char>("626162").is_err());
    assert!(de::<char>("7f61616162ff").is_err());
    assert!(de::<char>("60").is_err());
    // Invalid UTF-8 inside a short text item is a syntax error at the body,
    // exactly where a string reports it.
    assert!(matches!(de::<char>("62fffe"), Err(Error::Syntax(1))));
    assert!(matches!(de::<String>("62fffe"), Err(Error::Syntax(1))));
    // A text item longer than four bytes cannot be a char.
    assert!(de::<char>("6568656c6c6f").is_err());

    // Readers report the same error kinds as slices.
    let reader = |hex: &str| cbor2::from_reader::<char, _>(&hex::decode(hex).unwrap()[..]);
    assert_eq!(reader("63e6b0b4").unwrap(), '水');
    for hex in ["626162", "60"] {
        let (slice, reader) = (de::<char>(hex).unwrap_err(), reader(hex).unwrap_err());
        assert!(matches!(slice, Error::Semantic(..)), "{hex}: {slice:?}");
        assert!(matches!(reader, Error::Semantic(..)), "{hex}: {reader:?}");
        assert_eq!(slice.to_string(), reader.to_string(), "{hex}");
    }
    assert!(matches!(reader("62fffe"), Err(Error::Syntax(1))));
    // Tags in front of the text move the body along.
    assert!(matches!(de::<char>("c162fffe"), Err(Error::Syntax(2))));
    assert!(matches!(reader("c162fffe"), Err(Error::Syntax(2))));
}

#[test]
fn bignum_errors() {
    // The bignum payload must be a byte string...
    assert!(de::<u64>("c201").is_err());
    // ...and small enough for the target type.
    assert!(de::<u64>("c249010101010101010101").is_err()); // 9 bytes
    assert!(de::<i64>("c349010101010101010101").is_err());
    let msg = de::<u128>(
        "c25101010101010101010101010101010101 01"
            .replace(' ', "")
            .as_str(),
    )
    .unwrap_err()
    .to_string();
    assert!(msg.contains("bigint too large"), "{msg}"); // 17 bytes
    assert!(de::<i128>(
        "c35101010101010101010101010101010101 01"
            .replace(' ', "")
            .as_str()
    )
    .is_err());
    // A negative bignum magnitude beyond i128.
    assert!(de::<i128>("c35080000000000000000000000000000000").is_err());
    // A positive bignum beyond i128, requested as signed.
    assert!(de::<i128>(
        "c25101010101010101010101010101010101 01"
            .replace(' ', "")
            .as_str()
    )
    .is_err());
    // Negative integers never fit unsigned types.
    let msg = de::<u64>("20").unwrap_err().to_string();
    assert!(msg.contains("unexpected negative"), "{msg}");
    assert!(de::<u128>("c34101").is_err());
}

#[test]
fn primitive_bignum_range_rejection_stops_before_large_body() {
    // tag(h'..') or tag((_ h'..')) with a 1 MiB body.
    fn huge_bignum(tag: u8, fill: u8, segmented: bool) -> Vec<u8> {
        let mut data = vec![tag];
        if segmented {
            data.push(0x5f);
        }
        data.extend([0x5a, 0x00, 0x10, 0x00, 0x00]);
        data.extend(vec![fill; 1 << 20]);
        if segmented {
            data.push(0xff);
        }
        data
    }

    for (tag, fill, segmented) in [
        (0xc2, 0xff, false),
        (0xc3, 0xff, false),
        (0xc2, 0x00, false),
        (0xc2, 0x00, true),
    ] {
        let data = huge_bignum(tag, fill, segmented);
        let mut reader = data.as_slice();
        let error = if tag == 0xc3 {
            cbor2::from_reader::<i64, _>(&mut reader).map(drop)
        } else {
            cbor2::from_reader::<u64, _>(&mut reader).map(drop)
        };
        let msg = error.unwrap_err().to_string();
        assert!(msg.contains("integer too large"), "{msg}");
        let consumed = data.len() - reader.len();
        assert!(
            consumed < 1024,
            "reader consumed {consumed} bytes before rejecting"
        );
    }
}

#[test]
fn ignored_any_skips_strings_without_materializing_them() {
    let bytes = cbor2::to_vec(&serde_bytes::ByteBuf::from(vec![0xabu8; 4096])).unwrap();
    assert_eq!(
        cbor2::from_slice::<IgnoredUnit>(&bytes).unwrap(),
        IgnoredUnit
    );

    let text = cbor2::to_vec(&"a".repeat(4096)).unwrap();
    assert_eq!(
        cbor2::from_slice::<IgnoredUnit>(&text).unwrap(),
        IgnoredUnit
    );

    let mut indef_bytes = vec![0x5f, 0x59, 0x10, 0x00];
    indef_bytes.extend(vec![0xcd; 4096]);
    indef_bytes.push(0xff);
    assert_eq!(
        cbor2::from_slice::<IgnoredUnit>(&indef_bytes).unwrap(),
        IgnoredUnit
    );

    let mut indef_text = vec![0x7f];
    indef_text.extend(cbor2::to_vec(&"b".repeat(4096)).unwrap());
    indef_text.push(0xff);
    assert_eq!(
        cbor2::from_slice::<IgnoredUnit>(&indef_text).unwrap(),
        IgnoredUnit
    );

    assert!(matches!(
        de::<IgnoredUnit>("62fffe"),
        Err(Error::Syntax(..))
    ));
}

#[test]
fn bignums_collapse_or_stay_tagged_in_any() {
    // In range: plain integers.
    assert_eq!(de::<Value>("c24101").unwrap(), Value::from(1));
    assert_eq!(de::<Value>("c34101").unwrap(), Value::from(-2));

    // A negative magnitude beyond i128 survives as a tagged byte string.
    let value = de::<Value>("c35080000000000000000000000000000000").unwrap();
    let (tag, inner) = value.as_tag().unwrap();
    assert_eq!(tag, 3);
    assert_eq!(inner.as_bytes().unwrap().len(), 16);

    // Leading zeros in bignums are tolerated everywhere.
    assert_eq!(de::<u8>("c243000007").unwrap(), 7);
    assert_eq!(de::<Value>("c243000007").unwrap(), Value::from(7));

    // A bignum tag around anything but a byte string is well-formed and
    // stays an ordinary tag, so Value round-trips it on both paths.
    for (hex, value) in [
        ("c2f6", Value::Tag(2, Box::new(Value::Null))),
        ("c36178", Value::Tag(3, Box::new(Value::from("x")))),
    ] {
        assert_eq!(de::<Value>(hex).unwrap(), value, "{hex}");
        assert_eq!(hex::encode(cbor2::to_vec(&value).unwrap()), hex);
    }
    // A nested bignum still collapses inside the outer tag.
    assert_eq!(
        de::<Value>("c2c24101").unwrap(),
        Value::Tag(2, Box::new(Value::from(1)))
    );
    // Typed integers still require a byte-string payload.
    assert!(de::<u64>("c2f6").is_err());
    assert!(de::<Value>("c2ff").is_err());
}

#[test]
fn identifiers() {
    #[derive(Debug, PartialEq, Deserialize)]
    struct F {
        a: u8,
    }

    // Struct fields may arrive as byte strings...
    assert_eq!(de::<F>("a1416101").unwrap(), F { a: 1 });
    // ...including segmented strings.
    assert_eq!(de::<F>("a17f6161ff01").unwrap(), F { a: 1 });
    assert_eq!(de::<F>("a15f4161ff01").unwrap(), F { a: 1 });
    // ...or behind a tag.
    assert_eq!(de::<F>("a1c1616101").unwrap(), F { a: 1 });
    // Invalid UTF-8 in a field name is a syntax error at the name's body,
    // for short names and for those with a wider header.
    let long = format!("a17818{}01", "ff".repeat(24));
    for (hex, offset) in [("a162fffe01", 2), (long.as_str(), 3)] {
        let bytes = hex::decode(hex).unwrap();
        for result in [
            cbor2::from_slice::<F>(&bytes),
            cbor2::from_reader(&bytes[..]),
        ] {
            assert!(
                matches!(result, Err(Error::Syntax(at)) if at == offset),
                "{hex}: {result:?}"
            );
        }
    }
    // Integer keys name fields through their decimal form (COSE-style);
    // an unmatched one is simply an unknown field.
    let msg = de::<F>("a10102").unwrap_err().to_string();
    assert!(msg.contains("missing field"), "{msg}");
    // Float keys cannot name fields at all.
    let msg = de::<F>("a1f93c0001").unwrap_err().to_string();
    assert!(msg.contains("str, bytes or an integer"), "{msg}");
}

#[test]
fn enum_forms() {
    // The single-entry map form supports a unit variant with a null payload.
    assert_eq!(de::<Enum>("a164556e6974f6").unwrap(), Enum::Unit);
    // A unit variant with a non-null payload is rejected.
    assert!(de::<Enum>("a164556e697405").is_err());

    // The bare-text form only encodes unit variants.
    let text = |name: &str| cbor2::to_vec(&name).unwrap();
    assert!(cbor2::from_slice::<Enum>(&text("Newtype")).is_err());
    assert!(cbor2::from_slice::<Enum>(&text("Tuple")).is_err());
    assert!(cbor2::from_slice::<Enum>(&text("Struct")).is_err());

    // Be liberal: a single-entry indefinite-length map also encodes an
    // enum, for every variant shape.
    assert_eq!(
        de::<Enum>("bf674e657774797065182aff").unwrap(),
        Enum::Newtype(42)
    );
    assert_eq!(de::<Enum>("bf64556e6974f6ff").unwrap(), Enum::Unit);
    assert_eq!(
        de::<Enum>("bf655475706c65820102ff").unwrap(),
        Enum::Tuple(1, 2)
    );
    assert_eq!(
        de::<Enum>("bf66537472756374a1617805ff").unwrap(),
        Enum::Struct { x: 5 }
    );

    // The indefinite map still has to hold exactly one entry...
    let msg = de::<Enum>("bf674e657774797065182a64556e6974f6ff")
        .unwrap_err()
        .to_string();
    assert!(msg.contains("single-entry map"), "{msg}");
    // ...and a break in place of the entry is not an enum either.
    assert!(de::<Enum>("bfff").is_err());

    // Multi-entry definite maps do not encode enums.
    assert!(de::<Enum>("a2674e657774797065182a6155f6").is_err());
}

#[test]
fn stream_iterator_errors() {
    // A syntax error at an item boundary surfaces as an error, not EOF.
    let mut iter = cbor2::de::Deserializer::from_reader(&[0x01, 0x1c][..]).into_iter::<u32>();
    assert_eq!(iter.next().unwrap().unwrap(), 1);
    assert!(matches!(iter.next().unwrap(), Err(Error::Syntax(1))));
}

#[test]
fn slice_stream_iterator() {
    let mut stream = Vec::new();
    cbor2::to_writer(&"one", &mut stream).unwrap();
    cbor2::to_writer(&"two", &mut stream).unwrap();

    // Items borrow from the input.
    let words: Vec<&str> = cbor2::de::Deserializer::from_slice(&stream)
        .into_iter()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(words, ["one", "two"]);

    // Empty input is an empty sequence.
    let mut iter = cbor2::de::Deserializer::from_slice(&[]).into_iter::<u32>();
    assert!(iter.next().is_none());

    // The iterator stops after the first error, even when the failed item
    // consumed nothing (a reserved additional-information value).
    let mut iter = cbor2::de::Deserializer::from_slice(&[0x01, 0x1c, 0x02]).into_iter::<u32>();
    assert_eq!(iter.next().unwrap().unwrap(), 1);
    assert!(matches!(iter.next().unwrap(), Err(Error::Syntax(1))));
    assert!(iter.next().is_none());

    // A truncated trailing item is an error, not a silent end.
    let mut iter = cbor2::de::Deserializer::from_slice(&[0x01, 0x19, 0x01]).into_iter::<u32>();
    assert_eq!(iter.next().unwrap().unwrap(), 1);
    assert!(iter.next().unwrap().is_err());
    assert!(iter.next().is_none());
}

#[test]
fn indefinite_segment_majors_must_match() {
    // An indefinite byte string may not contain a text segment...
    assert!(matches!(de::<Value>("5f6161ff"), Err(Error::Syntax(1))));
    // ...and vice versa.
    assert!(matches!(de::<String>("7f4161ff"), Err(Error::Syntax(1))));
}

#[test]
fn deeply_tagged_input_hits_the_recursion_limit() {
    // Unknown tags recurse in deserialize_any; a tag bomb must error out.
    let bomb = vec![0xc1u8; 65536];
    assert!(matches!(
        cbor2::from_slice::<Value>(&bomb),
        Err(Error::RecursionLimitExceeded)
    ));
}

#[test]
fn options_and_units() {
    assert_eq!(de::<Option<Option<u64>>>("f7").unwrap(), None);
    de::<()>("f7").unwrap();

    #[derive(Debug, PartialEq, Deserialize)]
    struct UnitStruct;
    de::<UnitStruct>("f6").unwrap();
    assert!(de::<UnitStruct>("01").is_err());
}

// Custom probes that call the borrowing entry points (`deserialize_str`,
// `deserialize_bytes`) directly; derived code only uses the owning forms.
#[derive(Debug, PartialEq)]
enum StrVisit {
    Str(String),
    String(String),
}

#[derive(Debug, PartialEq)]
struct StrProbe(StrVisit);

impl<'de> Deserialize<'de> for StrProbe {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;

        impl serde::de::Visitor<'_> for V {
            type Value = StrVisit;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "a string")
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<StrVisit, E> {
                Ok(StrVisit::Str(v.to_owned()))
            }

            fn visit_string<E: serde::de::Error>(self, v: String) -> Result<StrVisit, E> {
                Ok(StrVisit::String(v))
            }
        }

        deserializer.deserialize_str(V).map(StrProbe)
    }
}

#[derive(Debug, PartialEq)]
enum BytesVisit {
    Bytes(Vec<u8>),
    ByteBuf(Vec<u8>),
    Seq(Vec<u8>),
}

#[derive(Debug, PartialEq)]
struct BytesProbe<const OWNED: bool = false>(BytesVisit);

impl<'de, const OWNED: bool> Deserialize<'de> for BytesProbe<OWNED> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;

        impl<'a> serde::de::Visitor<'a> for V {
            type Value = BytesVisit;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "bytes")
            }

            fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> Result<BytesVisit, E> {
                Ok(BytesVisit::Bytes(v.to_vec()))
            }

            fn visit_byte_buf<E: serde::de::Error>(self, v: Vec<u8>) -> Result<BytesVisit, E> {
                Ok(BytesVisit::ByteBuf(v))
            }

            fn visit_seq<A: serde::de::SeqAccess<'a>>(
                self,
                mut seq: A,
            ) -> Result<BytesVisit, A::Error> {
                let mut bytes = Vec::new();

                while let Some(byte) = seq.next_element()? {
                    bytes.push(byte);
                }

                Ok(BytesVisit::Seq(bytes))
            }
        }

        if OWNED {
            deserializer.deserialize_byte_buf(V)
        } else {
            deserializer.deserialize_bytes(V)
        }
        .map(Self)
    }
}

#[test]
fn borrowing_entry_points() {
    assert_eq!(
        de::<StrProbe>("6161").unwrap(),
        StrProbe(StrVisit::Str("a".into()))
    );
    assert_eq!(
        de::<BytesProbe>("4101").unwrap(),
        BytesProbe(BytesVisit::Bytes(vec![1]))
    );
    assert_eq!(
        de::<BytesProbe>("8101").unwrap(),
        BytesProbe(BytesVisit::Seq(vec![1]))
    );
}

#[test]
fn byte_buf_entry_point_delivers_owned_bytes() {
    for bytes in [&[0x41, 1][..], &[0x5f, 0x41, 1, 0xff]] {
        let expected = BytesProbe(BytesVisit::ByteBuf(vec![1]));
        assert_eq!(
            cbor2::from_slice::<BytesProbe<true>>(bytes).unwrap(),
            expected
        );
        assert_eq!(
            cbor2::from_reader::<BytesProbe<true>, _>(bytes).unwrap(),
            expected
        );
    }
}

#[derive(Debug, PartialEq, Deserialize)]
struct BorrowedFields<'a> {
    #[serde(borrow)]
    s: &'a str,
    #[serde(borrow, with = "serde_bytes")]
    b: &'a [u8],
}

#[test]
fn from_slice_borrows_definite_text_and_bytes() {
    // {"s": "hi", "b": h'dead'}
    let bytes = hex::decode("a26173626869616242dead").unwrap();
    let out: BorrowedFields<'_> = cbor2::from_slice(&bytes).unwrap();

    assert_eq!(
        out,
        BorrowedFields {
            s: "hi",
            b: &[0xde, 0xad]
        }
    );
    assert_eq!(out.s.as_ptr(), bytes[4..].as_ptr());
    assert_eq!(out.b.as_ptr(), bytes[9..].as_ptr());

    // Chunked strings are accepted for owned targets but cannot satisfy
    // serde's borrowed visitors because the logical body is not contiguous.
    let chunked = hex::decode("7f6161ff").unwrap();
    assert_eq!(cbor2::from_slice::<String>(&chunked).unwrap(), "a");
    assert!(cbor2::from_slice::<&str>(&chunked).is_err());
}

#[test]
fn more_unexpected_descriptions() {
    // A negative integer where a float was expected.
    let msg = de::<f64>("20").unwrap_err().to_string();
    assert!(msg.contains("-1"), "{msg}");

    // `true` where an integer was expected.
    let msg = de::<u64>("f5").unwrap_err().to_string();
    assert!(msg.contains("true") || msg.contains("boolean"), "{msg}");

    // A tag where the bignum payload was expected.
    let msg = de::<u64>("c2c101").unwrap_err().to_string();
    assert!(msg.contains("tag"), "{msg}");
}

#[test]
fn empty_input_fails_everywhere() {
    // Every entry point must propagate the missing-header error.
    assert!(de::<bool>("").is_err());
    assert!(de::<u64>("").is_err());
    assert!(de::<i64>("").is_err());
    assert!(de::<u128>("").is_err());
    assert!(de::<i128>("").is_err());
    assert!(de::<f32>("").is_err());
    assert!(de::<f64>("").is_err());
    assert!(de::<char>("").is_err());
    assert!(de::<String>("").is_err());
    assert!(de::<StrProbe>("").is_err());
    assert!(de::<serde_bytes::ByteBuf>("").is_err());
    assert!(de::<BytesProbe>("").is_err());
    assert!(de::<Vec<u8>>("").is_err());
    assert!(de::<(u8, u8)>("").is_err());
    assert!(de::<HashMap<String, u8>>("").is_err());
    assert!(de::<()>("").is_err());
    assert!(de::<Option<u8>>("").is_err());
    assert!(de::<Enum>("").is_err());
    assert!(de::<cbor2::tag::AllowAny<u8>>("").is_err());
    assert!(de::<Value>("").is_err());
}

#[test]
fn truncated_arguments_and_bodies() {
    // Truncated multi-byte arguments.
    for hex in [
        "18",
        "19",
        "1a",
        "1b",
        "1901",
        "1a010203",
        "1b01020304050607",
    ] {
        assert!(matches!(de::<u64>(hex), Err(Error::Io(..))), "{hex}");
    }

    // A bignum tag with nothing behind it.
    assert!(de::<u64>("c2").is_err());
    assert!(de::<Value>("c2").is_err());

    // Truncated definite and segmented strings.
    assert!(de::<serde_bytes::ByteBuf>("42ff").is_err());
    assert!(de::<serde_bytes::ByteBuf>("5f").is_err());
    assert!(de::<serde_bytes::ByteBuf>("5f4101").is_err());
    assert!(de::<String>("7f").is_err());
    assert!(de::<String>("7f6161").is_err());

    // Truncated containers and enum payloads.
    assert!(de::<Vec<u8>>("8201").is_err());
    assert!(de::<HashMap<String, u8>>("a16161").is_err());
    assert!(de::<Enum>("a1").is_err());
    assert!(de::<Enum>("a1674e657774797065").is_err());
    assert!(de::<Option<u8>>("c1").is_err());
    assert!(de::<()>("c1").is_err());
    assert!(de::<Value>("9f01").is_err());
    assert!(de::<Value>("bf6161").is_err());
}

#[test]
fn nested_element_errors_propagate() {
    // Errors inside container elements surface through every access path.
    assert!(de::<Vec<u64>>("81f5").is_err()); // [true]
    assert!(de::<HashMap<String, u64>>("a16161f5").is_err()); // {"a": true}
    assert!(de::<HashMap<u64, u64>>("a1f501").is_err()); // {true: 1}
    assert!(de::<(u8, bool)>("820102").is_err()); // (1, 2)
    assert!(de::<Enum>("a1674e6577747970656161").is_err()); // {"Newtype": "a"}
    assert!(de::<Enum>("a1655475706c65820161").is_err()); // {"Tuple": [1, "a"]}
    assert!(de::<Enum>("a166537472756374a1617861").is_err()); // {"Struct": {"x": "a"}}
    assert!(de::<Option<u64>>("f5").is_err()); // Some(true)
    assert!(de::<cbor2::tag::AllowAny<u64>>("c1f5").is_err()); // 1(true)
}

#[test]
fn truncated_bodies_in_every_position() {
    // A bignum payload header without its body.
    assert!(de::<u64>("c241").is_err());
    // A byte-string body cut short when read as a sequence.
    assert!(de::<Vec<u32>>("41").is_err());
    // Truncated field-name bodies, text and bytes.
    #[derive(Debug, Deserialize)]
    #[allow(dead_code)]
    struct F {
        a: u8,
    }
    assert!(de::<F>("a161").is_err());
    assert!(de::<F>("a141").is_err());
    // A truncated segment body inside an indefinite byte string.
    assert!(de::<serde_bytes::ByteBuf>("5f41").is_err());
    // An indefinite map with nothing after its header.
    assert!(de::<Value>("bf").is_err());
    assert!(de::<HashMap<String, u8>>("bf").is_err());
    // An indefinite array with nothing after its header.
    assert!(de::<Value>("9f").is_err());
}

#[test]
fn reader_sequence_stops_after_a_failed_item() {
    let bytes = [0x82, 1, 2, 3];
    let mut iter = cbor2::de::Deserializer::from_reader(&bytes[..]).into_iter::<u8>();
    assert!(iter.next().unwrap().is_err());
    assert!(iter.next().is_none());
    assert!(iter.next().is_none());
}

#[test]
fn padded_primitive_bignums_use_significant_bytes() {
    for (source, expected) in [
        ("c249000000000000000007", 7),
        ("c35f4400000000450000000007ff", -8),
    ] {
        let bytes = hex::decode(source).unwrap();
        assert_eq!(cbor2::from_slice::<i64>(&bytes).unwrap(), expected);
        assert_eq!(cbor2::from_reader::<i64, _>(&bytes[..]).unwrap(), expected);
    }
    let overflow = hex::decode("c249010000000000000000").unwrap();
    assert!(cbor2::from_slice::<u64>(&overflow).is_err());
}
