use alloc::{format, string::String, vec::Vec};

use crate::de::Error;
use crate::value::Value;

use super::types::{Arg, Atom};

pub(super) fn concat_strings(prefix: &str, args: Vec<Arg>, offset: usize) -> Result<Atom, Error> {
    let mut out = Vec::new();
    for arg in args {
        match arg.into_value()? {
            Value::Text(text) => out.extend_from_slice(text.as_bytes()),
            Value::Bytes(bytes) => out.extend_from_slice(&bytes),
            _ => {
                return Err(Error::semantic(
                    offset,
                    format!("{prefix} arguments must be strings"),
                ))
            }
        }
    }
    if prefix == "t1" {
        String::from_utf8(out)
            .map(Atom::Text)
            .map_err(|_| Error::semantic(offset, "t1 result is not UTF-8"))
    } else {
        Ok(Atom::Bytes(out))
    }
}

pub(super) fn same_args(args: Vec<Arg>, offset: usize) -> Result<Atom, Error> {
    let mut args = args.into_iter();
    let Some(first) = args.next() else {
        return Err(Error::semantic(
            offset,
            "same expects at least one argument",
        ));
    };

    let encoded = first.into_encoded()?;
    let first = crate::de::value_from_slice(&encoded)?;
    for arg in args {
        if !values_same(&first, &arg.into_value()?) {
            return Err(Error::semantic(offset, "same arguments are not equal"));
        }
    }

    // `same` checks data model equality but preserves the first spelling.
    Ok(Atom::Raw(encoded))
}

fn values_same(left: &Value, right: &Value) -> bool {
    values_equal(left, right, false)
}

fn values_equal(left: &Value, right: &Value, key: bool) -> bool {
    match (left, right) {
        (Value::Integer(left), Value::Integer(right)) => left == right,
        (Value::Bytes(left), Value::Bytes(right)) => left == right,
        (Value::Float(left), Value::Float(right)) => {
            if key {
                left == right
                    || (left.is_nan()
                        && right.is_nan()
                        && (left.to_bits() & 0x000f_ffff_ffff_ffff)
                            == (right.to_bits() & 0x000f_ffff_ffff_ffff))
            } else {
                left.to_bits() == right.to_bits()
            }
        }
        (Value::Text(left), Value::Text(right)) => left == right,
        (Value::Bool(left), Value::Bool(right)) => left == right,
        (Value::Null, Value::Null) => true,
        (Value::Tag(left_tag, left), Value::Tag(right_tag, right)) => {
            left_tag == right_tag && values_equal(left, right, key)
        }
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right.iter())
                    .all(|(left, right)| values_equal(left, right, key))
        }
        (Value::Map(left), Value::Map(right)) => {
            if left.len() != right.len() {
                return false;
            }
            let mut matched = alloc::vec![false; right.len()];
            left.iter().all(|(left_key, value)| {
                let found = right.iter().enumerate().position(|(i, (k, v))| {
                    !matched[i] && values_equal(left_key, k, true) && values_equal(value, v, key)
                });
                if let Some(i) = found {
                    matched[i] = true;
                    true
                } else {
                    false
                }
            })
        }
        (Value::Simple(left), Value::Simple(right)) => left == right,
        _ => false,
    }
}

pub(super) const HEX_TABLE: [u8; 256] = {
    let mut table = [0xffu8; 256];
    let mut b = b'0';
    while b <= b'9' {
        table[b as usize] = b - b'0';
        b += 1;
    }
    let mut b = b'a';
    while b <= b'f' {
        table[b as usize] = b - b'a' + 10;
        b += 1;
    }
    let mut b = b'A';
    while b <= b'F' {
        table[b as usize] = b - b'A' + 10;
        b += 1;
    }
    table
};

const B64_TABLE: [u8; 256] = {
    let mut table = [0xffu8; 256];
    let mut b = b'A';
    while b <= b'Z' {
        table[b as usize] = b - b'A';
        b += 1;
    }
    let mut b = b'a';
    while b <= b'z' {
        table[b as usize] = b - b'a' + 26;
        b += 1;
    }
    let mut b = b'0';
    while b <= b'9' {
        table[b as usize] = b - b'0' + 52;
        b += 1;
    }
    table[b'+' as usize] = 62;
    table[b'-' as usize] = 62;
    table[b'/' as usize] = 63;
    table[b'_' as usize] = 63;
    table
};

pub(super) fn hex_content(text: &str, offset: usize) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    hex_content_into(text, &mut bytes, offset)?;
    Ok(bytes)
}

pub(super) fn hex_content_into(
    text: &str,
    bytes: &mut Vec<u8>,
    offset: usize,
) -> Result<(), Error> {
    let raw = text.as_bytes();
    bytes.reserve(raw.len() / 2);
    let mut i = 0usize;
    let mut high = 0xffu8;

    while i < raw.len() {
        let byte = raw[i];
        let digit = HEX_TABLE[byte as usize];
        if digit != 0xff {
            i += 1;
            if high == 0xff {
                // Fast pair: consecutive hex digits (the common case).
                if let Some(&next) = raw.get(i) {
                    let lo = HEX_TABLE[next as usize];
                    if lo != 0xff {
                        bytes.push((digit << 4) | lo);
                        i += 1;
                        continue;
                    }
                }
                high = digit;
            } else {
                bytes.push((high << 4) | digit);
                high = 0xff;
            }
            continue;
        }
        match byte {
            b' ' | b'\n' => i += 1,
            b'#' => {
                i += 1;
                while i < raw.len() && raw[i] != b'\n' {
                    if raw[i] < b' ' {
                        return Err(Error::Syntax(offset));
                    }
                    i += 1;
                }
                if i < raw.len() {
                    i += 1;
                }
            }
            b'/' => {
                let rest = &text[i..];
                if rest.starts_with("//") {
                    return Err(Error::Syntax(offset));
                }
                let (comment, after) = if let Some(block) = rest.strip_prefix("/*") {
                    block.split_once("*/")
                } else {
                    rest[1..].split_once('/')
                }
                .ok_or(Error::Syntax(offset))?;
                if comment.bytes().any(|b| b < b' ' && b != b'\n') {
                    return Err(Error::Syntax(offset));
                }
                i = raw.len() - after.len();
            }
            _ => return Err(Error::Syntax(offset)),
        }
    }
    if high != 0xff {
        return Err(Error::Syntax(offset));
    }
    Ok(())
}

