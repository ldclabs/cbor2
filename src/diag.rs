//! CBOR diagnostic notation (RFC 8949 §8).
//!
//! This module is the output side: it renders CBOR bytes as Concise
//! Diagnostic Notation (CDN) text for documentation and debugging. The
//! historical `diagnostic*` function names are retained; the `to_cdn*` names
//! are the explicit CDN-oriented aliases.
//! The output follows `draft-ietf-cbor-edn-literals-29`. Indefinite arrays
//! and maps use the `_` marker. Segmented byte and text strings use
//! `ilbs<<...>>` and `ilts<<...>>` and retain their chunk boundaries.
//! Very large bignums use explicit tag/bytes notation to bound rendering work.

use alloc::{string::String, vec::Vec};
use core::fmt::Write as _;

use crate::core::{simple, tag, Decoder, Header};
use crate::de::{expect_eof, Error, DEFAULT_RECURSION_LIMIT};
use crate::io::Read;
use crate::value::Value;

// Decimal conversion for arbitrary-width bignums is intentionally bounded.
// Larger payloads still render losslessly, but as explicit tag/bytes notation
// so diagnostic output stays linear in the input size.
const BIGNUM_DECIMAL_BYTE_LIMIT: usize = 1024;

/// Renders one CBOR item from a reader in diagnostic notation
/// (RFC 8949 §8).
///
/// The wire renderer retains indefinite-length containers, string chunks,
/// `undefined` and unassigned simple values. For example, two byte-string
/// chunks can render as `ilbs<<h'01', h'02'>>`. An empty text stream renders
/// as `ilts<<>>`, distinct from the single empty chunk `ilts<<"">>`.
/// Ordinary bignums (tags 2 and 3) render as integers, as in RFC 8949
/// Appendix A. Very large payloads use explicit tag/bytes notation.
///
///
/// Printable non-ASCII characters (e.g. CJK, emoji) are emitted
/// directly for readability; control characters and invisible formatting
/// characters (zero-width and bidirectional controls) are escaped with
/// `\uXXXX`. Like [`validate`](crate::validate), this checks
/// the input for well-formedness as it goes, requires the input to end
/// after the item, and bounds nesting by
/// [`DEFAULT_RECURSION_LIMIT`].
///
/// ```rust
/// let bytes = hex::decode("bf61610161629f0203ffff").unwrap();
/// assert_eq!(
///     cbor2::diagnostic(&bytes[..]).unwrap(),
///     r#"{_ "a": 1, "b": [_ 2, 3]}"#
/// );
/// ```
pub fn diagnostic<R: Read>(reader: R) -> Result<String, Error> {
    to_cdn(reader)
}

/// Renders one CBOR item from a reader as Concise Diagnostic Notation (CDN).
///
/// This is the same operation as [`diagnostic`], named for the formal CDN
/// terminology in `draft-ietf-cbor-edn-literals`.
pub fn to_cdn<R: Read>(reader: R) -> Result<String, Error> {
    render(reader, None, None)
}

/// Like [`diagnostic`], but pretty-prints arrays and maps with two-space
/// indentation, one element per line.
///
/// ```rust
/// let bytes = hex::decode("bf61610161629f0203ffff").unwrap();
/// assert_eq!(
///     cbor2::diagnostic_pretty(&bytes[..]).unwrap(),
///     "{_\n  \"a\": 1,\n  \"b\": [_\n    2,\n    3\n  ]\n}"
/// );
/// ```
pub fn diagnostic_pretty<R: Read>(reader: R) -> Result<String, Error> {
    to_cdn_pretty(reader)
}

/// Like [`to_cdn`], but pretty-prints arrays and maps with two-space
/// indentation, one element per line.
pub fn to_cdn_pretty<R: Read>(reader: R) -> Result<String, Error> {
    render(reader, Some(0), None)
}

/// Like [`diagnostic_pretty`], but annotates integer map keys with matching
/// string keys as `# "key"` comments.
///
/// The `keys` table uses the same shape as [`Cbor::KEYS`](crate::Cbor::KEYS):
/// `(string_key, integer_key)`. The renderer still works directly on the wire;
/// it only adds comments for integer map keys that match the table.
///
/// ```rust
/// let bytes = hex::decode("a201626d6504182a").unwrap();
/// let keys = [("iss", 1), ("exp", 4)];
/// assert_eq!(
///     cbor2::diagnostic_pretty_with_key_comments(&bytes[..], &keys).unwrap(),
///     "{\n  1: \"me\", # \"iss\"\n  4: 42 # \"exp\"\n}"
/// );
/// ```
pub fn diagnostic_pretty_with_key_comments<R: Read>(
    reader: R,
    keys: &[(&str, i128)],
) -> Result<String, Error> {
    to_cdn_pretty_with_key_comments(reader, keys)
}

