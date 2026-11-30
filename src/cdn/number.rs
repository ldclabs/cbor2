use alloc::{format, vec::Vec};

use crate::de::Error;

use super::applications::HEX_TABLE;
use super::types::Atom;

pub(super) fn is_app_byte_any(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-'
}

pub(super) fn is_tag_uint(s: &str) -> bool {
    let bytes = s.as_bytes();
    match bytes {
        [b'0'] => true,
        [b'1'..=b'9', rest @ ..] => rest.iter().all(u8::is_ascii_digit),
        _ => false,
    }
}

pub(super) fn strip_sign(s: &str) -> (bool, &str) {
    if let Some(rest) = s.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = s.strip_prefix('+') {
        (false, rest)
    } else {
        (false, s)
    }
}

pub(super) fn parse_integer(
    negative: bool,
    digits: &str,
    base: u32,
    offset: usize,
) -> Result<Atom, Error> {
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return Ok(Atom::Integer {
            negative: false,
            argument: 0,
        });
    }
    if let Ok(value) = u128::from_str_radix(digits, base) {
        let argument = value - u128::from(negative);
        if let Ok(argument) = u64::try_from(argument) {
            return Ok(Atom::Integer { negative, argument });
        }
        let bytes = argument.to_be_bytes();
        return Ok(Atom::Bignum {
            negative,
            argument: bytes[argument.leading_zeros() as usize / 8..].to_vec(),
        });
    }

    let raw = digits.as_bytes();
    let mut magnitude = if base == 16 {
        let mut bytes = Vec::with_capacity(raw.len().div_ceil(2));
        let mut i = 0;
        if raw.len() & 1 == 1 {
            let hi = HEX_TABLE[raw[0] as usize];
            if hi >= 16 {
                return Err(Error::Syntax(offset));
            }
            bytes.push(hi);
            i = 1;
        }
        while i < raw.len() {
            let hi = HEX_TABLE[raw[i] as usize];
            let lo = HEX_TABLE[raw[i + 1] as usize];
            if (hi | lo) >= 16 {
                return Err(Error::Syntax(offset));
            }
            bytes.push((hi << 4) | lo);
            i += 2;
        }
        bytes
    } else if matches!(base, 2 | 8) {
        let width = base.trailing_zeros();
        let limit = base as u8;
        let mut bytes = Vec::with_capacity((raw.len() * width as usize).div_ceil(8));
        let mut bits = 0;
        let mut acc = 0u16;
        for &b in raw.iter().rev() {
            let digit = b.wrapping_sub(b'0');
            if digit >= limit {
                return Err(Error::Syntax(offset));
            }
            acc |= u16::from(digit) << bits;
            bits += width;
            if bits >= 8 {
                bytes.push(acc as u8);
                acc >>= 8;
                bits -= 8;
            }
        }
        if acc != 0 {
            bytes.push(acc as u8);
        }
        bytes.reverse();
        bytes
    } else {
        // Base-2^64 limbs, nineteen decimal digits at a time (10^19 < 2^64).
        const BASE19: u128 = 10_000_000_000_000_000_000;
        let mut limbs = Vec::<u64>::with_capacity(raw.len() / 19 + 2);
        let mut pos = 0;
        let first = match raw.len() % 19 {
            0 => 19,
            n => n,
        };
        while pos < raw.len() {
            let len = if pos == 0 { first } else { 19 };
            let mut carry = 0u128;
            for &b in &raw[pos..pos + len] {
                let digit = b.wrapping_sub(b'0');
                if digit >= 10 {
                    return Err(Error::Syntax(offset));
                }
                carry = carry * 10 + u128::from(digit);
            }
            for limb in &mut limbs {
                let value = u128::from(*limb) * BASE19 + carry;
                *limb = value as u64;
                carry = value >> 64;
            }
            if carry != 0 {
                limbs.push(carry as u64);
            }
            pos += len;
        }
        if negative {
            for limb in &mut limbs {
                let (next, borrow) = limb.overflowing_sub(1);
                *limb = next;
                if !borrow {
                    break;
                }
            }
            while limbs.last() == Some(&0) {
                limbs.pop();
            }
        }
        let mut bytes = Vec::with_capacity(limbs.len() * 8);
        let mut iter = limbs.into_iter().rev();
        if let Some(top) = iter.next() {
            let top_bytes = top.to_be_bytes();
            let skip = (top.leading_zeros() / 8) as usize;
            bytes.extend_from_slice(&top_bytes[skip..]);
            for limb in iter {
                bytes.extend_from_slice(&limb.to_be_bytes());
            }
        }
        return Ok(Atom::Bignum {
            negative,
            argument: bytes,
        });
    };

    if negative {
        for byte in magnitude.iter_mut().rev() {
            let (next, borrow) = byte.overflowing_sub(1);
            *byte = next;
            if !borrow {
                break;
            }
        }
    }
    let first = magnitude
        .iter()
        .position(|&b| b != 0)
        .unwrap_or(magnitude.len());
    if first > 0 {
        magnitude.drain(..first);
    }
    Ok(Atom::Bignum {
        negative,
        argument: magnitude,
    })
}

