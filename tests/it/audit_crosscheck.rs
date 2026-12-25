//! Differential checks: independent implementations of the same contract
//! must agree on every input.

use cbor2::{KeyOrder, Value};

use crate::util::block_on;

struct Reader<'a>(&'a [u8]);
impl cbor2::async_io::AsyncRead for Reader<'_> {
    async fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), cbor2::io::Error> {
        std::io::Read::read_exact(&mut self.0, buf)
    }
}

struct BatchedReader<'a>(&'a [u8]);
impl cbor2::async_io::AsyncRead for BatchedReader<'_> {
    async fn read_some(&mut self, buf: &mut [u8]) -> Result<usize, cbor2::io::Error> {
        std::io::Read::read(&mut self.0, buf)
    }

    async fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), cbor2::io::Error> {
        std::io::Read::read_exact(&mut self.0, buf)
    }
}

#[test]
fn crosscheck_validators_raw_and_async_on_small_and_random_inputs() {
    let check = |input: &[u8]| {
        let validated = cbor2::validate_slice(input);
        let slice = validated.is_ok();
        let validated_outcome = outcome(validated);
        let reader = cbor2::validate(input).is_ok();
        assert_eq!(slice, reader, "validators differ: {input:x?}");
        let preset = cbor2::validate_slice_with(input, &cbor2::ValidateOptions::well_formed());
        assert_eq!(slice, preset.is_ok(), "preset differs: {input:x?}");
        let mut source = Reader(input);
        let async_result = block_on(cbor2::async_io::read_item_with_limit(&mut source, 256));
        let async_valid = async_result.is_ok() && source.0.is_empty();
        assert_eq!(slice, async_valid, "async differs: {input:x?}");
        let mut batched = BatchedReader(input);
        let batched_result = block_on(cbor2::async_io::read_item_with_limit(&mut batched, 256));
        let batched_valid = batched_result.is_ok() && batched.0.is_empty();
        assert_eq!(slice, batched_valid, "batched async differs: {input:x?}");
        // Exact validation also rejects a trailing second item. Compare
        // failures of the first item without imposing a separate size limit,
        // across both the 1-byte default and batched `read_some` paths.
        let mut source = Reader(input);
        let result = block_on(cbor2::async_io::read_item(&mut source));
        if source.0.is_empty() || result.is_err() {
            assert_eq!(
                validated_outcome,
                outcome(result.map(|_| ())),
                "async error differs: {input:x?}"
            );
        }
        let mut batched = BatchedReader(input);
        let result = block_on(cbor2::async_io::read_item(&mut batched));
        if batched.0.is_empty() || result.is_err() {
            assert_eq!(
                validated_outcome,
                outcome(result.map(|_| ())),
                "batched async error differs: {input:x?}"
            );
        }
        let mut stream = cbor2::de::Deserializer::from_reader(input).into_raw_iter();
        let first = stream.next().transpose();
        let one = matches!(&first, Ok(Some(raw)) if raw.as_bytes() == input);
        assert_eq!(slice, one, "raw stream differs: {input:x?}");
        if slice {
            let raw: cbor2::RawValue = cbor2::from_slice(input).unwrap();
            assert_eq!(raw.as_bytes(), input);
            assert_eq!(cbor2::to_vec(&raw).unwrap(), input);
        }
    };
    check(&[]);
    check(&[0x85, 0xff]);
    check(&[0x99, 4, 0, 0xff]);
    let mut deep_break = vec![0x81; cbor2::de::DEFAULT_RECURSION_LIMIT];
    deep_break.push(0xff);
    check(&deep_break);
    let mut deep_indef_map_break = vec![0x81; cbor2::de::DEFAULT_RECURSION_LIMIT - 1];
    deep_indef_map_break.extend([0xbf, 0x01, 0xff]);
    check(&deep_indef_map_break);
    // Invalid UTF-8 and an overlong simple value in otherwise batchable
    // scalar runs must still hit the regular parser and fail.
    check(&[0x84, 0, 0x61, 0xff, 1, 2]);
    check(&[0x84, 0, 0xf8, 0x17, 1, 2]);
    for a in 0..=255u8 {
        check(&[a]);
        // Force the scalar batch scanner and exercise split arguments.
        for width in [0, 1, 2, 4, 8] {
            let mut array = vec![0x85, 0, a];
            array.extend(std::iter::repeat_n(0x40, width));
            array.extend([0x21, 0xf5, 0x17]);
            check(&array);
        }
    }
    for a in 0..=255u8 {
        for b in 0..=255u8 {
            check(&[a, b]);
        }
    }
    let mut state = 0xDEADBEEF01234567u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..100_000 {
        let length = (next() % 64) as usize;
        let bytes: Vec<u8> = (0..length).map(|_| next() as u8).collect();
        check(&bytes);
    }
}