/// Like [`to_cdn_pretty`], but annotates integer map keys with matching
/// string keys as `# "key"` comments.
///
/// This is the CDN-named alias of
/// [`diagnostic_pretty_with_key_comments`].
pub fn to_cdn_pretty_with_key_comments<R: Read>(
    reader: R,
    keys: &[(&str, i128)],
) -> Result<String, Error> {
    render(reader, Some(0), Some(keys))
}

fn render<'a, R: Read>(
    reader: R,
    indent: Option<usize>,
    key_comments: Option<&'a [(&'a str, i128)]>,
) -> Result<String, Error> {
    let mut renderer = Renderer {
        decoder: Decoder::from(reader),
        out: String::new(),
        scratch: [0u8; 1024],
        key_comments,
    };
    renderer.item(DEFAULT_RECURSION_LIMIT, indent)?;
    expect_eof(&mut renderer.decoder)?;
    Ok(renderer.out)
}

struct Renderer<'a, R> {
    decoder: Decoder<R>,
    out: String,
    scratch: [u8; 1024],
    key_comments: Option<&'a [(&'a str, i128)]>,
}

impl<'a, R: Read> Renderer<'a, R> {
    // `indent`: `None` = compact, `Some(level)` = pretty with current depth.
    fn item(&mut self, depth: usize, indent: Option<usize>) -> Result<(), Error> {
        let offset = self.decoder.offset();
        let header = self.decoder.pull()?;
        self.item_header(header, offset, depth, indent)
    }

    fn item_header(
        &mut self,
        header: Header,
        offset: usize,
        depth: usize,
        indent: Option<usize>,
    ) -> Result<(), Error> {
        if depth == 0 {
            return Err(Error::RecursionLimitExceeded);
        }

        match header {
            Header::Positive(x) => {
                let _ = write!(self.out, "{x}");
                Ok(())
            }

            Header::Negative(x) => {
                let _ = write!(self.out, "{}", -1 - i128::from(x));
                Ok(())
            }

            Header::Float(x) => {
                let _ = write_float(&mut self.out, x);
                Ok(())
            }

            Header::Simple(simple::FALSE) => {
                self.out.push_str("false");
                Ok(())
            }
            Header::Simple(simple::TRUE) => {
                self.out.push_str("true");
                Ok(())
            }
            Header::Simple(simple::NULL) => {
                self.out.push_str("null");
                Ok(())
            }
            Header::Simple(simple::UNDEFINED) => {
                self.out.push_str("undefined");
                Ok(())
            }
            Header::Simple(x) => {
                let _ = write!(self.out, "simple({x})");
                Ok(())
            }

            Header::Break => Err(Error::Syntax(offset)),

            // Small bignums render as plain integers, like in Appendix A; very
            // large or non-bytes payloads fall back to the generic tag form.
            Header::Tag(t @ (tag::BIGPOS | tag::BIGNEG)) => {
                let offset = self.decoder.offset();
                match self.decoder.pull()? {
                    Header::Bytes(len) => {
                        let mut payload = Vec::new();
                        self.decoder.bytes_body(len, &mut payload)?;
                        let _ = write_bignum(&mut self.out, t, &payload);
                        Ok(())
                    }
                    header => {
                        let _ = write!(self.out, "{t}(");
                        self.item_header(header, offset, depth - 1, indent)?;
                        self.out.push(')');
                        Ok(())
                    }
                }
            }

            Header::Tag(t) => {
                let _ = write!(self.out, "{t}(");
                self.item(depth - 1, indent)?;
                self.out.push(')');
                Ok(())
            }

            Header::Bytes(Some(len)) => self.hex_segment(len),
            Header::Text(Some(len)) => self.text_segment(len),
            Header::Bytes(None) | Header::Text(None) => {
                let text = header == Header::Text(None);
                self.out.push_str(if text { "ilts<<" } else { "ilbs<<" });
                let mut first = true;
                loop {
                    let offset = self.decoder.offset();
                    let chunk = self.decoder.pull()?;
                    if chunk == Header::Break {
                        self.out.push_str(">>");
                        return Ok(());
                    }
                    if !first {
                        self.out.push_str(", ");
                    }
                    first = false;
                    match chunk {
                        Header::Text(Some(len)) if text => self.text_segment(len)?,
                        Header::Bytes(Some(len)) if !text => self.hex_segment(len)?,
                        _ => return Err(Error::Syntax(offset)),
                    }
                }
            }

            Header::Array(len) => self.array(len, depth, indent),
            Header::Map(len) => self.map(len, depth, indent),
        }
    }