pub(super) fn base64_content(content: &str, offset: usize) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    base64_content_into(content, &mut out, offset)?;
    Ok(out)
}

pub(super) fn base64_content_into(
    content: &str,
    out: &mut Vec<u8>,
    offset: usize,
) -> Result<(), Error> {
    let raw = content.as_bytes();
    out.reserve(raw.len() * 3 / 4);
    let mut quad = [0u8; 4];
    let mut qlen = 0usize;
    let mut pad = 0usize;
    let mut i = 0usize;

    while i < raw.len() {
        let byte = raw[i];
        let val = B64_TABLE[byte as usize];
        if val != 0xff {
            if pad > 0 {
                return Err(Error::semantic(offset, "invalid base64 padding"));
            }
            quad[qlen] = val;
            qlen += 1;
            if qlen == 4 {
                out.extend_from_slice(&[
                    (quad[0] << 2) | (quad[1] >> 4),
                    (quad[1] << 4) | (quad[2] >> 2),
                    (quad[2] << 6) | quad[3],
                ]);
                qlen = 0;
            }
            i += 1;
            continue;
        }
        match byte {
            b' ' | b'\n' => i += 1,
            b'#' => {
                i += 1;
                while i < raw.len() && raw[i] != b'\n' {
                    if raw[i] < b' ' {
                        return Err(Error::Syntax(offset));
                    }
                    i += 1;
                }
                if i < raw.len() {
                    i += 1;
                }
            }
            b'=' => {
                pad += 1;
                i += 1;
            }
            _ => return Err(Error::Syntax(offset)),
        }
    }

    match (qlen, pad) {
        (0, 0) => {}
        (2, 0 | 2) => {
            if quad[1] & 0x0f != 0 {
                return Err(Error::semantic(offset, "invalid base64 padding"));
            }
            out.push((quad[0] << 2) | (quad[1] >> 4));
        }
        (3, 0 | 1) => {
            if quad[2] & 0x03 != 0 {
                return Err(Error::semantic(offset, "invalid base64 padding"));
            }
            out.extend_from_slice(&[
                (quad[0] << 2) | (quad[1] >> 4),
                (quad[1] << 4) | (quad[2] >> 2),
            ]);
        }
        (_, p) if p > 0 => return Err(Error::semantic(offset, "invalid base64 padding")),
        _ => return Err(Error::semantic(offset, "invalid base64 length")),
    }
    Ok(())
}

pub(super) fn append_indefinite_string_chunk(
    out: &mut Vec<u8>,
    prefix: &str,
    want_major: u8,
    arg: Arg,
    offset: usize,
) -> Result<(), Error> {
    let encoded = arg.into_encoded()?;
    let Some(&head) = encoded.first() else {
        return Err(Error::Syntax(offset));
    };
    let source_major = head >> 5;
    if !matches!(source_major, 2 | 3) || (head & 0x1f) == 31 {
        return Err(Error::semantic(
            offset,
            format!("{prefix} arguments must be definite strings"),
        ));
    }

    if want_major == 3 {
        let mut decoder = crate::core::Decoder::from(encoded.as_slice());
        let len = match decoder.pull()? {
            crate::core::Header::Bytes(Some(len)) | crate::core::Header::Text(Some(len)) => len,
            _ => return Err(Error::Syntax(offset)),
        };
        let payload = encoded
            .get(decoder.offset()..)
            .filter(|slice| slice.len() == len)
            .ok_or(Error::Syntax(offset))?;
        core::str::from_utf8(payload)
            .map_err(|_| Error::semantic(offset, "ilts argument is not UTF-8"))?;
    }

    let mut encoded = encoded;
    encoded[0] = (want_major << 5) | (head & 0x1f);
    out.extend_from_slice(&encoded);
    Ok(())
}

pub(super) fn one_text_arg(prefix: &str, args: Vec<Arg>, offset: usize) -> Result<String, Error> {
    if args.len() != 1 {
        return Err(Error::semantic(
            offset,
            format!("{prefix} expects exactly one argument"),
        ));
    }
    match args.into_iter().next().unwrap().into_value()? {
        Value::Text(s) => Ok(s),
        Value::Bytes(b) => String::from_utf8(b)
            .map_err(|_| Error::semantic(offset, format!("{prefix} argument is not UTF-8"))),
        _ => Err(Error::semantic(
            offset,
            format!("{prefix} argument must be a string"),
        )),
    }
}

pub(super) fn one_bytes_arg(prefix: &str, args: Vec<Arg>, offset: usize) -> Result<Vec<u8>, Error> {
    if args.len() != 1 {
        return Err(Error::semantic(
            offset,
            format!("{prefix} expects exactly one argument"),
        ));
    }
    match args.into_iter().next().unwrap().into_value()? {
        Value::Text(s) => hex_content(&s, offset),
        Value::Bytes(b) => Ok(b),
        _ => Err(Error::semantic(
            offset,
            format!("{prefix} argument must be a string"),
        )),
    }
}
