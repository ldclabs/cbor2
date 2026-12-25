//! Count allocations in the calling thread only, so the test harness and
//! concurrently running tests cannot affect these memory contracts.
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

thread_local! {
    static COUNTS: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
}
struct Counting;
fn record(bytes: usize) {
    let _ = COUNTS.try_with(|counts| {
        if let Some((count, total)) = counts.get() {
            counts.set(Some((count + 1, total + bytes)));
        }
    });
}
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record(layout.size());
        System.alloc(layout)
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        System.dealloc(pointer, layout);
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        record(size);
        System.realloc(pointer, layout, size)
    }
}
#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn measured<T>(operation: impl FnOnce() -> T) -> (T, (usize, usize)) {
    COUNTS.with(|counts| counts.set(Some((0, 0))));
    let value = operation();
    let counts = COUNTS.with(|counts| counts.replace(None).unwrap());
    (value, counts)
}

#[test]
fn raw_canonical_maps_reuse_scratch_between_siblings() {
    let maps = vec![std::collections::BTreeMap::from([("a", 1), ("b", 2)]); 256];
    let raw = cbor2::RawValue::serialized(&maps).unwrap();
    let (bytes, (calls, _)) = measured(|| cbor2::to_canonical_vec(&raw).unwrap());
    assert_eq!(bytes, raw.as_bytes());
    // Growth of the output plus one set of map buffers, independent of the
    // number of siblings.
    assert!(calls < 24, "{calls} allocations");
}

#[test]
fn value_canonicalize_reuses_scratch_between_siblings() {
    let mut value = cbor2::Value::Array(
        (0..256)
            .map(|_| cbor2::cbor!({ "a": 1, "b": 2 }).unwrap())
            .collect(),
    );
    let (_, (calls, _)) = measured(|| value.canonicalize().unwrap());
    // Plans vector growth plus one set of map scratch buffers, independent of
    // the number of sibling maps.
    assert!(calls < 24, "{calls} allocations");
}

#[test]
fn padded_small_bignum_diagnostic_skips_decimal_vec() {
    use std::fmt::Write as _;

    let mut payload = vec![0u8; 64];
    payload.push(42);
    let value = cbor2::Value::Tag(2, Box::new(cbor2::Value::Bytes(payload)));
    let mut out = String::with_capacity(16);
    let (_, counts) = measured(|| write!(&mut out, "{value}").unwrap());
    assert_eq!(out, "42");
    assert_eq!(counts, (0, 0));

    let raw = cbor2::RawValue::try_from(&value).unwrap();
    out.clear();
    let (_, counts) = measured(|| write!(&mut out, "{raw}").unwrap());
    assert_eq!(out, "42");
    assert_eq!(counts, (0, 0));
}

#[test]
fn reader_reuses_scratch_across_segmented_byte_strings() {
    let input = [0x5f, 0x41, 1, 0x41, 2, 0xff].repeat(64);
    let mut items = cbor2::de::Deserializer::from_reader(input.as_slice()).into_iter::<[u8; 2]>();
    assert_eq!(items.next().unwrap().unwrap(), [1, 2]);
    let (_, counts) = measured(|| {
        for item in items {
            assert_eq!(item.unwrap(), [1, 2]);
        }
    });
    assert_eq!(counts, (0, 0));
}

#[test]
fn raw_writes_and_sizing_do_not_allocate() {
    let payload = vec![0x55u8; 1024 * 1024];
    let raw = cbor2::RawValue::serialized(serde_bytes::Bytes::new(&payload)).unwrap();
    let mut output = vec![0; raw.as_bytes().len()];
    let (size, counts) = measured(|| cbor2::serialized_size(&raw).unwrap());
    assert_eq!(size as usize, output.len());
    assert_eq!(counts, (0, 0));
    let (length, counts) = measured(|| cbor2::to_slice(&raw, &mut output).unwrap().len());
    assert_eq!(length, output.len());
    assert_eq!(output, raw.as_bytes());
    assert_eq!(counts, (0, 0));
    let (captured, counts) = measured(|| cbor2::from_slice::<cbor2::RawValue>(&output).unwrap());
    assert_eq!(captured, raw);
    assert_eq!(counts, (1, output.len()));
}

#[test]
fn canonical_validation_does_not_allocate() {
    let value = cbor2::cbor!({ "a": [1, 2.5], "b": { "c": null } }).unwrap();
    let bytes = cbor2::to_canonical_vec(&value).unwrap();
    let (result, counts) = measured(|| cbor2::validate_canonical_slice(&bytes));
    result.unwrap();
    assert_eq!(counts, (0, 0));
    let (kept, counts) = measured(|| cbor2::canonical_superset(&bytes, &[0xa0], 16));
    assert!(kept);
    assert_eq!(counts, (0, 0));
    // Rejecting input stays allocation-free through the structured error.
    let options = cbor2::ValidateOptions::canonical();
    let (result, counts) = measured(|| cbor2::validate_slice_with(&[0x18, 0x01], &options));
    assert!(result.is_err());
    assert_eq!(counts, (0, 0));
}