    fn array(
        &mut self,
        len: Option<usize>,
        depth: usize,
        indent: Option<usize>,
    ) -> Result<(), Error> {
        let mut remaining = len;
        let mut first = true;
        let child_indent = indent.map(|i| i + 1);

        loop {
            if remaining == Some(0) {
                break;
            }
            let offset = self.decoder.offset();
            let header = self.decoder.pull()?;
            if remaining.is_none() && header == Header::Break {
                break;
            }
            if first {
                match (len.is_none(), indent) {
                    (false, None) => self.out.push('['),
                    (false, Some(_)) => self.out.push_str("[\n"),
                    (true, None) => self.out.push_str("[_ "),
                    (true, Some(_)) => self.out.push_str("[_\n"),
                }
                first = false;
            } else if indent.is_some() {
                self.out.push_str(",\n");
            } else {
                self.out.push_str(", ");
            }
            if let Some(ind) = child_indent {
                let _ = push_indent(&mut self.out, ind);
            }
            self.item_header(header, offset, depth - 1, child_indent)?;
            if let Some(n) = &mut remaining {
                *n -= 1;
            }
        }

        if first {
            self.out.push_str(match (len.is_none(), indent) {
                (false, _) => "[]",
                (true, None) => "[_ ]",
                (true, Some(_)) => "[_]",
            });
        } else {
            if let Some(ind) = indent {
                self.out.push('\n');
                let _ = push_indent(&mut self.out, ind);
            }
            self.out.push(']');
        }
        Ok(())
    }

    fn map(
        &mut self,
        len: Option<usize>,
        depth: usize,
        indent: Option<usize>,
    ) -> Result<(), Error> {
        let mut remaining = len;
        let mut first = true;
        let mut pending_comment: Option<&'a str> = None;
        let child_indent = indent.map(|i| i + 1);

        loop {
            if remaining == Some(0) {
                break;
            }
            let offset = self.decoder.offset();
            let header = self.decoder.pull()?;
            if remaining.is_none() && header == Header::Break {
                break;
            }
            if first {
                match (len.is_none(), indent) {
                    (false, None) => self.out.push('{'),
                    (false, Some(_)) => self.out.push_str("{\n"),
                    (true, None) => self.out.push_str("{_ "),
                    (true, Some(_)) => self.out.push_str("{_\n"),
                }
                first = false;
            } else if indent.is_some() {
                self.out.push(',');
                if let Some(comment) = pending_comment.take() {
                    push_key_comment(&mut self.out, comment);
                }
                self.out.push('\n');
            } else {
                self.out.push_str(", ");
            }
            if let Some(ind) = child_indent {
                pending_comment = key_comment(header, self.key_comments);
                let _ = push_indent(&mut self.out, ind);
            }
            self.item_header(header, offset, depth - 1, child_indent)?;
            self.out.push_str(": ");
            self.item(depth - 1, child_indent)?;
            if let Some(n) = &mut remaining {
                *n -= 1;
            }
        }

        if first {
            self.out.push_str(match (len.is_none(), indent) {
                (false, _) => "{}",
                (true, None) => "{_ }",
                (true, Some(_)) => "{_}",
            });
        } else {
            if let Some(ind) = indent {
                if let Some(comment) = pending_comment {
                    push_key_comment(&mut self.out, comment);
                }
                self.out.push('\n');
                let _ = push_indent(&mut self.out, ind);
            }
            self.out.push('}');
        }
        Ok(())
    }

    // Renders a definite-length byte string as `h'..'`, reading the body in
    // fixed-size chunks through the shared scratch buffer.
    fn hex_segment(&mut self, len: usize) -> Result<(), Error> {
        self.out.push_str("h'");
        let mut remaining = len;
        while remaining > 0 {
            let n = remaining.min(self.scratch.len());
            self.decoder.read_exact(&mut self.scratch[..n])?;
            remaining -= n;
            let _ = write_hex(&mut self.out, &self.scratch[..n]);
        }
        self.out.push('\'');
        Ok(())
    }