// Xorshift, so the generated corpus is the same on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

// Appends a head, sometimes wider than the preferred encoding.
fn head(rng: &mut Rng, out: &mut Vec<u8>, major: u8, value: u64) {
    let major = major << 5;
    if value < 24 && rng.below(4) != 0 {
        out.push(major | value as u8);
    } else if value < 256 && rng.below(3) != 0 {
        out.extend([major | 24, value as u8]);
    } else if let Ok(value) = u16::try_from(value) {
        out.push(major | 25);
        out.extend(value.to_be_bytes());
    } else if let Ok(value) = u32::try_from(value) {
        out.push(major | 26);
        out.extend(value.to_be_bytes());
    } else {
        out.push(major | 27);
        out.extend(value.to_be_bytes());
    }
}

// Appends one well-formed item, preferred or not, definite or not.
fn item(rng: &mut Rng, depth: u32, out: &mut Vec<u8>) {
    let number = |rng: &mut Rng| match rng.below(4) {
        0 => rng.below(24),
        1 => rng.below(256),
        2 => rng.below(70_000),
        _ => rng.next(),
    };
    match rng.below(if depth > 3 { 5 } else { 11 }) {
        major @ (0 | 1) => {
            let value = number(rng);
            head(rng, out, major as u8, value);
        }
        2 => {
            let len = rng.below(5);
            head(rng, out, 2, len);
            out.extend((0..len).map(|_| rng.next() as u8));
        }
        3 => {
            let text = ["", "a", "水", "zz", "é"][rng.below(5) as usize];
            head(rng, out, 3, text.len() as u64);
            out.extend(text.as_bytes());
        }
        4 => match rng.below(8) {
            simple @ 0..4 => out.push(0xf4 + simple as u8),
            4 => out.extend([0xf9, rng.next() as u8, rng.next() as u8]),
            5 => {
                out.push(0xfa);
                out.extend((rng.next() as u32).to_be_bytes());
            }
            6 => {
                out.push(0xfb);
                out.extend(rng.next().to_be_bytes());
            }
            _ => out.extend([0xf8, 32 + rng.below(224) as u8]),
        },
        kind @ 5..9 => {
            let (major, per_entry) = if kind < 7 { (4, 1) } else { (5, 2) };
            let len = rng.below(6);
            let indefinite = rng.below(3) == 0;
            if indefinite {
                out.push(major << 5 | 31);
            } else {
                head(rng, out, major, len);
            }
            for _ in 0..len * per_entry {
                item(rng, depth + 1, out);
            }
            if indefinite {
                out.push(0xff);
            }
        }
        9 => {
            let tag = [0, 1, 2, 3, 24, 55799, 100][rng.below(7) as usize];
            head(rng, out, 6, tag);
            item(rng, depth + 1, out);
        }
        _ => {
            let (major, segment) = if rng.below(2) == 0 {
                (2, 0x41)
            } else {
                (3, 0x61)
            };
            out.push(major << 5 | 31);
            for _ in 0..rng.below(3) {
                out.extend([segment, b'q']);
            }
            out.push(0xff);
        }
    }
}

// Error kinds and positions must agree; I/O error wrappers may differ.
fn outcome<T: std::fmt::Debug>(result: Result<T, cbor2::de::Error>) -> String {
    match result {
        Err(cbor2::de::Error::Io(error)) => format!("io {:?}", error.kind()),
        other => format!("{other:?}"),
    }
}