#[cfg(feature = "derive")]
#[test]
fn value_array_allocates_one_container() {
    #[derive(cbor2::Cbor)]
    #[cbor(array)]
    struct Four {
        a: u64,
        b: u64,
        c: u64,
        d: u64,
    }
    let value = Four {
        a: 1,
        b: 2,
        c: 3,
        d: 4,
    };
    let (array, counts) = measured(|| cbor2::Value::serialized(&value).unwrap());
    assert_eq!(array, cbor2::cbor!([1, 2, 3, 4]).unwrap());
    assert_eq!(counts, (1, 4 * std::mem::size_of::<cbor2::Value>()));
}

#[test]
fn cli_style_validation_does_not_buffer_item_payload() {
    let payload = vec![0u8; 1024 * 1024];
    let bytes = cbor2::to_vec(serde_bytes::Bytes::new(&payload)).unwrap();
    let (_, counts) = measured(|| {
        let mut iter = cbor2::de::Deserializer::from_reader(bytes.as_slice())
            .into_iter::<serde::de::IgnoredAny>();
        assert!(iter.next().unwrap().is_ok());
        assert!(iter.next().is_none());
    });
    assert_eq!(counts, (0, 0));
}

#[test]
fn value_array_to_vec_allocates_once() {
    for length in [16, 128, 1024] {
        let values: Vec<u64> = (0..length).collect();
        let value = cbor2::Value::serialized(&values).unwrap();
        let (decoded, counts) = measured(|| value.deserialized::<Vec<u64>>().unwrap());
        assert_eq!(decoded, values);
        assert_eq!(counts, (1, length as usize * std::mem::size_of::<u64>()));
    }
}

#[test]
fn value_tags_and_simples_do_not_allocate_their_protocol_names() {
    const N: usize = 256;
    let array = |item: &[u8]| [&[0x99, 0x01, 0x00], item.repeat(N).as_slice()].concat();

    // One array buffer; a tag additionally boxes its content.
    for (item, calls) in [(&[0xf0][..], 1), (&[0xc1, 0x07][..], 1 + N)] {
        let bytes = array(item);
        let (value, counts) = measured(|| cbor2::from_slice::<cbor2::Value>(&bytes).unwrap());
        assert_eq!(value.as_array().unwrap().len(), N);
        assert_eq!(cbor2::to_vec(&value).unwrap(), bytes);
        assert_eq!(counts.0, calls);

        let (from_reader, counts) =
            measured(|| cbor2::from_reader::<cbor2::Value, _>(bytes.as_slice()).unwrap());
        assert_eq!(from_reader, value);
        assert_eq!(counts.0, calls);
    }
}

#[test]
fn pretty_indefinite_map_only_allocates_output() {
    let mut bytes = vec![0xbf];
    for n in 0..128u64 {
        cbor2::to_writer(&n, &mut bytes).unwrap();
        cbor2::to_writer(&n, &mut bytes).unwrap();
    }
    bytes.push(0xff);
    let value: cbor2::Value = cbor2::from_slice(&bytes).unwrap();
    let definite = cbor2::to_vec(&value).unwrap();
    let (actual, counts) = measured(|| cbor2::to_cdn_pretty(bytes.as_slice()).unwrap());
    let (expected, definite_counts) =
        measured(|| cbor2::to_cdn_pretty(definite.as_slice()).unwrap());
    assert_eq!(actual.replacen("{_", "{", 1), expected);
    assert_eq!(counts.0, definite_counts.0);
}

#[test]
fn large_arrays_of_one_byte_items_do_not_overreserve() {
    // Upfront capacity hints are bounded independently of the declared count:
    // long one-byte arrays grow with ordinary Vec doubling instead of reserving
    // four times their encoded size, and forged wire lengths cannot trigger a
    // giant upfront allocation.
    for len in [10_000usize, 100_000] {
        let bytes = cbor2::to_vec(&vec![true; len]).unwrap();
        assert!(bytes.len() > len);
        assert!(
            bytes.capacity() <= bytes.len() * 2,
            "{len}: {}",
            bytes.capacity()
        );
    }

    struct ForgedSeq;
    impl serde::Serialize for ForgedSeq {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            use serde::ser::SerializeSeq as _;
            serializer.serialize_seq(Some(usize::MAX))?.end()
        }
    }
    let (res, (_, bytes)) = measured(|| cbor2::to_vec(&ForgedSeq));
    assert!(res.is_err());
    assert!(bytes < 8192, "allocated {bytes} bytes");
}

#[test]
fn dynamic_containers_bound_capacity_without_a_threshold_cliff() {
    for n in [1023usize, 1024, 1025] {
        for map in [false, true] {
            let mut input = vec![if map { 0xb9 } else { 0x99 }];
            input.extend_from_slice(&(n as u16).to_be_bytes());
            input.resize(3 + n * if map { 2 } else { 1 }, 0);
            let (_, (calls, _)) = measured(|| cbor2::from_slice::<cbor2::Value>(&input).unwrap());
            assert_eq!(calls, if n <= 1024 { 1 } else { 2 });
            let (err, (_, bytes)) = measured(|| cbor2::from_slice::<cbor2::Value>(&input[..3]));
            assert!(err.is_err());
            assert!(bytes < 1024);
        }
    }
}

#[cfg(feature = "cdn-parse")]
#[test]
fn ordinary_cdn_integers_allocate_only_container_buffers() {
    for literal in ["42", "-7"] {
        let source = format!("[{}]", vec![literal; 1000].join(","));
        let (_, (calls, _)) = measured(|| cbor2::cdn_to_vec(&source).unwrap());
        assert!(calls < 24, "{literal}: {calls}");
    }
}