    // Renders a definite-length text string as an escaped `".."` literal,
    // reading the body in fixed-size chunks. Characters may straddle the
    // chunk boundaries; up to three trailing bytes of an incomplete character
    // carry over to the next chunk.
    fn text_segment(&mut self, len: usize) -> Result<(), Error> {
        let offset = self.decoder.offset();
        self.out.push('"');

        let mut carry = 0usize;
        let mut remaining = len;
        while remaining > 0 {
            let n = remaining.min(self.scratch.len() - carry);
            self.decoder
                .read_exact(&mut self.scratch[carry..carry + n])?;
            remaining -= n;
            let filled = carry + n;

            match core::str::from_utf8(&self.scratch[..filled]) {
                Ok(s) => {
                    let _ = escape_into(&mut self.out, s);
                    carry = 0;
                }
                Err(err) => {
                    // An incomplete character is only acceptable while more
                    // body bytes are coming.
                    if err.error_len().is_some() || remaining == 0 {
                        return Err(Error::Syntax(offset));
                    }

                    let valid = err.valid_up_to();
                    let s = core::str::from_utf8(&self.scratch[..valid])
                        .expect("prefix is valid UTF-8");
                    let _ = escape_into(&mut self.out, s);
                    self.scratch.copy_within(valid..filled, 0);
                    carry = filled - valid;
                }
            }
        }

        self.out.push('"');
        Ok(())
    }
}

fn key_comment<'a>(header: Header, key_comments: Option<&'a [(&'a str, i128)]>) -> Option<&'a str> {
    let key = match header {
        Header::Positive(x) => i128::from(x),
        Header::Negative(x) => -1 - i128::from(x),
        _ => return None,
    };

    key_comments?
        .iter()
        .find_map(|(name, mapped)| (*mapped == key).then_some(*name))
}

fn push_key_comment(out: &mut String, name: &str) {
    out.push_str(" # \"");
    let _ = escape_into(out, name);
    out.push('"');
}

fn write_hex<W: core::fmt::Write>(out: &mut W, bytes: &[u8]) -> core::fmt::Result {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut buf = [0u8; 64];
    for chunk in bytes.chunks(32) {
        for (i, &b) in chunk.iter().enumerate() {
            buf[i * 2] = HEX[(b >> 4) as usize];
            buf[i * 2 + 1] = HEX[(b & 15) as usize];
        }
        out.write_str(
            core::str::from_utf8(&buf[..chunk.len() * 2]).expect("hex digits are ASCII"),
        )?;
    }
    Ok(())
}

// Invisible characters beyond the Unicode `Cc` controls: zero-width and
// joining characters, bidirectional controls, line/paragraph separators and
// interlinear annotation marks. Passing these through raw would let a text
// string visually misrepresent the surrounding diagnostic output.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00ad}'                  // soft hyphen
            | '\u{061c}'            // Arabic letter mark
            | '\u{180e}'            // Mongolian vowel separator
            | '\u{200b}'..='\u{200f}' // zero-width chars, LRM/RLM
            | '\u{2028}'..='\u{202e}' // Zl/Zp, bidi embedding/overrides
            | '\u{2060}'..='\u{2069}' // word joiner, bidi isolates
            | '\u{feff}'            // zero-width no-break space (BOM)
            | '\u{fff9}'..='\u{fffb}' // interlinear annotation
    )
}

// Escapes special and control characters in diagnostic text strings.
// Printable non-ASCII characters (e.g. CJK, emoji) are passed through
// directly for readability; control and invisible formatting characters
// use `\uXXXX`.
pub(crate) fn escape_into<W: core::fmt::Write>(out: &mut W, s: &str) -> core::fmt::Result {
    if s.bytes()
        .all(|b| (0x20..0x7f).contains(&b) && b != b'"' && b != b'\\')
    {
        return out.write_str(s);
    }

    let mut start = 0;
    for (i, c) in s.char_indices() {
        let escaped = match c {
            '"' => "\\\"",
            '\\' => "\\\\",
            '\u{08}' => "\\b",
            '\t' => "\\t",
            '\n' => "\\n",
            '\u{0c}' => "\\f",
            '\r' => "\\r",
            _ if c.is_control() || is_invisible(c) => {
                if start < i {
                    out.write_str(&s[start..i])?;
                }
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    write!(out, "\\u{unit:04x}")?;
                }
                start = i + c.len_utf8();
                continue;
            }
            _ => continue,
        };
        if start < i {
            out.write_str(&s[start..i])?;
        }
        out.write_str(escaped)?;
        start = i + c.len_utf8();
    }
    if start < s.len() {
        out.write_str(&s[start..])?;
    }
    Ok(())
}