#[test]
fn crosscheck_decoders_and_encoders_on_generated_items() {
    use std::collections::BTreeMap;

    // Compares encodings so that NaN payloads compare equal.
    let same = |a: &Value, b: &Value| cbor2::to_vec(a).unwrap() == cbor2::to_vec(b).unwrap();
    let mut rng = Rng(0x1234_5678_9abc_def1);
    for n in 0..20_000 {
        let mut input = Vec::new();
        item(&mut rng, 0, &mut input);
        if n % 4 == 3 {
            let at = rng.below(input.len() as u64) as usize;
            input[at] ^= 1 << rng.below(8);
        }
        let valid = cbor2::validate_slice(&input).is_ok();
        assert_eq!(valid, cbor2::validate(&input[..]).is_ok(), "{input:x?}");

        macro_rules! typed {
            ($($ty:ty),*) => {$(
                assert_eq!(
                    outcome(cbor2::from_slice::<$ty>(&input)),
                    outcome(cbor2::from_reader::<$ty, _>(&input[..])),
                    "{}: {input:x?}",
                    stringify!($ty)
                );
            )*};
        }
        typed!(u64, i128, bool, f64, String, Vec<u8>, Option<u64>, BTreeMap<String, u8>);

        let diagnostic = cbor2::to_cdn(&input[..]);
        assert_eq!(valid, diagnostic.is_ok(), "{input:x?}");
        // The sequence renderer consumes one item. For an exact match
        // with to_cdn, it must also have consumed the entire input.
        let mut stream = cbor2::de::Deserializer::from_slice(&input);
        let mut text = String::new();
        let rendered = matches!(stream.write_cdn_item(&mut text, false), Ok(true))
            && stream.offset() == input.len();
        assert_eq!(rendered, valid, "{input:x?}");
        if let Ok(expected) = &diagnostic {
            assert_eq!(&text, expected, "{input:x?}");
        }
        let value = cbor2::from_slice::<Value>(&input);
        let from_reader = cbor2::from_reader::<Value, _>(&input[..]);
        assert_eq!(value.is_ok(), from_reader.is_ok(), "{input:x?}");
        let Ok(value) = value else {
            assert!(!valid, "well-formed item rejected: {input:x?}");
            continue;
        };
        assert!(same(&value, &from_reader.unwrap()), "{input:x?}");

        // Diagnostic notation reads back as the same item.
        #[cfg(feature = "cdn-parse")]
        if let Ok(text) = diagnostic {
            let bytes = cbor2::cdn_to_vec(&text).unwrap();
            assert!(same(&value, &cbor2::from_slice(&bytes).unwrap()), "{text}");
        }

        // The streaming and dynamic canonical encoders agree in both key
        // orders, and their output is a fixed point.
        let modeled = |mut value: Value, order: KeyOrder| -> Option<Vec<u8>> {
            value.canonicalize_with(order).ok()?;
            Some(cbor2::to_vec(&value).unwrap())
        };
        for order in [KeyOrder::Bytewise, KeyOrder::LengthFirst] {
            let direct = cbor2::to_canonical_vec_with(&value, order).ok();
            assert_eq!(
                direct,
                modeled(value.clone(), order),
                "{order:?} {input:x?}"
            );
            if let Some(direct) = direct {
                let opts = cbor2::ValidateOptions::canonical().with_key_order(order);
                assert!(
                    cbor2::validate_slice_with(&direct, &opts).is_ok(),
                    "canonical output rejected ({order:?}): {direct:x?}"
                );
                if order == KeyOrder::Bytewise {
                    assert!(
                        cbor2::validate_canonical_slice(&direct).is_ok(),
                        "canonical slice rejected: {direct:x?}"
                    );
                    assert!(
                        cbor2::canonical_superset(
                            &direct,
                            &direct,
                            cbor2::de::DEFAULT_RECURSION_LIMIT
                        ),
                        "canonical superset failed reflexivity: {direct:x?}"
                    );
                }
                let again: Value = cbor2::from_slice(&direct).unwrap();
                assert_eq!(cbor2::to_canonical_vec_with(&again, order).unwrap(), direct);
                // Dropping a map entry leaves a subset, in that direction only.
                if let Value::Map(mut pairs) = again {
                    if !pairs.is_empty() {
                        pairs.remove(pairs.len() / 2);
                        let fewer =
                            cbor2::to_canonical_vec_with(&Value::Map(pairs), order).unwrap();
                        let superset = |a: &[u8], b: &[u8]| {
                            let depth = cbor2::de::DEFAULT_RECURSION_LIMIT;
                            cbor2::canonical_superset_with_order(a, b, depth, order)
                        };
                        assert!(superset(&direct, &fewer), "{order:?} {direct:x?}");
                        assert!(!superset(&fewer, &direct), "{order:?} {direct:x?}");
                    }
                }
            }
        }

        let encoded = cbor2::to_vec(&value).unwrap();
        assert_eq!(
            cbor2::serialized_size(&value).unwrap(),
            encoded.len() as u64
        );
        assert!(cbor2::validate_slice(&encoded).is_ok(), "{input:x?}");
        if valid {
            let raw: cbor2::RawValue = cbor2::from_slice(&input).unwrap();
            assert_eq!(raw.as_bytes(), &input[..]);
            // Raw items are canonicalized from their wire bytes; the dynamic
            // model of the same item, which keeps undefined, must agree.
            let model = Value::serialized(&raw).ok();
            for order in [KeyOrder::Bytewise, KeyOrder::LengthFirst] {
                let canonical = cbor2::to_canonical_vec_with(&raw, order).ok();
                assert_eq!(
                    canonical,
                    model.clone().and_then(|value| modeled(value, order)),
                    "raw {order:?} {input:x?}"
                );
                // The validator accepts exactly what the encoder would emit.
                if let Some(canonical) = canonical {
                    let opts = cbor2::ValidateOptions::canonical().with_key_order(order);
                    assert_eq!(
                        cbor2::validate_slice_with(&input, &opts).is_ok(),
                        canonical == input,
                        "{order:?} {input:x?}"
                    );
                }
            }
        }
    }
}