pub(super) fn parse_hex_float(lex: &str, offset: usize) -> Result<f64, Error> {
    let (negative, rest) = strip_sign(lex);
    let rest = rest
        .strip_prefix("0x")
        .or_else(|| rest.strip_prefix("0X"))
        .ok_or(Error::Syntax(offset))?;
    let (mantissa, exp) = rest.split_once(['p', 'P']).ok_or(Error::Syntax(offset))?;
    let (exp_negative, exp_digits) = strip_sign(exp);
    let mut exponent = 0i64;
    for byte in exp_digits.bytes() {
        if !byte.is_ascii_digit() {
            return Err(Error::Syntax(offset));
        }
        exponent = exponent
            .saturating_mul(10)
            .saturating_add(i64::from(byte - b'0'));
    }
    if exp_negative {
        exponent = -exponent;
    }
    let frac_digits = mantissa.split_once('.').map_or(0, |(_, frac)| frac.len());
    let scale = exponent.saturating_sub((frac_digits as i64).saturating_mul(4));
    // Keep 53 significant bits, one rounding bit and a sticky bit. Never
    // perform floating arithmetic before the final IEEE 754 representation.
    let mut significand = 0u64;
    let mut length = 0i64;
    let mut kept = 0u32;
    let mut sticky = false;
    for ch in mantissa.chars().filter(|&ch| ch != '.') {
        let digit = ch.to_digit(16).ok_or(Error::Syntax(offset))?;
        for bit in (0..4).rev() {
            let one = (digit >> bit) & 1;
            if length == 0 && one == 0 {
                continue;
            }
            length += 1;
            if kept < 54 {
                significand = (significand << 1) | u64::from(one);
                kept += 1;
            } else {
                sticky |= one != 0;
            }
        }
    }
    let sign = u64::from(negative) << 63;
    if length == 0 {
        return Ok(f64::from_bits(sign));
    }
    let mut exponent = scale.saturating_add(length - 1);
    let overflow = || Error::semantic(offset, format!("hex float `{lex}` overflows the f64 range"));
    if exponent > 1023 {
        return Err(overflow());
    }
    if exponent < -1075 {
        return Ok(f64::from_bits(sign));
    }
    let precision = if exponent >= -1022 {
        53
    } else {
        (exponent + 1075) as u32
    };
    let mut rounded = if kept <= precision {
        significand << (precision - kept)
    } else {
        let shift = kept - precision;
        let head = significand >> shift;
        let guard = (significand >> (shift - 1)) & 1;
        let tail = significand & ((1u64 << (shift - 1)) - 1);
        head + u64::from(guard != 0 && (sticky || tail != 0 || head & 1 != 0))
    };
    if exponent < -1022 {
        return Ok(f64::from_bits(sign | rounded));
    }
    if rounded == 1 << 53 {
        rounded >>= 1;
        exponent += 1;
        if exponent > 1023 {
            return Err(overflow());
        }
    }
    Ok(f64::from_bits(
        sign | (((exponent + 1023) as u64) << 52) | (rounded & ((1 << 52) - 1)),
    ))
}