struct StackStr<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StackStr<N> {
    fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
        }
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).expect("ASCII buffer")
    }
}

impl<const N: usize> core::fmt::Write for StackStr<N> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let end = self.len + s.len();
        if end > N {
            return Err(core::fmt::Error);
        }
        self.buf[self.len..end].copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

// Renders a float as in RFC 8949 Appendix A: always with a decimal point
// or an exponent, plain decimal for moderate magnitudes and `d.ddde±x`
// otherwise, and the literals `Infinity`, `-Infinity` and `NaN`.
pub(crate) fn write_float<W: core::fmt::Write>(out: &mut W, x: f64) -> core::fmt::Result {
    if x.is_nan() {
        return if x.to_bits() == f64::NAN.to_bits() {
            out.write_str("NaN")
        } else if let Some(bits) = crate::core::f64_to_f16(x) {
            write!(out, "float'{bits:04x}'")
        } else if let Some(bits) = crate::core::f64_to_f32(x) {
            write!(out, "float'{bits:08x}'")
        } else {
            write!(out, "float'{:016x}'", x.to_bits())
        };
    }
    if x.is_infinite() {
        return out.write_str(if x < 0.0 { "-Infinity" } else { "Infinity" });
    }

    // The shortest representation that round-trips, formatted into a stack
    // buffer as mantissa digits and a decimal exponent.
    let mut shortest = StackStr::<32>::new();
    write!(&mut shortest, "{x:e}")?;
    let (mantissa, exp) = shortest
        .as_str()
        .split_once('e')
        .expect("{:e} contains an exponent");
    let exp: i32 = exp.parse().expect("{:e} has an integer exponent");

    if let Some(digits) = mantissa.strip_prefix('-') {
        out.write_char('-')?;
        write_digits(out, digits, exp)
    } else {
        write_digits(out, mantissa, exp)
    }
}

// Writes the digits of `mantissa` ("d" or "d.ddd") scaled by `10^exp`.
fn write_digits<W: core::fmt::Write>(out: &mut W, mantissa: &str, exp: i32) -> core::fmt::Result {
    let mut digits = mantissa.as_bytes().iter().filter(|b| b.is_ascii_digit());
    let mut next = move || char::from(*digits.next().expect("mantissa has enough digits"));

    let count = mantissa.bytes().filter(u8::is_ascii_digit).count() as i32;

    if (-6..=20).contains(&exp) {
        if exp < 0 {
            // 0.0000ddd
            out.write_str("0.")?;
            for _ in exp..-1 {
                out.write_char('0')?;
            }
            for _ in 0..count {
                out.write_char(next())?;
            }
        } else {
            // dddd.ddd, zero-padded or split as needed
            for _ in 0..=exp.min(count - 1) {
                out.write_char(next())?;
            }
            for _ in count..=exp {
                out.write_char('0')?;
            }
            if count > exp + 1 {
                out.write_char('.')?;
                for _ in exp + 1..count {
                    out.write_char(next())?;
                }
            } else {
                out.write_str(".0")?;
            }
        }
    } else {
        // d.ddde±xx
        out.write_char(next())?;
        out.write_char('.')?;
        if count > 1 {
            for _ in 1..count {
                out.write_char(next())?;
            }
        } else {
            out.write_char('0')?;
        }
        write!(out, "e{}{}", if exp < 0 { '-' } else { '+' }, exp.abs())?;
    }
    Ok(())
}

// Renders the payload of a small bignum tag (2 or 3) as a decimal integer,
// as in RFC 8949 Appendix A. Very large payloads fall back to explicit
// tag/bytes notation to avoid CPU-heavy decimal conversion on untrusted input.
pub(crate) fn write_bignum<W: core::fmt::Write>(
    out: &mut W,
    tag_number: u64,
    payload: &[u8],
) -> core::fmt::Result {
    if payload.len() > BIGNUM_DECIMAL_BYTE_LIMIT {
        return write_tagged_bytes(out, tag_number, payload);
    }

    let negative = tag_number == tag::BIGNEG;
    let mut work: Vec<u8> = payload.iter().copied().skip_while(|&b| b == 0).collect();

    if negative {
        // Print -(n + 1): add one to the magnitude.
        let mut carry = true;
        for b in work.iter_mut().rev() {
            (*b, carry) = b.overflowing_add(1);
            if !carry {
                break;
            }
        }
        if carry {
            work.insert(0, 1);
        }
        out.write_char('-')?;
    } else if work.is_empty() {
        return out.write_char('0');
    }

    // Repeated division by ten produces the decimal digits in reverse.
    let mut decimal = Vec::new();
    let mut start = 0;
    while start < work.len() {
        let mut rem = 0u32;
        for b in work[start..].iter_mut() {
            let cur = rem * 256 + u32::from(*b);
            *b = (cur / 10) as u8;
            rem = cur % 10;
        }
        decimal.push(b'0' + rem as u8);

        while start < work.len() && work[start] == 0 {
            start += 1;
        }
    }

    for digit in decimal.iter().rev() {
        out.write_char(char::from(*digit))?;
    }
    Ok(())
}

fn write_tagged_bytes<W: core::fmt::Write>(
    out: &mut W,
    tag: u64,
    payload: &[u8],
) -> core::fmt::Result {
    write!(out, "{tag}(h'")?;
    write_hex(out, payload)?;
    out.write_str("')")
}

// Renders a `Value` in compact (`indent = None`) or indented (`indent = Some(level)`)
// diagnostic notation; backs `Display` and `Debug` for `Value`.
//
// `depth` bounds the nesting like the wire renderer's recursion limit:
// values built programmatically can nest arbitrarily deep, and erroring
// out beats exhausting the native stack.
pub(crate) fn write_value<W: core::fmt::Write>(
    out: &mut W,
    value: &Value,
    indent: Option<usize>,
    depth: usize,
) -> core::fmt::Result {
    if depth == 0 {
        return Err(core::fmt::Error);
    }

    match value {
        Value::Integer(x) => write!(out, "{}", i128::from(*x))?,

        Value::Bytes(x) => {
            out.write_str("h'")?;
            write_hex(out, x)?;
            out.write_char('\'')?;
        }

        Value::Float(x) => write_float(out, *x)?,

        Value::Text(x) => {
            out.write_char('"')?;
            escape_into(out, x)?;
            out.write_char('"')?;
        }

        Value::Bool(false) => out.write_str("false")?,
        Value::Bool(true) => out.write_str("true")?,
        Value::Null => out.write_str("null")?,
        Value::Simple(x) => write!(out, "simple({})", x.value())?,

        Value::Tag(t @ (tag::BIGPOS | tag::BIGNEG), inner) => match inner.as_ref() {
            Value::Bytes(payload) => write_bignum(out, *t, payload)?,
            inner => {
                write!(out, "{t}(")?;
                write_value(out, inner, indent, depth - 1)?;
                out.write_char(')')?;
            }
        },

        Value::Tag(t, inner) => {
            write!(out, "{t}(")?;
            write_value(out, inner, indent, depth - 1)?;
            out.write_char(')')?;
        }

        Value::Array(items) => {
            if items.is_empty() {
                return out.write_str("[]");
            }
            let child_indent = indent.map(|i| i + 1);
            out.write_str(if indent.is_some() { "[\n" } else { "[" })?;
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.write_str(if indent.is_some() { ",\n" } else { ", " })?;
                }
                if let Some(ind) = child_indent {
                    push_indent(out, ind)?;
                }
                write_value(out, item, child_indent, depth - 1)?;
            }
            if let Some(ind) = indent {
                out.write_char('\n')?;
                push_indent(out, ind)?;
            }
            out.write_char(']')?;
        }

        Value::Map(pairs) => {
            if pairs.is_empty() {
                return out.write_str("{}");
            }
            let child_indent = indent.map(|i| i + 1);
            out.write_str(if indent.is_some() { "{\n" } else { "{" })?;
            for (i, (key, val)) in pairs.iter().enumerate() {
                if i > 0 {
                    out.write_str(if indent.is_some() { ",\n" } else { ", " })?;
                }
                if let Some(ind) = child_indent {
                    push_indent(out, ind)?;
                }
                write_value(out, key, child_indent, depth - 1)?;
                out.write_str(": ")?;
                write_value(out, val, child_indent, depth - 1)?;
            }
            if let Some(ind) = indent {
                out.write_char('\n')?;
                push_indent(out, ind)?;
            }
            out.write_char('}')?;
        }
    }

    Ok(())
}

fn push_indent<W: core::fmt::Write>(out: &mut W, level: usize) -> core::fmt::Result {
    const SPACES: &str = "                                ";
    let mut bytes = level * 2;
    while bytes > 0 {
        let n = bytes.min(SPACES.len());
        out.write_str(&SPACES[..n])?;
        bytes -= n;
    }
    Ok(())
}
